//! SDK for authoring `haw-<name>` plugins.
//!
//! A plugin is a standalone executable haw dispatches out-of-process (see
//! `docs/PLUGINS.md`). haw passes the `haw.plugin/1` context on the `HAW_JSON`
//! env var (falling back to stdin) and the lifecycle phase as `--haw-phase
//! <phase>`. The plugin prints a `haw.plugin.report/1` report to stdout.
//!
//! This crate is the single Rust definition of that contract: haw and every
//! first-party plugin use these types. A plugin in another language only needs
//! to speak the JSON. A minimal plugin:
//!
//! ```no_run
//! use haw_plugin::{run, Report};
//!
//! fn main() {
//!     run("sbom", |ctx, phase| {
//!         Report::new("sbom", phase)
//!             .ok(true)
//!             .summary(format!("scanned {} repo(s)", ctx.repos.len()))
//!             .artifact("sbom.json", "sbom")
//!             .finding("info", "no vulnerabilities")
//!     });
//! }
//! ```

use std::io::Read;

use serde::{Deserialize, Serialize};

/// The wire-contract version this SDK targets.
pub const CONTRACT: &str = "haw.plugin/1";

/// The report-schema version plugins emit on stdout.
pub const REPORT_SCHEMA: &str = "haw.plugin.report/1";

/// The `haw.plugin/1` context haw hands a plugin.
///
/// Outside a workspace only `schema` is present; `root`, `stack`, and `repos`
/// are absent and deserialize to their empty defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// Schema tag; equals [`CONTRACT`].
    pub schema: String,
    /// The lifecycle phase, when dispatched via `[plugins]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Absolute workspace root, when inside a workspace.
    #[serde(default)]
    pub root: Option<String>,
    /// The active stack, if any.
    #[serde(default)]
    pub stack: Option<String>,
    /// The workspace's repos.
    #[serde(default)]
    pub repos: Vec<Repo>,
}

/// One repo entry in the context.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    /// Absolute checkout path.
    pub path: String,
    /// The revision written in the manifest: a branch, a tag or a commit. Never
    /// record it as a commit; use [`Repo::commit`].
    pub rev: String,
    /// The exact commit `haw.lock` pins, or `None` when the repo is not locked.
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    /// Names of the repos this one depends on, as declared in the manifest.
    #[serde(default)]
    pub deps: Vec<String>,
}

/// Errors reading the plugin context.
#[derive(Debug)]
pub enum ContextError {
    /// Neither `HAW_JSON` nor stdin carried a context.
    Missing,
    /// The context was present but could not be read from stdin.
    Io(std::io::Error),
    /// The context JSON did not match `haw.plugin/1`.
    Parse(serde_json::Error),
    /// The context declares another schema.
    WrongSchema(String),
}

impl std::fmt::Display for ContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContextError::Missing => write!(f, "no haw.plugin/1 context on HAW_JSON or stdin"),
            ContextError::Io(err) => write!(f, "reading context from stdin: {err}"),
            ContextError::Parse(err) => write!(f, "parsing haw.plugin/1 context: {err}"),
            ContextError::WrongSchema(got) => write!(f, "unexpected context schema `{got}`"),
        }
    }
}

impl std::error::Error for ContextError {}

impl Context {
    /// Read the context from the `HAW_JSON` env var, falling back to stdin.
    pub fn load() -> Result<Context, ContextError> {
        let raw = match std::env::var("HAW_JSON") {
            Ok(value) if !value.trim().is_empty() => value,
            _ => {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(ContextError::Io)?;
                if buf.trim().is_empty() {
                    return Err(ContextError::Missing);
                }
                buf
            }
        };
        Self::from_json(&raw)
    }

    /// Parse a context from a JSON string.
    pub fn from_json(raw: &str) -> Result<Context, ContextError> {
        let ctx: Context = serde_json::from_str(raw.trim()).map_err(ContextError::Parse)?;
        if ctx.schema != CONTRACT {
            return Err(ContextError::WrongSchema(ctx.schema));
        }
        Ok(ctx)
    }

