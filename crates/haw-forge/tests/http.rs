//! Offline HTTP tests: the three real forge clients against a loopback server.
//! `fixtures/README.md` says which answers were recorded and which are written
//! by hand from the vendors' documentation.
#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use haw_core::change::{ChangeRepo, Changeset};
use haw_core::workspace::Workspace;
use haw_forge::bitbucket::Bitbucket;
use haw_forge::github::GitHub;
use haw_forge::gitlab::GitLab;
use haw_forge::orchestrate::{self, RepoFailure};
use haw_forge::{Forge, ForgeError, ForgeFactory, ForgeKind, ForgeRefKind, PrState, detect};
use serde_json::{Value, json};
use support::{Reply, Request, Server, reply};

const GITHUB: &str = "https://github.com/acme/kernel.git";
const GITLAB: &str = "https://gitlab.com/acme/hal.git";
const BITBUCKET: &str = "https://bitbucket.org/acme/app.git";
const TOKEN: &str = "test-token";

macro_rules! fixture {
    ($path:literal) => {
        include_str!(concat!("fixtures/", $path))
    };
}

fn client(kind: ForgeKind, base: &str) -> Box<dyn Forge> {
    let token = TOKEN.to_string();
    match kind {
        ForgeKind::GitHub => Box::new(GitHub::new(token).with_api_base(base)),
        ForgeKind::GitLab => Box::new(GitLab::new(token).with_api_base(base)),
        ForgeKind::Bitbucket => Box::new(bitbucket(base)),
        ForgeKind::Unknown => unreachable!(),
    }
}

fn bitbucket(base: &str) -> Bitbucket {
    Bitbucket::new(TOKEN.to_string(), None)
        .with_api_base(base)
        .with_merge_poll_interval(Duration::ZERO)
}

/// Every forge with a repo URL it recognizes.
const ALL: [&str; 3] = [GITHUB, GITLAB, BITBUCKET];

fn api_error<T: std::fmt::Debug>(result: Result<T, ForgeError>) -> String {
    match result {
        Err(ForgeError::Api(message)) => message,
        other => panic!("expected an API error, got {other:?}"),
    }
}

fn named(range: std::ops::Range<usize>) -> Value {
    range
        .map(|i| json!({ "name": format!("b{i:03}") }))
        .collect()
}

// ---- parsing recorded answers and sending credentials

#[test]
fn github_reads_a_recorded_pull_request() {
    let server = Server::start(|req| match req.target.as_str() {
        "/repos/acme/kernel/pulls/1" => reply(200, fixture!("github/pull.json")),
        t if t.ends_with("/status") => reply(200, fixture!("github/commit_status.json")),
        t if t.contains("/reviews") => reply(200, "[]"),
        _ => reply(404, fixture!("github/not_found.json")),
    });
    let status = client(ForgeKind::GitHub, &server.base)
        .pr_status(GITHUB, 1)
        .unwrap();
    assert_eq!(status.state, PrState::Closed);
    assert!(!status.approved);
    assert_eq!(status.ci_passing, None, "no status reported yet");
    assert_eq!(status.url, "https://github.com/octocat/Hello-World/pull/1");
    for request in server.requests() {
        assert_eq!(request.header("authorization"), Some("Bearer test-token"));
        assert_eq!(request.header("user-agent"), Some("haw"));
    }
}

#[test]
fn gitlab_reads_a_recorded_merge_request() {
    let server = Server::start(|req| match req.target.as_str() {
        "/api/v4/projects/acme%2Fhal/merge_requests/1" => {
            reply(200, fixture!("gitlab/merge_request.json"))
        }
        t if t.ends_with("/approvals") => reply(200, json!({ "approved": true })),
        _ => reply(404, fixture!("gitlab/not_found.json")),
    });
    let status = client(ForgeKind::GitLab, &server.base)
        .pr_status(GITLAB, 1)
        .unwrap();
    assert_eq!(status.state, PrState::Merged);
    assert!(status.approved);
    assert_eq!(status.ci_passing, None);
    for request in server.requests() {
        assert_eq!(request.header("private-token"), Some(TOKEN));
    }
}

