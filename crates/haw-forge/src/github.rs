//! GitHub [`Forge`] implementation over the REST v3 API via `reqwest`
//! (github.com and GitHub Enterprise).

use reqwest::Method;
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};

use crate::{Forge, ForgeError, PrHandle, PrSpec, PrState, PrStatus, repo_coords};

/// Media type of ordinary JSON answers.
const JSON: &str = "application/vnd.github+json";

/// GitHub client: github.com and GitHub Enterprise (`/api/v3`).
#[derive(Clone)]
pub struct GitHub {
    token: String,
    http: Client,
    api_base: Option<String>,
}

/// Redacting `Debug`: never prints the raw token.
impl std::fmt::Debug for GitHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHub")
            .field("token", &"<redacted>")
            .field("api_base", &self.api_base)
            .finish_non_exhaustive()
    }
}

impl GitHub {
    /// Build a client from a resolved token.
    pub fn new(token: String) -> Self {
        Self {
            token,
            http: crate::http::forge_client(crate::http::is_github_cdn),
            api_base: None,
        }
    }

    /// Send every request to `base` instead of the API derived from the repo
    /// URL (an API proxy, or a local server in tests).
    #[must_use]
    pub fn with_api_base(mut self, base: impl Into<String>) -> Self {
        self.api_base = Some(base.into());
        self
    }

    fn split(&self, repo_url: &str) -> Result<(String, String), ForgeError> {
        let coords = repo_coords(repo_url)
            .ok_or_else(|| ForgeError::UnsupportedUrl(repo_url.to_string()))?;
        Ok((coords.host, coords.path))
    }

    fn request(&self, method: Method, host: &str, route: &str, accept: &str) -> RequestBuilder {
        let base = self.api_base.clone().unwrap_or_else(|| api_base(host));
        let request = self
            .http
            .request(method, format!("{base}{route}"))
            .header(reqwest::header::ACCEPT, accept)
            .header("X-GitHub-Api-Version", "2022-11-28");
        if self.token.is_empty() {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }

    fn get(&self, host: &str, route: &str) -> Result<Value, ForgeError> {
        crate::http::json(&self.http, self.request(Method::GET, host, route, JSON))
    }

    fn send(
        &self,
        host: &str,
        method: Method,
        route: &str,
        body: &Value,
    ) -> Result<Value, ForgeError> {
        let request = self.request(method, host, route, JSON).json(body);
        crate::http::json(&self.http, request)
    }

    /// Raw-text GET: diffs, blobs, and job logs are plain text, selected with
    /// `accept`. `Ok(None)` when absent or past GitHub's log retention.
    fn get_text(
        &self,
        host: &str,
        route: &str,
        accept: &str,
    ) -> Result<Option<String>, ForgeError> {
        crate::http::text(&self.http, self.request(Method::GET, host, route, accept))
    }

    /// Walk a `per_page`/`page` list endpoint until a short page or `cap` items.
    fn list(&self, host: &str, route: &str, cap: usize) -> Result<Vec<Value>, ForgeError> {
        crate::http::numbered_pages(cap, |page| {
            self.get(host, &format!("{route}?per_page=100&page={page}"))
        })
    }
}

/// REST base URL for a GitHub host.
pub fn api_base(host: &str) -> String {
    if host == "github.com" {
        "https://api.github.com".to_string()
    } else {
        format!("https://{host}/api/v3")
    }
}

fn state_of(pr: &Value) -> PrState {
    if pr["merged"].as_bool() == Some(true) {
        PrState::Merged
    } else if pr["state"].as_str() == Some("closed") {
        PrState::Closed
    } else if pr["draft"].as_bool() == Some(true) {
        PrState::Draft
    } else {
        PrState::Open
    }
}

impl Forge for GitHub {
    fn open_pr(&self, repo_url: &str, spec: &PrSpec) -> Result<PrHandle, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let pr = self.send(
            &host,
            Method::POST,
            &format!("/repos/{path}/pulls"),
            &json!({
                "title": spec.title,
                "body": spec.body,
                "head": spec.source_branch,
                "base": spec.target_branch,
            }),
        )?;
        let number = pr["number"].as_u64().unwrap_or_default();
        if !spec.labels.is_empty() {
            self.send(
                &host,
                Method::POST,
                &format!("/repos/{path}/issues/{number}/labels"),
                &json!({ "labels": spec.labels }),
            )?;
        }
        Ok(PrHandle {
            url: pr["html_url"].as_str().unwrap_or_default().to_string(),
            number,
        })
    }

