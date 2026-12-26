//! Out-of-process plugin dispatch.
//!
//! When haw reaches a lifecycle [phase](crate::hooks::Hook), every plugin
//! registered in the manifest's `[plugins]` table that subscribes to that
//! phase is invoked as a standalone `haw-<name>` executable. The
//! `haw.plugin/1` context is passed both on the `HAW_JSON` env var and on
//! stdin; the phase name is passed as `--haw-phase <phase>`. Each plugin
//! prints a [`Report`] (`haw.plugin.report/1`) to stdout, which is parsed and
//! collected here.
//!
//! Dispatch is fail-open: a plugin binary that is missing or unregistered is
//! skipped, not treated as an error. A `pre-*` plugin that returns `ok: false`
//! is surfaced so the caller may abort; `post-*` reports are advisory.

use std::process::Command;

use crate::lock::LockError;
use crate::workspace::Workspace;

pub use haw_plugin::{
    Artifact, CONTRACT, Context, Finding, REPORT_SCHEMA, Repo, Report, ReportError as PluginError,
};

/// The outcome of dispatching one plugin for one phase.
#[derive(Debug, Clone, PartialEq)]
pub enum Dispatch {
    /// The plugin ran and produced a report.
    Ran(Report),
    /// The `haw-<name>` binary was not found on PATH; skipped (fail-open).
    Missing { plugin: String },
    /// The plugin ran but its stdout was not a valid report.
    Unparseable { plugin: String, detail: String },
}

impl Dispatch {
    /// The report, if the plugin ran and parsed cleanly.
    pub fn report(&self) -> Option<&Report> {
        match self {
            Dispatch::Ran(report) => Some(report),
            _ => None,
        }
    }
}

/// Anything that can spawn a plugin process and hand back its stdout.
///
/// Abstracted so callers can drive dispatch deterministically in tests
/// without spawning real processes.
pub trait PluginRunner {
    /// Run `haw-<plugin> --haw-phase <phase>` with `context` on both the
    /// `HAW_JSON` env var and stdin. Returns `Ok(None)` when the binary is
    /// missing (fail-open), `Ok(Some(stdout))` when it ran.
    fn run(
        &self,
        plugin: &str,
        phase: &str,
        context: &serde_json::Value,
    ) -> std::io::Result<Option<String>>;
}

/// The real runner: spawns `haw-<name>` out of process.
pub struct ProcessRunner;

impl PluginRunner for ProcessRunner {
    fn run(
        &self,
        plugin: &str,
        phase: &str,
        context: &serde_json::Value,
    ) -> std::io::Result<Option<String>> {
        use std::io::Write;

        let binary = format!("haw-{plugin}");
        let body = context.to_string();
        let spawned = Command::new(&binary)
            .arg("--haw-phase")
            .arg(phase)
            .env("HAW_JSON", &body)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body.as_bytes());
        }
        let output = child.wait_with_output()?;
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    }
}

/// Build the `haw.plugin/1` context of a workspace, for `phase` if any.
///
/// Each repo carries the commit pinned by `haw.lock`, or none when it is not
/// locked. An unreadable lock is an error, never an unlocked workspace.
pub fn context(ws: &Workspace, phase: Option<&str>) -> Result<Context, LockError> {
    let lock = ws.read_lock()?.unwrap_or_default();
    Ok(Context {
        schema: CONTRACT.to_string(),
        phase: phase.map(str::to_string),
        root: Some(ws.root.to_string_lossy().into_owned()),
        stack: ws.current_stack(),
        repos: ws
            .manifest
            .repos
            .iter()
            .map(|(name, repo)| Repo {
                name: name.clone(),
                path: ws
                    .root
                    .join(repo.checkout_path(name))
                    .to_string_lossy()
                    .into_owned(),
                rev: repo.rev.clone(),
                commit: lock.get(name).map(|locked| locked.rev.clone()),
                groups: repo.groups.clone(),
                deps: repo.deps.clone(),
            })
            .collect(),
    })
}

