//! SBOM and provenance documents for the `haw evidence` bundle.
//!
//! Everything is derived from `haw.lock`: one component per locked repo, at
//! its exact commit. The dependencies *inside* each repo are out of scope, and
//! the documents say nothing about compiled artifacts. Output is a pure
//! function of the [`Baseline`], so equal inputs give equal bytes.

use serde_json::{Value, json};

use crate::lock::{LockedRepo, Lockfile};
use crate::plugin::Context;

const PROJECT: &str = "https://github.com/Nastwinns/hawser";

/// The locked composition the documents describe.
#[derive(Debug, Clone, Copy)]
pub struct Baseline<'a> {
    /// Supplies the `deps` edges between repos.
    pub context: &'a Context,
    /// Supplies the repos and their exact commits.
    pub lock: &'a Lockfile,
    /// SHA-256 of the lockfile bytes; identifies the baseline.
    pub lock_sha256: &'a str,
    /// Version of the `haw` producing the documents.
    pub tool_version: &'a str,
    /// Creation time, RFC 3339 in UTC (see [`timestamp`]).
    pub created: &'a str,
}

impl Baseline<'_> {
    /// The locked repos `repo` declares as `deps`.
    fn deps(&self, repo: &LockedRepo) -> Vec<&str> {
        self.context
            .repos
            .iter()
            .find(|declared| declared.name == repo.name)
            .map(|declared| declared.deps.as_slice())
            .unwrap_or_default()
            .iter()
            .map(String::as_str)
            .filter(|dep| self.lock.get(dep).is_some())
            .collect()
    }

    /// CycloneDX 1.5 JSON.
    pub fn cyclonedx(&self) -> Value {
        const ROOT: &str = "haw:composition";
        let reference = |name: &str| format!("repo:{name}");
        let components: Vec<Value> = self
            .lock
            .repos
            .iter()
            .map(|repo| {
                let mut component = json!({
                    "type": "application",
                    "bom-ref": reference(&repo.name),
                    "name": repo.name,
                    "version": repo.rev,
                    "purl": purl(repo),
                });
                if let Some(url) = public_url(&repo.url) {
                    component["externalReferences"] = json!([{ "type": "vcs", "url": url }]);
                }
                component
            })
            .collect();
        let mut dependencies = vec![json!({
            "ref": ROOT,
            "dependsOn": self.lock.repos.iter().map(|r| reference(&r.name)).collect::<Vec<_>>(),
        })];
        dependencies.extend(self.lock.repos.iter().map(|repo| {
            json!({
                "ref": reference(&repo.name),
                "dependsOn": self.deps(repo).into_iter().map(reference).collect::<Vec<_>>(),
            })
        }));
        json!({
            "bomFormat": "CycloneDX",
            "specVersion": "1.5",
            "version": 1,
            "metadata": {
                "timestamp": self.created,
                "tools": { "components": [
                    { "type": "application", "name": "haw", "version": self.tool_version }
                ] },
                "component": {
                    "type": "application",
                    "bom-ref": ROOT,
                    "name": "haw-composition",
                    "version": self.lock_sha256,
                },
            },
            "components": components,
            "dependencies": dependencies,
        })
    }

    /// SPDX 2.3 JSON. Suppliers are `NOASSERTION`: haw does not know them.
    pub fn spdx(&self) -> Value {
        const DOCUMENT: &str = "SPDXRef-DOCUMENT";
        // Indexed, because two names may sanitize to the same identifier.
        let id = |name: &str| {
            let index = self.lock.repos.iter().position(|r| r.name == name);
            let slug: String = name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            format!("SPDXRef-Repo-{}-{slug}", index.unwrap_or_default())
        };
        let packages: Vec<Value> = self
            .lock
            .repos
            .iter()
            .map(|repo| {
                json!({
                    "SPDXID": id(&repo.name),
                    "name": repo.name,
                    "versionInfo": repo.rev,
                    "supplier": "NOASSERTION",
                    "downloadLocation": vcs_uri(repo).unwrap_or_else(|| "NOASSERTION".to_string()),
                    "filesAnalyzed": false,
                    "externalRefs": [{
                        "referenceCategory": "PACKAGE-MANAGER",
                        "referenceType": "purl",
                        "referenceLocator": purl(repo),
                    }],
                })
            })
            .collect();
        let relationship = |from: String, kind: &str, to: String| {
            json!({
                "spdxElementId": from,
                "relationshipType": kind,
                "relatedSpdxElement": to,
            })
        };
        let mut relationships = Vec::new();
        for repo in &self.lock.repos {
            relationships.push(relationship(
                DOCUMENT.to_string(),
                "DESCRIBES",
                id(&repo.name),
            ));
            for dep in self.deps(repo) {
                relationships.push(relationship(id(&repo.name), "DEPENDS_ON", id(dep)));
            }
        }
        json!({
            "spdxVersion": "SPDX-2.3",
            "dataLicense": "CC0-1.0",
            "SPDXID": DOCUMENT,
            "name": "haw-composition",
            "documentNamespace": format!("{PROJECT}/spdx/{}/{}", self.lock_sha256, self.created),
            "creationInfo": {
                "created": self.created,
                "creators": [format!("Tool: haw-{}", self.tool_version)],
            },
            "packages": packages,
            "relationships": relationships,
        })
    }

    /// An unsigned in-toto statement with a SLSA v1 provenance predicate.
    ///
    /// `subjects` are the `(file name, SHA-256)` pairs of the bundle, so signing
    /// this one document covers them all. `tree_matches_lock` records whether
    /// the checkout was clean and on the locked commits when it was made.
    pub fn provenance(&self, subjects: &[(String, String)], tree_matches_lock: bool) -> Value {
        let subject: Vec<Value> = subjects
            .iter()
            .map(|(name, sha256)| json!({ "name": name, "digest": { "sha256": sha256 } }))
            .collect();
        let resolved: Vec<Value> = self
            .lock
            .repos
            .iter()
            .map(|repo| {
                let mut dependency =
                    json!({ "name": repo.name, "digest": { "gitCommit": repo.rev } });
                if let Some(uri) = vcs_uri(repo) {
                    dependency["uri"] = json!(uri);
                }
                dependency
            })
            .collect();
        json!({
            "_type": "https://in-toto.io/Statement/v1",
            "subject": subject,
            "predicateType": "https://slsa.dev/provenance/v1",
            "predicate": {
                "buildDefinition": {
                    "buildType": format!("{PROJECT}/evidence/v1"),
                    "externalParameters": { "lockSha256": self.lock_sha256 },
                    "internalParameters": { "treeMatchesLock": tree_matches_lock },
                    "resolvedDependencies": resolved,
                },
                "runDetails": {
                    "builder": {
                        "id": PROJECT,
                        "version": { "haw": self.tool_version },
                    },
                    "metadata": { "finishedOn": self.created },
                },
            },
        })
    }
}