#[test]
fn bitbucket_sends_bearer_or_basic_credentials() {
    let server = Server::start(|_| reply(200, json!({ "values": [] })));
    bitbucket(&server.base).list_open_prs(BITBUCKET).unwrap();
    Bitbucket::new(TOKEN.to_string(), Some("me@example.com".to_string()))
        .with_api_base(&server.base)
        .list_open_prs(BITBUCKET)
        .unwrap();
    let sent = server.requests();
    assert_eq!(sent[0].header("authorization"), Some("Bearer test-token"));
    assert_eq!(
        sent[1].header("authorization"),
        Some("Basic bWVAZXhhbXBsZS5jb206dGVzdC10b2tlbg==")
    );
}

// ---- pagination

#[test]
fn github_and_gitlab_refs_span_pages_and_stop_at_the_short_one() {
    for (kind, url) in [(ForgeKind::GitHub, GITHUB), (ForgeKind::GitLab, GITLAB)] {
        let server = Server::start(move |req| {
            let page = match (req.target.contains("/branches"), &req.target) {
                (true, t) if t.ends_with("&page=1") => named(0..100),
                (true, t) if t.ends_with("&page=2") => named(100..105),
                (true, _) => named(0..100),
                (false, _) if kind == ForgeKind::GitLab => {
                    return reply(200, fixture!("gitlab/tags.json"));
                }
                (false, _) => json!([]),
            };
            reply(200, page)
        });
        let refs = client(kind, &server.base).list_refs(url).unwrap();
        let branches: Vec<_> = refs
            .iter()
            .filter(|r| r.kind == ForgeRefKind::Branch)
            .collect();
        assert_eq!(branches.len(), 105, "{kind:?}");
        assert_eq!(branches[104].name, "b104");
        assert_eq!(server.lines().len(), 3, "{:?}", server.lines());
        if kind == ForgeKind::GitLab {
            assert_eq!(refs.last().unwrap().name, "v19.6.3");
        }
    }
}

#[test]
fn github_refs_stop_at_the_cap() {
    let server = Server::start(|_| reply(200, named(0..100)));
    let refs = client(ForgeKind::GitHub, &server.base)
        .list_refs(GITHUB)
        .unwrap();
    assert_eq!(refs.len(), 2 * haw_forge::REFS_CAP);
    assert_eq!(server.lines().len(), 4);
}

#[test]
fn github_finds_an_approval_on_the_second_page_of_reviews() {
    let server = Server::start(|req| match req.target.as_str() {
        t if t.contains("/reviews") && t.ends_with("&page=1") => {
            reply(200, Value::from(vec![json!({ "state": "COMMENTED" }); 100]))
        }
        t if t.contains("/reviews") => reply(200, json!([{ "state": "APPROVED" }])),
        t if t.ends_with("/status") => reply(200, fixture!("github/commit_status.json")),
        _ => reply(200, fixture!("github/pull.json")),
    });
    let status = client(ForgeKind::GitHub, &server.base)
        .pr_status(GITHUB, 1)
        .unwrap();
    assert!(status.approved);
}

/// Recorded pages whose `next` link is pointed back at the test server.
fn bitbucket_tags(req: &Request) -> Reply {
    let page = match req.target.as_str() {
        t if t.contains("/refs/branches") => return reply(200, json!({ "values": [] })),
        t if t.ends_with("page=2") => {
            fixture!("bitbucket/tags_page2.json").replace("\"next\"", "\"next_page_not_served\"")
        }
        _ => fixture!("bitbucket/tags_page1.json").to_string(),
    };
    reply(
        200,
        page.replace("https://api.bitbucket.org/2.0", &req.base),
    )
}

#[test]
fn bitbucket_follows_recorded_next_links() {
    let server = Server::start(bitbucket_tags);
    let refs = bitbucket(&server.base).list_refs(BITBUCKET).unwrap();
    let names: Vec<_> = refs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names.len(), 4, "two tags on each of two pages: {names:?}");
    assert_eq!(names[..2], ["0.1.0", "0.1.1"]);
    assert_eq!(server.lines().len(), 3);
}

#[test]
fn bitbucket_never_follows_a_next_link_to_another_site() {
    let foreign = Server::start(|_| reply(200, json!({ "values": [] })));
    let link = format!("{}/steal", foreign.base);
    let server = Server::start(move |_| reply(200, json!({ "values": [], "next": link })));
    let error = api_error(bitbucket(&server.base).list_refs(BITBUCKET));
    assert!(error.contains("off-site"), "{error}");
    assert!(foreign.requests().is_empty(), "the token stayed home");
}