    /// Names of the repos without a locked commit. A plugin that records what
    /// shipped must refuse to run while this is not empty.
    pub fn unlocked(&self) -> Vec<&str> {
        self.repos
            .iter()
            .filter(|repo| repo.commit.is_none())
            .map(|repo| repo.name.as_str())
            .collect()
    }
}

/// A `haw.plugin.report/1` document a plugin emits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// Schema tag; equals [`REPORT_SCHEMA`].
    pub schema: String,
    pub plugin: String,
    #[serde(default)]
    pub phase: Option<String>,
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

/// One artifact a plugin produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    /// One of `sbom`, `signature`, `provenance`, `log`, `report`.
    pub kind: String,
}

/// One finding a plugin surfaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    /// One of `info`, `warn`, `error`.
    pub level: String,
    pub message: String,
}

impl Finding {
    /// An `info` finding.
    pub fn info(message: impl Into<String>) -> Finding {
        Finding::new("info", message)
    }

    /// A `warn` finding.
    pub fn warn(message: impl Into<String>) -> Finding {
        Finding::new("warn", message)
    }

    /// An `error` finding.
    pub fn error(message: impl Into<String>) -> Finding {
        Finding::new("error", message)
    }

    fn new(level: impl Into<String>, message: impl Into<String>) -> Finding {
        Finding {
            level: level.into(),
            message: message.into(),
        }
    }
}

/// Errors parsing a plugin's report.
#[derive(Debug)]
pub enum ReportError {
    /// The output is not a `haw.plugin.report/1` document.
    BadReport(serde_json::Error),
    /// The report declares another schema.
    WrongSchema {
        /// The declared schema.
        got: String,
    },
}

impl std::fmt::Display for ReportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReportError::BadReport(err) => {
                write!(f, "plugin produced no parseable report: {err}")
            }
            ReportError::WrongSchema { got } => {
                write!(f, "report declares unexpected schema `{got}`")
            }
        }
    }
}

impl std::error::Error for ReportError {}

impl Report {
    /// Parse a `haw.plugin.report/1` document from a plugin's stdout.
    pub fn parse(stdout: &str) -> Result<Report, ReportError> {
        let report: Report = serde_json::from_str(stdout.trim()).map_err(ReportError::BadReport)?;
        if report.schema != REPORT_SCHEMA {
            return Err(ReportError::WrongSchema { got: report.schema });
        }
        Ok(report)
    }

    /// Whether any finding is an `error`.
    pub fn has_errors(&self) -> bool {
        self.findings.iter().any(|f| f.level == "error")
    }

    /// Start a report for `plugin` and `phase`, defaulting to `ok: true`.
    pub fn new(plugin: impl Into<String>, phase: Option<&str>) -> Report {
        Report {
            schema: REPORT_SCHEMA.to_string(),
            plugin: plugin.into(),
            phase: phase.map(str::to_string),
            ok: true,
            summary: String::new(),
            artifacts: Vec::new(),
            findings: Vec::new(),
        }
    }

    /// Set the pass/fail flag.
    pub fn ok(mut self, ok: bool) -> Report {
        self.ok = ok;
        self
    }

    /// Set the human summary line.
    pub fn summary(mut self, summary: impl Into<String>) -> Report {
        self.summary = summary.into();
        self
    }

    /// Add an artifact (`kind` is one of `sbom`, `signature`, `provenance`,
    /// `log`, `report`).
    pub fn artifact(mut self, path: impl Into<String>, kind: impl Into<String>) -> Report {
        self.artifacts.push(Artifact {
            path: path.into(),
            kind: kind.into(),
        });
        self
    }

    /// Add a finding (`level` is one of `info`, `warn`, `error`).
    pub fn finding(mut self, level: impl Into<String>, message: impl Into<String>) -> Report {
        self.findings.push(Finding::new(level, message));
        self
    }

    /// Serialize to the `haw.plugin.report/1` JSON string.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                "{{\"schema\":\"{REPORT_SCHEMA}\",\"plugin\":\"{}\",\"ok\":false,\"summary\":\"report serialization failed\"}}",
                self.plugin
            )
        })
    }

    /// Print the report to stdout as a single line.
    pub fn emit(&self) {
        println!("{}", self.to_json());
    }
}