    fn pr_status(&self, repo_url: &str, number: u64) -> Result<PrStatus, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let pr = self.get(&host, &format!("/repos/{path}/pulls/{number}"))?;

        let reviews = self.list(
            &host,
            &format!("/repos/{path}/pulls/{number}/reviews"),
            crate::REVIEWS_CAP,
        )?;
        let approved = reviews.iter().any(|r| r["state"] == "APPROVED");

        let ci_passing = match pr["head"]["sha"].as_str() {
            Some(sha) => {
                let status = self.get(&host, &format!("/repos/{path}/commits/{sha}/status"))?;
                match (
                    status["total_count"].as_u64().unwrap_or(0),
                    status["state"].as_str(),
                ) {
                    (0, _) | (_, Some("pending")) => None,
                    (_, Some("success")) => Some(true),
                    _ => Some(false),
                }
            }
            None => None,
        };

        Ok(PrStatus {
            state: state_of(&pr),
            approved,
            ci_passing,
            url: pr["html_url"].as_str().unwrap_or_default().to_string(),
        })
    }

    fn merge_pr(&self, repo_url: &str, number: u64) -> Result<(), ForgeError> {
        let (host, path) = self.split(repo_url)?;
        self.send(
            &host,
            Method::PUT,
            &format!("/repos/{path}/pulls/{number}/merge"),
            &json!({}),
        )?;
        Ok(())
    }

    fn approve_pr(&self, repo_url: &str, number: u64) -> Result<(), ForgeError> {
        let (host, path) = self.split(repo_url)?;
        self.send(
            &host,
            Method::POST,
            &format!("/repos/{path}/pulls/{number}/reviews"),
            &json!({ "event": "APPROVE" }),
        )?;
        Ok(())
    }

    fn update_pr_body(&self, repo_url: &str, number: u64, body: &str) -> Result<(), ForgeError> {
        let (host, path) = self.split(repo_url)?;
        self.send(
            &host,
            Method::PATCH,
            &format!("/repos/{path}/pulls/{number}"),
            &json!({ "body": body }),
        )?;
        Ok(())
    }

    fn list_open_prs(&self, repo_url: &str) -> Result<Vec<crate::OpenPr>, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let list = self.get(
            &host,
            &format!(
                "/repos/{path}/pulls?state=open&per_page={}",
                crate::OPEN_PRS_LIMIT
            ),
        )?;
        // The fleet-wide list stays cheap: one call per repo, no per-PR review/CI
        // enrichment (that N+1 made the view take tens of seconds). `approved`
        // and `ci_passing` are filled in on drill-in via `pr_status`.
        let out = list
            .as_array()
            .into_iter()
            .flatten()
            .map(|pr| crate::OpenPr {
                number: pr["number"].as_u64().unwrap_or_default(),
                title: pr["title"].as_str().unwrap_or_default().to_string(),
                url: pr["html_url"].as_str().unwrap_or_default().to_string(),
                state: state_of(pr),
                approved: false,
                ci_passing: None,
            })
            .collect();
        Ok(out)
    }

    fn list_ci_runs(&self, repo_url: &str) -> Result<Vec<crate::CiRun>, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let list = self.get(
            &host,
            &format!(
                "/repos/{path}/actions/runs?per_page={}",
                crate::CI_RUNS_LIMIT
            ),
        )?;
        let runs = list["workflow_runs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        Ok(runs.iter().map(run_of).collect())
    }

    fn pr_detail(&self, repo_url: &str, number: u64) -> Result<String, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let pr = self.get(&host, &format!("/repos/{path}/pulls/{number}"))?;

        let title = pr["title"].as_str().unwrap_or_default();
        let head_branch = pr["head"]["ref"].as_str().unwrap_or("—");
        let head_sha = pr["head"]["sha"].as_str().unwrap_or_default();
        let base_branch = pr["base"]["ref"].as_str().unwrap_or("—");
        let html_url = pr["html_url"].as_str().unwrap_or_default();

        let mut out = String::new();
        let (state_emoji, state_label) = pr_state_badge(state_of(&pr));
        out.push_str(&format!(
            "{state_emoji} #{number} {title} — {state_label}\n"
        ));
        out.push_str(&format!(
            "🌿 head {head_branch} @ {}  ->  base {base_branch}\n",
            &head_sha[..7.min(head_sha.len())]
        ));
        if let Some(mergeable) = pr["mergeable"].as_bool() {
            out.push_str(&format!(
                "mergeable: {}\n",
                if mergeable { "yes" } else { "no" }
            ));
        }

        out.push_str("\n👤 -- reviewers --\n");
        let reviews = self.get(&host, &format!("/repos/{path}/pulls/{number}/reviews"))?;
        match reviews.as_array().filter(|list| !list.is_empty()) {
            Some(list) => {
                for review in list {
                    let who = review["user"]["login"].as_str().unwrap_or("?");
                    let state = review["state"].as_str().unwrap_or("");
                    out.push_str(&format!("  {who}: {state}\n"));
                }
            }
            None => out.push_str("  (no reviews yet)\n"),
        }

        out.push_str("\n✅ -- checks --\n");
        if head_sha.is_empty() {
            out.push_str("  (no head sha)\n");
        } else {
            let check_runs = self.get(
                &host,
                &format!("/repos/{path}/commits/{head_sha}/check-runs"),
            )?;
            let mut any = false;
            if let Some(list) = check_runs["check_runs"].as_array() {
                for check in list {
                    any = true;
                    let name = check["name"].as_str().unwrap_or("?");
                    let status = check["status"].as_str().unwrap_or("");
                    let conclusion = check["conclusion"].as_str().unwrap_or("—");
                    out.push_str(&format!("  {name}: {status}/{conclusion}\n"));
                }
            }
            // Fall back to the combined commit status for repos using the older
            // statuses API (or when no check-runs are registered).
            let status = self.get(&host, &format!("/repos/{path}/commits/{head_sha}/status"))?;
            if let Some(list) = status["statuses"].as_array() {
                for entry in list {
                    any = true;
                    let context = entry["context"].as_str().unwrap_or("?");
                    let state = entry["state"].as_str().unwrap_or("—");
                    out.push_str(&format!("  {context}: {state}\n"));
                }
            }
            if !any {
                out.push_str("  (no checks reported)\n");
            }
        }

        out.push_str("\n📄 -- body --\n");
        let body = pr["body"].as_str().unwrap_or("");
        if body.trim().is_empty() {
            out.push_str("  (no description)\n");
        } else {
            for line in body.lines().take(60) {
                out.push_str(line);
                out.push('\n');
            }
        }

        out.push_str(&format!("\nurl: {html_url}\n"));
        Ok(out)
    }

    fn ci_run_detail(&self, repo_url: &str, run_id: u64) -> Result<String, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let run = self.get(&host, &format!("/repos/{path}/actions/runs/{run_id}"))?;

        let name = run["name"].as_str().unwrap_or("—");
        let status = run["status"].as_str().unwrap_or("");
        let conclusion = run["conclusion"].as_str().unwrap_or("—");
        let branch = run["head_branch"].as_str().unwrap_or("—");
        let event = run["event"].as_str().unwrap_or("—");
        let sha = run["head_sha"].as_str().unwrap_or_default();
        let html_url = run["html_url"].as_str().unwrap_or_default();

        let jobs = self.get(&host, &format!("/repos/{path}/actions/runs/{run_id}/jobs"))?;
        let job_list = jobs["jobs"].as_array().cloned().unwrap_or_default();

        let mut out = String::new();
        // Progress summary first: a job completed once its status is "completed".
        let total = job_list.len();
        let completed = job_list
            .iter()
            .filter(|job| job["status"].as_str() == Some("completed"))
            .count();
        let finished = status == "completed";
        let bar = crate::progress_bar(if finished { total } else { completed }, total);
        let (phase_emoji, phase) = run_phase(status, conclusion, finished);
        out.push_str(&format!("progress: {bar}  ·  {phase_emoji} {phase}\n"));

        out.push_str(&format!(
            "{} {name} — {status}/{conclusion}\n",
            ci_emoji(status, conclusion)
        ));
        out.push_str(&format!(
            "🌿 branch {branch}  event {event}  @ {}\n",
            &sha[..7.min(sha.len())]
        ));

        out.push_str("\n🧩 -- jobs --\n");
        match Some(&job_list).filter(|list| !list.is_empty()) {
            Some(list) => {
                for job in list {
                    let job_name = job["name"].as_str().unwrap_or("?");
                    let job_status = job["status"].as_str().unwrap_or("");
                    let job_conclusion = job["conclusion"].as_str().unwrap_or("—");
                    let runner = job_runner(job);
                    out.push_str(&format!(
                        "  {} {job_name}: {job_status}/{job_conclusion}{runner}\n",
                        ci_emoji(job_status, job_conclusion)
                    ));
                    if let Some(steps) = job["steps"].as_array() {
                        for step in steps.iter().take(30) {
                            let step_name = step["name"].as_str().unwrap_or("?");
                            let step_conclusion = step["conclusion"].as_str().unwrap_or("—");
                            out.push_str(&format!("    - {step_name}: {step_conclusion}\n"));
                        }
                    }
                }
            }
            None => out.push_str("  (no jobs reported)\n"),
        }

        out.push_str(&format!("\nurl: {html_url}\n"));
        Ok(out)
    }

    fn pr_diff(&self, repo_url: &str, number: u64) -> Result<String, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        // The pulls endpoint returns the unified diff verbatim when asked for the
        // `.diff` media type.
        match self.get_text(
            &host,
            &format!("/repos/{path}/pulls/{number}"),
            "application/vnd.github.v3.diff",
        )? {
            Some(diff) if !diff.trim().is_empty() => {
                Ok(crate::cap_lines(&diff, crate::DIFF_LINE_CAP))
            }
            Some(_) => Ok("(empty diff)\n".to_string()),
            None => Ok(format!("(no diff for #{number} — not found)\n")),
        }
    }

    fn ci_logs(&self, repo_url: &str, run_id: u64) -> Result<String, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let jobs = self.get(&host, &format!("/repos/{path}/actions/runs/{run_id}/jobs"))?;
        let list = jobs["jobs"].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            return Ok(format!("(no jobs for run #{run_id})\n"));
        }
        // Failed jobs are the interesting ones — surface them first, then fill in
        // the rest up to a small per-run cap on the number of jobs fetched.
        let mut ordered: Vec<&Value> = list.iter().collect();
        ordered.sort_by_key(|job| u8::from(job["conclusion"].as_str() != Some("failure")));

        let mut out = String::new();
        for job in ordered.into_iter().take(6) {
            let job_id = job["id"].as_u64().unwrap_or_default();
            let job_name = job["name"].as_str().unwrap_or("?");
            let conclusion = job["conclusion"].as_str().unwrap_or("—");
            let runner = job_runner(job);
            out.push_str(&format!("📜 == {job_name} ({conclusion}){runner} ==\n"));
            match self.get_text(
                &host,
                &format!("/repos/{path}/actions/jobs/{job_id}/logs"),
                // The logs endpoint 302-redirects to a blob; api.github.com rejects
                // `Accept: text/plain` with 415, so use the standard GitHub media type.
                JSON,
            ) {
                Ok(Some(log)) if !log.trim().is_empty() => {
                    // Keep the tail of each job (where failures land); cap per job
                    // so no single job floods the whole report.
                    let lines: Vec<&str> = log.lines().collect();
                    let tail = lines.len().saturating_sub(200);
                    if tail > 0 {
                        out.push_str(&format!("… ({tail} earlier line(s) omitted)\n"));
                    }
                    for line in &lines[tail..] {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                Ok(_) => out.push_str("  (logs unavailable — expired or empty)\n"),
                Err(err) => out.push_str(&format!("  (logs unavailable: {err})\n")),
            }
            out.push('\n');
        }
        Ok(crate::cap_lines(&out, crate::LOG_LINE_CAP))
    }

    fn repo_tree(
        &self,
        repo_url: &str,
        subpath: &str,
        git_ref: Option<&str>,
    ) -> Result<Vec<crate::TreeEntry>, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let sub = subpath.trim_matches('/');
        let mut route = format!("/repos/{path}/contents/{sub}");
        if let Some(git_ref) = git_ref {
            route.push_str(&format!("?ref={git_ref}"));
        }
        let list = self.get(&host, &route)?;
        let out = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let name = entry["name"].as_str()?.to_string();
                let is_dir = entry["type"].as_str() == Some("dir");
                Some(crate::TreeEntry { name, is_dir })
            })
            .collect();
        Ok(out)
    }

    fn file_blob(
        &self,
        repo_url: &str,
        path: &str,
        git_ref: Option<&str>,
    ) -> Result<String, ForgeError> {
        let (host, repo_path) = self.split(repo_url)?;
        let file = path.trim_start_matches('/');
        let mut route = format!("/repos/{repo_path}/contents/{file}");
        if let Some(git_ref) = git_ref {
            route.push_str(&format!("?ref={git_ref}"));
        }
        match self.get_text(&host, &route, "application/vnd.github.raw")? {
            Some(text) => Ok(crate::cap_lines(&text, crate::FILE_LINE_CAP)),
            None => Ok(format!("(no file at {file} — not found)\n")),
        }
    }

    fn pr_files(&self, repo_url: &str, number: u64) -> Result<Vec<crate::PrFile>, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        // The files endpoint paginates 30/page; walk pages up to the fleet cap.
        let mut out: Vec<crate::PrFile> = Vec::new();
        for page in 1..=(crate::OPEN_PRS_LIMIT.div_ceil(100).max(1)) {
            let list = self.get(
                &host,
                &format!("/repos/{path}/pulls/{number}/files?per_page=100&page={page}"),
            )?;
            let Some(entries) = list.as_array().filter(|list| !list.is_empty()) else {
                break;
            };
            for entry in entries {
                let Some(filename) = entry["filename"].as_str() else {
                    continue;
                };
                let status = match entry["status"].as_str() {
                    Some("added") => "added",
                    Some("removed") => "removed",
                    Some("renamed") => "renamed",
                    _ => "modified",
                };
                out.push(crate::PrFile {
                    path: filename.to_string(),
                    status: status.to_string(),
                });
            }
            if entries.len() < 100 {
                break;
            }
        }
        Ok(out)
    }

    fn pr_file_content(
        &self,
        repo_url: &str,
        number: u64,
        path: &str,
    ) -> Result<String, ForgeError> {
        let (host, repo_path) = self.split(repo_url)?;
        // Resolve the PR head sha, then fetch the raw file at that ref.
        let pr = self.get(&host, &format!("/repos/{repo_path}/pulls/{number}"))?;
        let head_sha = pr["head"]["sha"].as_str().unwrap_or_default();
        if head_sha.is_empty() {
            return Ok("(file not present at this ref)\n".to_string());
        }
        let file = path.trim_start_matches('/');
        let route = format!("/repos/{repo_path}/contents/{file}?ref={head_sha}");
        match self.get_text(&host, &route, "application/vnd.github.raw")? {
            Some(text) => Ok(crate::cap_lines(&text, crate::FILE_LINE_CAP)),
            None => Ok("(file not present at this ref)\n".to_string()),
        }
    }

    fn repo_file_paths(
        &self,
        repo_url: &str,
        git_ref: Option<&str>,
    ) -> Result<Vec<String>, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        // Resolve the tree-ish: an explicit ref, else the repo's default branch.
        let git_ref = match git_ref.filter(|r| !r.is_empty()) {
            Some(r) => r.to_string(),
            None => {
                let repo = self.get(&host, &format!("/repos/{path}"))?;
                repo["default_branch"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("HEAD")
                    .to_string()
            }
        };
        let tree = self.get(
            &host,
            &format!("/repos/{path}/git/trees/{git_ref}?recursive=1"),
        )?;
        Ok(paths_from_github_tree(&tree))
    }

    fn list_refs(&self, repo_url: &str) -> Result<Vec<crate::ForgeRef>, ForgeError> {
        let (host, path) = self.split(repo_url)?;
        let branches = self.list(&host, &format!("/repos/{path}/branches"), crate::REFS_CAP)?;
        let tags = self.list(&host, &format!("/repos/{path}/tags"), crate::REFS_CAP)?;
        Ok(crate::refs_from_lists(&branches, &tags))
    }
}