#[test]
fn bitbucket_pagination_ends_even_if_next_never_does() {
    let server = Server::start(|req| {
        reply(
            200,
            json!({ "values": [], "next": format!("{}/again", req.base) }),
        )
    });
    assert!(
        bitbucket(&server.base)
            .list_open_prs(BITBUCKET)
            .unwrap()
            .is_empty()
    );
    assert_eq!(server.lines().len(), 100);
}

// ---- errors

#[test]
fn not_found_quotes_the_forge_and_hides_the_token() {
    for (url, body, expected) in [
        (GITHUB, fixture!("github/not_found.json"), "Not Found"),
        (GITLAB, fixture!("gitlab/not_found.json"), "404 Not found"),
        (
            BITBUCKET,
            r#"{"type":"error","error":{"message":"no access"}}"#,
            "no access",
        ),
    ] {
        let server = Server::start(move |_| reply(404, body));
        let error = api_error(client(detect(url), &server.base).pr_status(url, 9));
        assert!(error.contains("404"), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains(TOKEN), "{error}");
        assert_eq!(server.lines().len(), 1, "a 404 is not retried");
    }
}

#[test]
fn a_success_that_is_not_json_is_an_error() {
    for url in ALL {
        let server = Server::start(|_| reply(200, "<html>login</html>"));
        let error = api_error(client(detect(url), &server.base).pr_status(url, 1));
        assert!(error.contains("invalid JSON"), "{error}");
    }
}

#[test]
fn a_gateway_error_is_retried_on_reads_but_never_on_merges() {
    for url in ALL {
        let calls = AtomicUsize::new(0);
        let server = Server::start(move |_| match calls.fetch_add(1, Ordering::SeqCst) {
            0 => reply(503, "busy"),
            _ => reply(200, "[]"),
        });
        client(detect(url), &server.base)
            .list_open_prs(url)
            .unwrap();
        assert_eq!(server.lines().len(), 2, "{url}");

        let server = Server::start(|_| reply(503, "busy"));
        api_error(client(detect(url), &server.base).merge_pr(url, 1));
        assert_eq!(
            server.lines().len(),
            1,
            "{url}: the merge may have gone through"
        );
    }
}

#[test]
fn a_redirect_to_another_host_is_refused() {
    let foreign = Server::start(|_| reply(200, "secret"));
    let port = foreign.base.rsplit(':').next().unwrap().to_string();
    let target = format!("http://localhost:{port}/");
    for url in ALL {
        let target = target.clone();
        let server = Server::start(move |_| reply(302, "").header("location", &target));
        let error = api_error(client(detect(url), &server.base).pr_status(url, 1));
        assert!(error.contains("302"), "{error}");
    }
    assert!(foreign.requests().is_empty());
}

// ---- rate limits

#[test]
fn a_rate_limit_without_a_short_wait_fails_at_once() {
    type Answer = fn() -> Reply;
    let cases: [(&str, Answer, Option<u64>); 5] = [
        // Primary limit: 403 with an exhausted quota.
        (
            GITHUB,
            || reply(403, "{}").header("x-ratelimit-remaining", 0),
            None,
        ),
        // Secondary limit: 403 with a wait.
        (
            GITHUB,
            || reply(403, "{}").header("retry-after", 60),
            Some(60),
        ),
        (GITHUB, || reply(429, "{}"), None),
        (
            GITLAB,
            || reply(429, "Retry later").header("retry-after", 3600),
            Some(3600),
        ),
        (
            BITBUCKET,
            || reply(429, fixture!("bitbucket/rate_limited.txt")),
            None,
        ),
    ];
    for (url, answer, expected) in cases {
        let server = Server::start(move |_| answer());
        match client(detect(url), &server.base).pr_status(url, 1) {
            Err(ForgeError::RateLimited { retry_after, .. }) => assert_eq!(retry_after, expected),
            other => panic!("{url}: {other:?}"),
        }
        assert_eq!(server.lines().len(), 1, "{url}");
    }
}

#[test]
fn a_short_retry_after_is_honoured_even_for_a_merge() {
    for url in ALL {
        let calls = AtomicUsize::new(0);
        let server = Server::start(move |_| match calls.fetch_add(1, Ordering::SeqCst) {
            0 => reply(429, "").header("retry-after", 0),
            _ => reply(200, "{}"),
        });
        client(detect(url), &server.base).merge_pr(url, 1).unwrap();
        assert_eq!(server.lines().len(), 2, "{url}");
    }
}