/// Dispatch every plugin subscribed to `phase` and collect their outcomes.
///
/// `subscriptions` is the manifest's `[plugins]` table. Only plugins that list
/// `phase` are invoked, in manifest order. Unregistered plugins are never run:
/// haw does not auto-discover binaries from PATH.
pub fn dispatch(
    runner: &dyn PluginRunner,
    subscriptions: &indexmap::IndexMap<String, Vec<String>>,
    phase: &str,
    context: &serde_json::Value,
) -> Vec<Dispatch> {
    let mut out = Vec::new();
    for (plugin, phases) in subscriptions {
        if !phases.iter().any(|p| p == phase) {
            continue;
        }
        match runner.run(plugin, phase, context) {
            Ok(None) => out.push(Dispatch::Missing {
                plugin: plugin.clone(),
            }),
            Ok(Some(stdout)) => match Report::parse(&stdout) {
                Ok(report) => out.push(Dispatch::Ran(report)),
                Err(err) => out.push(Dispatch::Unparseable {
                    plugin: plugin.clone(),
                    detail: err.to_string(),
                }),
            },
            Err(err) => out.push(Dispatch::Unparseable {
                plugin: plugin.clone(),
                detail: err.to_string(),
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use indexmap::IndexMap;

    fn sample_stdout(plugin: &str, ok: bool) -> String {
        serde_json::json!({
            "schema": REPORT_SCHEMA,
            "plugin": plugin,
            "phase": "post-build",
            "ok": ok,
            "summary": "did the thing",
            "artifacts": [{"path": "sbom.json", "kind": "sbom"}],
            "findings": [{"level": "info", "message": "all good"}],
        })
        .to_string()
    }

    struct CannedRunner {
        outputs: IndexMap<String, Option<String>>,
    }

    impl PluginRunner for CannedRunner {
        fn run(
            &self,
            plugin: &str,
            _phase: &str,
            _context: &serde_json::Value,
        ) -> std::io::Result<Option<String>> {
            Ok(self.outputs.get(plugin).cloned().flatten())
        }
    }

    #[test]
    fn parses_a_canned_report() {
        let report = Report::parse(&sample_stdout("sbom", true)).expect("parse");
        assert_eq!(report.plugin, "sbom");
        assert!(report.ok);
        assert_eq!(report.artifacts.len(), 1);
        assert_eq!(report.artifacts[0].kind, "sbom");
        assert_eq!(report.findings[0].level, "info");
    }

    #[test]
    fn rejects_wrong_schema() {
        let bad = serde_json::json!({
            "schema": "nope/9", "plugin": "x", "ok": true,
        })
        .to_string();
        assert!(matches!(
            Report::parse(&bad),
            Err(PluginError::WrongSchema { .. })
        ));
    }

    #[test]
    fn dispatch_only_runs_subscribed_plugins() {
        let mut outputs = IndexMap::new();
        outputs.insert("sbom".to_string(), Some(sample_stdout("sbom", true)));
        let runner = CannedRunner { outputs };

        let mut subs = IndexMap::new();
        subs.insert("sbom".to_string(), vec!["post-build".to_string()]);
        subs.insert("sign".to_string(), vec!["post-land".to_string()]);

        let ctx = serde_json::json!({"schema": CONTRACT});
        let results = dispatch(&runner, &subs, "post-build", &ctx);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].report().map(|r| r.plugin.as_str()), Some("sbom"));
    }

    #[test]
    fn missing_binary_is_skipped_fail_open() {
        let outputs: IndexMap<String, Option<String>> =
            [("ghost".to_string(), None)].into_iter().collect();
        let runner = CannedRunner { outputs };

        let mut subs = IndexMap::new();
        subs.insert("ghost".to_string(), vec!["post-build".to_string()]);

        let ctx = serde_json::json!({"schema": CONTRACT});
        let results = dispatch(&runner, &subs, "post-build", &ctx);

        assert_eq!(results.len(), 1);
        assert!(matches!(results[0], Dispatch::Missing { .. }));
    }

    #[test]
    fn unregistered_plugin_never_dispatched() {
        let outputs: IndexMap<String, Option<String>> = IndexMap::new();
        let runner = CannedRunner { outputs };
        let subs: IndexMap<String, Vec<String>> = IndexMap::new();
        let ctx = serde_json::json!({"schema": CONTRACT});
        let results = dispatch(&runner, &subs, "post-build", &ctx);
        assert!(results.is_empty());
    }

    #[test]
    fn context_carries_the_locked_commit_or_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("haw.toml"),
            "[repo.app]\nurl = \"https://example.com/app.git\"\nrev = \"main\"\ndeps = [\"hal\"]\n\n\
             [repo.hal]\nurl = \"https://example.com/hal.git\"\nrev = \"v1\"\n",
        )
        .unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        assert_eq!(context(&ws, None).unwrap().unlocked(), ["app", "hal"]);

        let lock = dir.path().join("haw.lock");
        std::fs::write(
            &lock,
            "version = 1\n\n[[repo]]\nname = \"app\"\nurl = \"https://example.com/app.git\"\n\
             path = \"app\"\nrev = \"0a1b2c\"\nsource-rev = \"main\"\nbranch = \"main\"\n",
        )
        .unwrap();
        let ctx = context(&ws, Some("pre-build")).unwrap();
        assert_eq!(ctx.phase.as_deref(), Some("pre-build"));
        assert_eq!(ctx.repos[0].rev, "main");
        assert_eq!(ctx.repos[0].commit.as_deref(), Some("0a1b2c"));
        assert_eq!(ctx.repos[0].deps, ["hal"]);
        assert_eq!(ctx.unlocked(), ["hal"]);

        std::fs::write(&lock, "not a lock").unwrap();
        assert!(context(&ws, None).is_err());
    }
}