/// The FILE paths of a GitHub `git/trees?recursive=1` response, deduped and
/// capped. `blob` entries are files; `tree` entries (directories) are dropped.
fn paths_from_github_tree(tree: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in tree["tree"].as_array().into_iter().flatten() {
        if entry["type"].as_str() != Some("blob") {
            continue;
        }
        let Some(path) = entry["path"].as_str() else {
            continue;
        };
        if seen.insert(path.to_string()) {
            out.push(path.to_string());
            if out.len() >= crate::FILE_PATHS_CAP {
                break;
            }
        }
    }
    out
}

/// Emoji + label for a PR state, used in the drill-in detail header.
fn pr_state_badge(state: PrState) -> (&'static str, &'static str) {
    match state {
        PrState::Open => ("🟢", "open"),
        PrState::Draft => ("📝", "draft"),
        PrState::Merged => ("🟣", "merged"),
        PrState::Closed => ("🔴", "closed"),
    }
}

/// A leading status emoji for a GitHub `status`/`conclusion` pair, used in CI
/// detail headers (plain text, so no column-alignment concern).
fn ci_emoji(status: &str, conclusion: &str) -> &'static str {
    match (status, conclusion) {
        ("completed", "success") => "✅",
        ("completed", "cancelled") => "⏹",
        ("completed", _) => "❌",
        ("queued" | "pending" | "waiting" | "requested", _) => "⏳",
        _ => "🔄",
    }
}