/// `url` as an absolute URL without credentials, or `None` for a local path.
fn public_url(url: &str) -> Option<String> {
    if let Some((scheme, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = match authority.rsplit_once('@') {
            Some((user, host)) if scheme == "ssh" => {
                format!("{}@{host}", user.split(':').next().unwrap_or_default())
            }
            Some((_, host)) => host.to_string(),
            None => authority.to_string(),
        };
        return Some(format!("{scheme}://{host}/{path}"));
    }
    // scp-like `user@host:path`.
    let (login, path) = url.split_once(':')?;
    if !login.contains('@') || login.contains('/') {
        return None;
    }
    Some(format!("ssh://{login}/{}", path.trim_start_matches('/')))
}

/// SPDX / pip style VCS locator: `git+https://host/repo.git@<commit>`.
fn vcs_uri(repo: &LockedRepo) -> Option<String> {
    let url = public_url(&repo.url)?;
    let prefix = if url.starts_with("git://") {
        ""
    } else {
        "git+"
    };
    Some(format!("{prefix}{url}@{}", repo.rev))
}

fn purl(repo: &LockedRepo) -> String {
    let base = format!("pkg:generic/{}@{}", encode(&repo.name, ""), repo.rev);
    match vcs_uri(repo) {
        Some(uri) => format!("{base}?vcs_url={}", encode(&uri, ":/")),
        None => base,
    }
}

/// Percent-encode everything but unreserved characters and those in `keep`.
fn encode(text: &str, keep: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let c = char::from(byte);
        if c.is_ascii_alphanumeric() || "-._~".contains(c) || (c.is_ascii() && keep.contains(c)) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `SOURCE_DATE_EPOCH`, else the current time, as RFC 3339 in UTC. `None` when
/// `SOURCE_DATE_EPOCH` is not a number of seconds.
pub fn timestamp() -> Option<String> {
    let secs = match std::env::var("SOURCE_DATE_EPOCH") {
        Ok(epoch) => epoch.trim().parse().ok()?,
        Err(_) => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    };
    Some(rfc3339_utc(secs))
}

/// Format seconds since the Unix epoch as RFC 3339 in UTC.
fn rfc3339_utc(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Howard Hinnant's civil_from_days, for dates from 1970 on.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn locked(name: &str, url: &str, rev: &str) -> LockedRepo {
        LockedRepo {
            name: name.to_string(),
            url: url.to_string(),
            path: name.into(),
            rev: rev.to_string(),
            source_rev: "main".to_string(),
            branch: "main".to_string(),
            groups: Vec::new(),
        }
    }

    fn with_baseline(check: impl Fn(&Baseline)) {
        let context = Context::from_json(
            r#"{"schema":"haw.plugin/1","repos":[
                {"name":"app","path":"/ws/app","rev":"main","deps":["hal"]},
                {"name":"hal","path":"/ws/hal","rev":"main"},
                {"name":"local","path":"/ws/local","rev":"main"}]}"#,
        )
        .unwrap();
        let lock = Lockfile {
            version: 1,
            repos: vec![
                locked("app", "https://bob:s3cret@example.com/app.git", "aaa1"),
                locked("hal", "git@example.com:hal.git", "bbb2"),
                locked("local", "/srv/local", "ccc3"),
            ],
        };
        check(&Baseline {
            context: &context,
            lock: &lock,
            lock_sha256: "f00d",
            tool_version: "1.2.3",
            created: "2026-01-02T03:04:05Z",
        });
    }

    #[test]
    fn cyclonedx_lists_locked_commits_and_declared_deps_only() {
        with_baseline(|baseline| {
            let doc = baseline.cyclonedx();
            assert_eq!(doc["components"][0]["version"], "aaa1");
            assert_eq!(
                doc["components"][0]["purl"],
                "pkg:generic/app@aaa1?vcs_url=git%2Bhttps://example.com/app.git%40aaa1"
            );
            assert_eq!(
                doc["dependencies"],
                json!([
                    { "ref": "haw:composition", "dependsOn": ["repo:app", "repo:hal", "repo:local"] },
                    { "ref": "repo:app", "dependsOn": ["repo:hal"] },
                    { "ref": "repo:hal", "dependsOn": [] },
                    { "ref": "repo:local", "dependsOn": [] },
                ])
            );
        });
    }

    #[test]
    fn spdx_locates_each_repo_and_relates_declared_deps_only() {
        with_baseline(|baseline| {
            let doc = baseline.spdx();
            let locations: Vec<_> = doc["packages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["downloadLocation"].as_str().unwrap())
                .collect();
            assert_eq!(
                locations,
                [
                    "git+https://example.com/app.git@aaa1",
                    "git+ssh://git@example.com/hal.git@bbb2",
                    "NOASSERTION"
                ]
            );
            let depends: Vec<_> = doc["relationships"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["relationshipType"] == "DEPENDS_ON")
                .collect();
            assert_eq!(depends.len(), 1);
            assert_eq!(depends[0]["spdxElementId"], "SPDXRef-Repo-0-app");
            assert_eq!(depends[0]["relatedSpdxElement"], "SPDXRef-Repo-1-hal");
        });
    }

    #[test]
    fn provenance_binds_the_bundle_to_the_commits() {
        with_baseline(|baseline| {
            let doc = baseline.provenance(&[("haw.lock".to_string(), "f00d".to_string())], false);
            assert_eq!(doc["subject"][0]["digest"]["sha256"], "f00d");
            let build = &doc["predicate"]["buildDefinition"];
            assert_eq!(build["internalParameters"]["treeMatchesLock"], false);
            assert_eq!(
                build["resolvedDependencies"][1]["digest"]["gitCommit"],
                "bbb2"
            );
        });
    }

    #[test]
    fn no_document_leaks_credentials_or_local_paths() {
        with_baseline(|baseline| {
            for doc in [
                baseline.cyclonedx(),
                baseline.spdx(),
                baseline.provenance(&[], true),
            ] {
                let text = doc.to_string();
                assert!(!text.contains("s3cret"), "{text}");
                assert!(!text.contains("bob"), "{text}");
                assert!(!text.contains("/srv/local"), "{text}");
            }
        });
        assert_eq!(
            public_url("ssh://git:pw@example.com:7999/a/b.git").unwrap(),
            "ssh://git@example.com:7999/a/b.git"
        );
    }

    #[test]
    fn timestamps_are_rfc3339() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