/// Read the `--haw-phase <name>` argument from an argv slice, if present.
pub fn phase_arg(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--haw-phase" {
            return it.next().cloned();
        }
        if let Some(rest) = arg.strip_prefix("--haw-phase=") {
            return Some(rest.to_string());
        }
    }
    None
}

/// Entry helper for a `haw-<name>` binary.
///
/// Loads the context, reads the `--haw-phase` argument, runs `body`, prints the
/// resulting report, and exits with status `0` when `ok` is `true`, else `1`.
/// If the context cannot be loaded, prints a failing report and exits `1`.
pub fn run<F>(plugin: &str, body: F) -> !
where
    F: FnOnce(&Context, Option<&str>) -> Report,
{
    let args: Vec<String> = std::env::args().skip(1).collect();
    let phase = phase_arg(&args);
    let report = match Context::load() {
        Ok(ctx) => body(&ctx, phase.as_deref()),
        Err(err) => Report::new(plugin, phase.as_deref())
            .ok(false)
            .summary(err.to_string()),
    };
    report.emit();
    std::process::exit(if report.ok { 0 } else { 1 });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn context_round_trips() {
        let json = serde_json::json!({
            "schema": CONTRACT,
            "phase": "post-build",
            "root": "/ws",
            "stack": "prod",
            "repos": [{
                "name": "api",
                "path": "/ws/api",
                "rev": "abc123",
                "commit": "0a1b2c",
                "groups": ["core"],
                "deps": ["hal"],
            }],
        })
        .to_string();

        let ctx = Context::from_json(&json).expect("parse");
        assert_eq!(ctx.schema, CONTRACT);
        assert_eq!(ctx.phase.as_deref(), Some("post-build"));
        assert_eq!(ctx.root.as_deref(), Some("/ws"));
        assert_eq!(ctx.repos.len(), 1);
        assert_eq!(ctx.repos[0].name, "api");
        assert_eq!(ctx.repos[0].groups, vec!["core".to_string()]);

        let back = serde_json::to_string(&ctx).unwrap();
        let reparsed = Context::from_json(&back).unwrap();
        assert_eq!(ctx, reparsed);
    }

    #[test]
    fn context_outside_workspace() {
        let ctx = Context::from_json(r#"{"schema":"haw.plugin/1"}"#).unwrap();
        assert_eq!(ctx.schema, CONTRACT);
        assert!(ctx.root.is_none());
        assert!(ctx.repos.is_empty());
    }

    #[test]
    fn a_context_without_commits_is_unlocked() {
        let ctx = Context::from_json(
            r#"{"schema":"haw.plugin/1","repos":[{"name":"a","path":"/a","rev":"main"}]}"#,
        )
        .unwrap();
        assert_eq!(ctx.unlocked(), ["a"]);
        assert!(matches!(
            Context::from_json(r#"{"schema":"other/1"}"#),
            Err(ContextError::WrongSchema(_))
        ));
    }

    #[test]
    fn report_builds_and_round_trips() {
        let report = Report::new("sbom", Some("post-build"))
            .ok(true)
            .summary("scanned 3 repos")
            .artifact("sbom.json", "sbom")
            .finding("info", "clean");

        let json = report.to_json();
        let reparsed: Report = serde_json::from_str(&json).unwrap();
        assert_eq!(report, reparsed);
        assert_eq!(reparsed.schema, REPORT_SCHEMA);
        assert!(reparsed.ok);
        assert_eq!(reparsed.artifacts[0].kind, "sbom");
        assert_eq!(reparsed.findings[0].level, "info");
    }

    #[test]
    fn phase_arg_parsing() {
        assert_eq!(
            phase_arg(&["--haw-phase".to_string(), "pre-test".to_string()]),
            Some("pre-test".to_string())
        );
        assert_eq!(
            phase_arg(&["--haw-phase=post-land".to_string()]),
            Some("post-land".to_string())
        );
        assert_eq!(phase_arg(&["--other".to_string()]), None);
    }
}