/// Overall run phase label + emoji for the progress line.
fn run_phase(status: &str, conclusion: &str, finished: bool) -> (&'static str, String) {
    if finished {
        match conclusion {
            "success" => ("✅", "passed".to_string()),
            "cancelled" => ("⏹", "cancelled".to_string()),
            other => ("❌", other.to_string()),
        }
    } else if matches!(status, "queued" | "pending" | "waiting" | "requested") {
        ("⏳", "queued".to_string())
    } else {
        ("🔄", "running".to_string())
    }
}

/// ` on <runner>` suffix for a job, using `runner_name` then falling back to
/// its `labels`. Empty string when neither is present.
fn job_runner(job: &Value) -> String {
    if let Some(name) = job["runner_name"].as_str().filter(|s| !s.is_empty()) {
        return format!("  on {name}");
    }
    let labels: Vec<&str> = job["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str())
        .collect();
    if labels.is_empty() {
        String::new()
    } else {
        format!("  on {}", labels.join(","))
    }
}

/// Map a GitHub Actions run object to the forge-neutral [`crate::CiRun`].
fn run_of(run: &Value) -> crate::CiRun {
    let status = match (run["status"].as_str(), run["conclusion"].as_str()) {
        (Some("completed"), Some("success")) => crate::CiStatus::Passed,
        (Some("completed"), Some("cancelled")) => crate::CiStatus::Cancelled,
        (Some("completed"), _) => crate::CiStatus::Failed,
        (Some("queued" | "pending" | "waiting" | "requested"), _) => crate::CiStatus::Queued,
        _ => crate::CiStatus::Running,
    };
    crate::CiRun {
        id: run["id"].as_u64().unwrap_or_default(),
        name: run["name"].as_str().unwrap_or_default().to_string(),
        branch: run["head_branch"].as_str().unwrap_or_default().to_string(),
        event: run["event"].as_str().unwrap_or_default().to_string(),
        status,
        url: run["html_url"].as_str().unwrap_or_default().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::api_base;

    #[test]
    fn enterprise_hosts_get_the_v3_prefix() {
        assert_eq!(api_base("github.com"), "https://api.github.com");
        assert_eq!(
            api_base("github.corp.example"),
            "https://github.corp.example/api/v3"
        );
    }

    use super::paths_from_github_tree;
    use serde_json::json;

    #[test]
    fn tree_keeps_blobs_drops_dirs_and_dedupes() {
        let tree = json!({
            "tree": [
                { "path": "src", "type": "tree" },
                { "path": "src/lib.rs", "type": "blob" },
                { "path": "src/lib.rs", "type": "blob" },
                { "path": "README.md", "type": "blob" },
            ]
        });
        let paths = paths_from_github_tree(&tree);
        assert_eq!(
            paths,
            vec!["src/lib.rs".to_string(), "README.md".to_string()]
        );
    }

    #[test]
    fn debug_redacts_token() {
        let dumped = format!("{:?}", super::GitHub::new("ghp_supersecret".to_string()));
        assert!(!dumped.contains("ghp_supersecret"), "{dumped}");
        assert!(dumped.contains("<redacted>"), "{dumped}");
    }
}