#[test]
fn retries_on_a_rate_limit_are_bounded() {
    let server = Server::start(|_| reply(429, "").header("retry-after", 0));
    let result = client(ForgeKind::GitLab, &server.base).merge_pr(GITLAB, 1);
    assert!(matches!(result, Err(ForgeError::RateLimited { .. })));
    assert_eq!(server.lines().len(), 3);
}

#[test]
fn a_plain_forbidden_is_not_mistaken_for_a_rate_limit() {
    let server = Server::start(|_| {
        reply(403, json!({ "message": "Resource not accessible" }))
            .header("x-ratelimit-remaining", 4999)
    });
    let error = api_error(client(ForgeKind::GitHub, &server.base).merge_pr(GITHUB, 1));
    assert!(error.contains("Resource not accessible"), "{error}");
}

// ---- Bitbucket specifics

fn accepted(req: &Request) -> Reply {
    reply(202, "").header("location", format!("{}/task/1", req.base))
}

#[test]
fn bitbucket_waits_for_an_accepted_merge_to_land() {
    let polls = AtomicUsize::new(0);
    let server = Server::start(move |req| {
        if req.method == "POST" {
            return accepted(req);
        }
        let state = ["PENDING", "SUCCESS"][polls.fetch_add(1, Ordering::SeqCst).min(1)];
        reply(200, json!({ "task_status": state }))
    });
    bitbucket(&server.base).merge_pr(BITBUCKET, 3).unwrap();
    assert_eq!(
        server.lines(),
        [
            "POST /repositories/acme/app/pullrequests/3/merge",
            "GET /task/1",
            "GET /task/1"
        ]
    );
}

#[test]
fn bitbucket_reports_a_merge_that_only_got_queued() {
    let queued = Server::start(|req| match req.method.as_str() {
        "POST" => accepted(req),
        _ => reply(200, json!({ "task_status": "PENDING" })),
    });
    let no_task = Server::start(|_| reply(202, ""));
    for server in [queued, no_task] {
        let result = bitbucket(&server.base).merge_pr(BITBUCKET, 3);
        assert!(
            matches!(result, Err(ForgeError::MergePending(3))),
            "{result:?}"
        );
    }
}

#[test]
fn bitbucket_reports_a_failed_merge_task() {
    let server = Server::start(|req| match req.method.as_str() {
        "POST" => accepted(req),
        _ => reply(
            400,
            json!({ "type": "error", "error": { "message": "conflicts" } }),
        ),
    });
    let error = api_error(bitbucket(&server.base).merge_pr(BITBUCKET, 3));
    assert!(error.contains("conflicts"), "{error}");
}

#[test]
fn bitbucket_update_keeps_title_and_reviewers() {
    let server = Server::start(|_| {
        reply(
            200,
            json!({ "title": "T", "description": "old", "reviewers": [{ "uuid": "{r1}", "type": "user" }] }),
        )
    });
    bitbucket(&server.base)
        .update_pr_body(BITBUCKET, 3, "new")
        .unwrap();
    let put = server.requests().pop().unwrap();
    assert_eq!(put.line(), "PUT /repositories/acme/app/pullrequests/3");
    assert_eq!(
        put.json(),
        json!({ "title": "T", "description": "new", "reviewers": [{ "uuid": "{r1}" }] })
    );
}

#[test]
fn bitbucket_sees_a_failure_beyond_the_first_statuses() {
    let server = Server::start(|req| {
        if req.target.contains("/statuses") {
            let mut values = vec![json!({ "state": "SUCCESSFUL" }); 40];
            values.push(json!({ "state": "FAILED" }));
            return reply(200, json!({ "values": values }));
        }
        reply(
            200,
            json!({ "state": "OPEN", "draft": true, "source": { "commit": { "hash": "abc" } } }),
        )
    });
    let status = bitbucket(&server.base).pr_status(BITBUCKET, 3).unwrap();
    assert_eq!(status.ci_passing, Some(false));
    assert_eq!(status.state, PrState::Draft);
}

#[test]
fn bitbucket_data_center_is_refused_without_a_request() {
    let server = Server::start(|_| reply(200, "{}"));
    let result =
        bitbucket(&server.base).merge_pr("ssh://git@bitbucket.corp.example:7999/team/app.git", 1);
    assert!(
        matches!(result, Err(ForgeError::NotImplemented(_))),
        "{result:?}"
    );
    assert!(server.requests().is_empty());
}

#[test]
fn bitbucket_checkout_ref_is_the_source_branch_unless_forked() {
    let server = Server::start(|req| {
        let from = if req.target.ends_with("/1") {
            "acme/app"
        } else {
            "someone/app"
        };
        reply(
            200,
            json!({
                "source": { "branch": { "name": "change/F-1" }, "repository": { "full_name": from } },
                "destination": { "repository": { "full_name": "acme/app" } }
            }),
        )
    });
    let forge = bitbucket(&server.base);
    assert_eq!(
        forge.pr_source_ref(BITBUCKET, 1).unwrap(),
        "refs/heads/change/F-1"
    );
    assert!(matches!(
        forge.pr_source_ref(BITBUCKET, 2),
        Err(ForgeError::NotImplemented(_))
    ));
}

// ---- landing a changeset across the three forges

/// kernel (GitHub) <- hal (GitLab) <- app (Bitbucket), changeset listed backwards.
fn fleet(dir: &Path) -> Workspace {
    std::fs::write(
        dir.join("haw.toml"),
        format!(
            "[repo.app]\nurl = \"{BITBUCKET}\"\nrev = \"main\"\ndeps = [\"hal\"]\n\n\
             [repo.hal]\nurl = \"{GITLAB}\"\nrev = \"main\"\ndeps = [\"kernel\"]\n\n\
             [repo.kernel]\nurl = \"{GITHUB}\"\nrev = \"main\"\n\n\
             [stack.s]\nrepos = [\"app\", \"hal\", \"kernel\"]\n"
        ),
    )
    .unwrap();
    let ws = Workspace::open(dir).unwrap();
    let repos = ["app", "hal", "kernel"]
        .map(|name| ChangeRepo {
            name: name.to_string(),
            branch: "change/F-1".to_string(),
            pr_url: Some(format!("https://example.com/{name}")),
            pr_number: Some(1),
        })
        .to_vec();
    Changeset {
        id: "F-1".to_string(),
        labels: Vec::new(),
        repos,
    }
    .save(&ws)
    .unwrap();
    ws
}

struct Local(String);

impl ForgeFactory for Local {
    fn client_for(&self, url: &str, hint: Option<ForgeKind>) -> Result<Box<dyn Forge>, ForgeError> {
        Ok(client(hint.unwrap_or_else(|| detect(url)), &self.0))
    }
}

/// Plays all three forges and remembers what was merged. `refuse` answers the
/// merge of a repo itself while it returns `Some`.
fn three_forges(refuse: impl Fn(&str, &Request) -> Option<Reply> + Send + 'static) -> Server {
    let merged: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    Server::start(move |req| {
        let target = req.target.as_str();
        let Some(repo) = ["kernel", "hal", "app"].into_iter().find(|name| {
            target.contains(&format!("acme/{name}/")) || target.contains(&format!("acme%2F{name}/"))
        }) else {
            return reply(200, json!({ "task_status": "PENDING" }));
        };
        let mut merged = merged.lock().unwrap();
        if req.method != "GET" {
            return refuse(repo, req).unwrap_or_else(|| {
                merged.push(repo);
                reply(200, "{}")
            });
        }
        let done = merged.contains(&repo);
        match (repo, done) {
            _ if target.contains("/reviews") => reply(200, "[]"),
            _ if target.contains("/approvals") => reply(200, "{}"),
            ("kernel", _) => reply(200, json!({ "state": "open", "merged": done })),
            ("hal", true) => reply(200, json!({ "state": "merged" })),
            ("app", true) => reply(200, json!({ "state": "MERGED" })),
            _ => reply(200, json!({ "state": "OPEN" })),
        }
    })
}

fn merges(server: &Server) -> Vec<String> {
    server
        .lines()
        .into_iter()
        .filter(|line| !line.starts_with("GET"))
        .collect()
}

const MERGE_KERNEL: &str = "PUT /repos/acme/kernel/pulls/1/merge";
const MERGE_HAL: &str = "PUT /api/v4/projects/acme%2Fhal/merge_requests/1/merge";
const MERGE_APP: &str = "POST /repositories/acme/app/pullrequests/1/merge";

#[test]
fn land_merges_dependencies_first_across_forges() {
    let dir = tempfile::tempdir().unwrap();
    let ws = fleet(dir.path());
    let server = three_forges(|_, _| None);
    let outcomes = orchestrate::land(&ws, &Local(server.base.clone()), "F-1").unwrap();
    assert!(outcomes.iter().all(|o| o.result.is_ok()), "{outcomes:?}");
    assert_eq!(merges(&server), [MERGE_KERNEL, MERGE_HAL, MERGE_APP]);
}

#[test]
fn land_stops_at_a_failure_in_the_middle_and_resumes_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let ws = fleet(dir.path());
    let blocked = Arc::new(AtomicBool::new(true));
    let gate = Arc::clone(&blocked);
    let server = three_forges(move |repo, _| {
        (repo == "hal" && gate.load(Ordering::SeqCst))
            .then(|| reply(405, json!({ "message": "405 Method Not Allowed" })))
    });
    let factory = Local(server.base.clone());

    let outcomes = orchestrate::land(&ws, &factory, "F-1").unwrap();
    let names: Vec<_> = outcomes.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["kernel", "hal"], "app is never attempted");
    assert_eq!(outcomes[0].result.as_deref().unwrap(), "merged");
    assert!(matches!(
        outcomes[1].result,
        Err(RepoFailure::Forge(ForgeError::Api(_)))
    ));
    assert_eq!(merges(&server), [MERGE_KERNEL, MERGE_HAL]);
    assert!(
        !server.lines().iter().any(|line| line.contains("acme/app")),
        "no request at all reached the dependent repo"
    );

    blocked.store(false, Ordering::SeqCst);
    let outcomes = orchestrate::land(&ws, &factory, "F-1").unwrap();
    let results: Vec<_> = outcomes
        .iter()
        .map(|o| o.result.as_deref().unwrap())
        .collect();
    assert_eq!(results, ["already merged", "merged", "merged"]);
    assert_eq!(
        merges(&server),
        [MERGE_KERNEL, MERGE_HAL, MERGE_HAL, MERGE_APP],
        "kernel is not merged twice"
    );
}

#[test]
fn land_stops_on_a_rate_limit_in_the_middle() {
    let dir = tempfile::tempdir().unwrap();
    let ws = fleet(dir.path());
    let server = three_forges(|repo, _| {
        (repo == "hal").then(|| reply(429, "Retry later").header("retry-after", 600))
    });
    let outcomes = orchestrate::land(&ws, &Local(server.base.clone()), "F-1").unwrap();
    assert!(matches!(
        outcomes.last().unwrap().result,
        Err(RepoFailure::Forge(ForgeError::RateLimited {
            retry_after: Some(600),
            ..
        }))
    ));
    assert_eq!(merges(&server), [MERGE_KERNEL, MERGE_HAL]);
}

/// A queued Bitbucket merge must hold back the repos that depend on it.
#[test]
fn land_does_not_pass_a_merge_that_is_only_queued() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("haw.toml"),
        format!(
            "[repo.kernel]\nurl = \"{GITHUB}\"\nrev = \"main\"\ndeps = [\"app\"]\n\n\
             [repo.app]\nurl = \"{BITBUCKET}\"\nrev = \"main\"\n\n\
             [stack.s]\nrepos = [\"kernel\", \"app\"]\n"
        ),
    )
    .unwrap();
    let ws = Workspace::open(dir.path()).unwrap();
    Changeset {
        id: "F-1".to_string(),
        labels: Vec::new(),
        repos: ["kernel", "app"]
            .map(|name| ChangeRepo {
                name: name.to_string(),
                branch: "change/F-1".to_string(),
                pr_url: None,
                pr_number: Some(1),
            })
            .to_vec(),
    }
    .save(&ws)
    .unwrap();
    let server = three_forges(|repo, req| (repo == "app").then(|| accepted(req)));
    let outcomes = orchestrate::land(&ws, &Local(server.base.clone()), "F-1").unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(
        outcomes[0].result,
        Err(RepoFailure::Forge(ForgeError::MergePending(1)))
    ));
    assert_eq!(merges(&server), [MERGE_APP]);
}
