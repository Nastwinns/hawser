//! `haw-artifact` — a standalone haw plugin binary that produces build provenance
//! and orchestrates signing of that provenance.
//!
//! It consumes the `haw.plugin/1` context (from the `HAW_JSON` environment variable,
//! falling back to stdin), emits an in-toto / SLSA-style provenance statement binding
//! subject artifacts to the pinned repository materials, optionally signs the statement
//! by shelling out to `cosign` or `minisign`, and can verify a previously produced
//! statement against the current context and on-disk artifacts.
//!
//! All output is deterministic: digests are derived from file bytes and any timestamp
//! is taken from `SOURCE_DATE_EPOCH` (never the wall clock).

use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use haw_plugin::{Artifact, Context, Finding, Report};
use serde_json::{Value, json};

/// Plugin name reported in the output.
const PLUGIN_NAME: &str = "haw-artifact";
/// in-toto Statement type URI.
const STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";
/// SLSA provenance predicate type URI.
const PREDICATE_TYPE: &str = "https://slsa.dev/provenance/v1";
/// Default output directory for produced artifacts.
const DEFAULT_OUT: &str = ".haw/provenance";

/// Parsed command-line arguments.
#[derive(Debug, Default)]
struct Cli {
    phase: Option<String>,
    out: Option<PathBuf>,
    subjects: Vec<PathBuf>,
    sign: bool,
    verify: Option<PathBuf>,
    help: bool,
}

/// Error type for all fallible plugin operations.
#[derive(Debug)]
enum ArtifactError {
    Usage(String),
    Io(String),
    Parse(String),
    Digest(String),
    Unlocked(String),
}

impl std::fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArtifactError::Usage(m) => write!(f, "usage error: {m}"),
            ArtifactError::Io(m) => write!(f, "io error: {m}"),
            ArtifactError::Parse(m) => write!(f, "parse error: {m}"),
            ArtifactError::Digest(m) => write!(f, "digest error: {m}"),
            ArtifactError::Unlocked(m) => {
                write!(f, "no locked commit for {m}; run `haw lock` first")
            }
        }
    }
}

impl std::error::Error for ArtifactError {}

/// Usage text shown for `--help`.
const HELP: &str = "\
haw-artifact — build provenance and signature orchestration

USAGE:
    haw-artifact [OPTIONS]

OPTIONS:
    --haw-phase <name>     Phase name echoed into the report
    --out <dir>            Output directory (default: .haw/provenance)
    --subject <file>       Artifact to attest/sign (repeatable)
    --sign                 Attempt signing if cosign/minisign is on PATH
    --verify <file>        Verify an existing provenance statement (fail-closed)
    --help                 Print this help

INPUT:
    haw.plugin/1 context via HAW_JSON env var (fallback: stdin)

OUTPUT:
    haw.plugin.report/1 JSON on stdout
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(err) => {
            let report = Report::new(PLUGIN_NAME, haw_plugin::phase_arg(&args).as_deref())
                .ok(false)
                .summary(err.to_string())
                .finding("error", err.to_string());
            print_report(&report);
            ExitCode::FAILURE
        }
    }
}

/// Drives argument parsing, dispatch and reporting; returns the process exit code.
fn run(args: &[String]) -> Result<ExitCode, ArtifactError> {
    let cli = parse_args(args)?;
    if cli.help {
        print!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(prov_path) = cli.verify.clone() {
        let ctx = read_context()?;
        let mut report = verify(&ctx, &prov_path)?;
        report.phase = cli.phase;
        print_report(&report);
        return Ok(if report.ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    let ctx = read_context()?;
    let report = generate(&ctx, &cli)?;
    print_report(&report);
    Ok(if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Parses the supported command-line flags.
fn parse_args(args: &[String]) -> Result<Cli, ArtifactError> {
    let mut cli = Cli::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--help" | "-h" => cli.help = true,
            "--sign" => cli.sign = true,
            "--haw-phase" => {
                cli.phase = Some(take_value(args, &mut i, "--haw-phase")?);
            }
            "--out" => {
                cli.out = Some(PathBuf::from(take_value(args, &mut i, "--out")?));
            }
            "--subject" => {
                cli.subjects
                    .push(PathBuf::from(take_value(args, &mut i, "--subject")?));
            }
            "--verify" => {
                cli.verify = Some(PathBuf::from(take_value(args, &mut i, "--verify")?));
            }
            other => {
                return Err(ArtifactError::Usage(format!("unknown argument: {other}")));
            }
        }
        i += 1;
    }
    Ok(cli)
}

/// Consumes the value that follows a flag, advancing the index past it.
fn take_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, ArtifactError> {
    let Some(v) = args.get(*i + 1) else {
        return Err(ArtifactError::Usage(format!("{flag} requires a value")));
    };
    *i += 1;
    Ok(v.clone())
}

/// Reads the context, refusing one whose repos are not all locked: a statement
/// must name exact commits, never a branch.
fn read_context() -> Result<Context, ArtifactError> {
    let ctx = Context::load().map_err(|e| ArtifactError::Parse(e.to_string()))?;
    require_locked(&ctx)?;
    Ok(ctx)
}

/// Fails when a repo has no locked commit.
fn require_locked(ctx: &Context) -> Result<(), ArtifactError> {
    let unlocked = ctx.unlocked();
    if unlocked.is_empty() {
        return Ok(());
    }
    Err(ArtifactError::Unlocked(unlocked.join(", ")))
}

/// Reads the optional `SOURCE_DATE_EPOCH` value, if it parses as an integer.
fn source_date_epoch() -> Option<i64> {
    env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
}

/// Reads the builder identity from `HAW_BUILDER`, defaulting to `haw`.
fn builder_id() -> String {
    match env::var("HAW_BUILDER") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => "haw".to_string(),
    }
}

/// Computes the SHA-256 digest of a file, shelling out to the platform tool.
fn sha256_file(path: &Path) -> Result<String, ArtifactError> {
    let display = path.display().to_string();
    if !path.exists() {
        return Err(ArtifactError::Io(format!("subject not found: {display}")));
    }

    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[("certutil", &["-hashfile"])]
    } else {
        &[("sha256sum", &[]), ("shasum", &["-a", "256"])]
    };

    let mut last_err: Option<String> = None;
    for (tool, pre_args) in candidates {
        if !tool_on_path(tool) {
            continue;
        }
        let mut cmd = Command::new(tool);
        cmd.args(pre_args.iter());
        cmd.arg(path.as_os_str());
        if cfg!(windows) {
            cmd.arg("SHA256");
        }
        match cmd.output() {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(hex) = extract_sha256(&text) {
                    return Ok(hex);
                }
                last_err = Some(format!("could not parse {tool} output"));
            }
            Ok(out) => {
                last_err = Some(format!(
                    "{tool} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Err(e) => {
                last_err = Some(format!("{tool} error: {e}"));
            }
        }
    }

    Err(ArtifactError::Digest(last_err.unwrap_or_else(|| {
        "no sha256 tool available on PATH".to_string()
    })))
}

/// Extracts the first 64-character lowercase hex token from digest tool output.
fn extract_sha256(text: &str) -> Option<String> {
    for token in text.split(|c: char| c.is_whitespace()) {
        let clean = token.trim();
        if clean.len() == 64 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(clean.to_ascii_lowercase());
        }
    }
    None
}

/// Reports whether a tool resolves on the current `PATH`.
fn tool_on_path(tool: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&paths) {
        let candidate = dir.join(tool);
        if candidate.is_file() {
            return true;
        }
        if cfg!(windows) {
            let exe = dir.join(format!("{tool}.exe"));
            if exe.is_file() {
                return true;
            }
        }
    }
    false
}

/// Builds the in-toto Statement value, reading builder and epoch from the environment.
fn build_statement(ctx: &Context, subjects: &[PathBuf]) -> Result<Value, ArtifactError> {
    build_statement_with(ctx, subjects, &builder_id(), source_date_epoch())
}

/// Builds the in-toto Statement value for the given subjects and context.
///
/// `builder` is the recorded builder identity and `epoch` is the optional
/// `SOURCE_DATE_EPOCH`-derived timestamp; both are passed explicitly to keep the
/// statement construction deterministic and free of ambient state.
fn build_statement_with(
    ctx: &Context,
    subjects: &[PathBuf],
    builder: &str,
    epoch: Option<i64>,
) -> Result<Value, ArtifactError> {
    let mut subject_entries = Vec::with_capacity(subjects.len());
    for subj in subjects {
        let digest = sha256_file(subj)?;
        let name = subj
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| subj.display().to_string());
        subject_entries.push(json!({
            "name": name,
            "digest": { "sha256": digest },
        }));
    }

    let mut sorted = ctx.repos.clone();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut materials: Vec<Value> = Vec::with_capacity(sorted.len());
    for repo in &sorted {
        materials.push(json!({
            "uri": format!("git+file://{}", repo.path),
            "name": repo.name,
            "digest": { "sha1": repo.commit },
            "groups": repo.groups,
        }));
    }

    let mut predicate = serde_json::Map::new();
    predicate.insert(
        "buildDefinition".to_string(),
        json!({
            "buildType": "https://haw.dev/provenance/repos/v1",
            "externalParameters": {
                "root": ctx.root,
                "stack": ctx.stack,
            },
            "resolvedDependencies": materials,
        }),
    );

    let mut run_details = serde_json::Map::new();
    run_details.insert("builder".to_string(), json!({ "id": builder }));
    let mut metadata = serde_json::Map::new();
    if let Some(epoch) = epoch {
        metadata.insert("startedOn".to_string(), json!(epoch));
        metadata.insert("finishedOn".to_string(), json!(epoch));
    }
    run_details.insert("metadata".to_string(), Value::Object(metadata));
    predicate.insert("runDetails".to_string(), Value::Object(run_details));

    Ok(json!({
        "_type": STATEMENT_TYPE,
        "subject": subject_entries,
        "predicateType": PREDICATE_TYPE,
        "predicate": Value::Object(predicate),
    }))
}

/// Serializes a JSON value deterministically (sorted keys, trailing newline).
fn to_deterministic_json(value: &Value) -> Result<String, ArtifactError> {
    let normalized = sort_value(value);
    let mut text = serde_json::to_string_pretty(&normalized)
        .map_err(|e| ArtifactError::Parse(format!("serializing statement: {e}")))?;
    text.push('\n');
    Ok(text)
}

/// Recursively rewrites JSON objects into key-sorted maps for stable output.
fn sort_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), sort_value(v)))
                .collect();
            match serde_json::to_value(sorted) {
                Ok(v) => v,
                Err(_) => value.clone(),
            }
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_value).collect()),
        other => other.clone(),
    }
}

/// Generates the provenance statement, writes outputs, and optionally signs.
fn generate(ctx: &Context, cli: &Cli) -> Result<Report, ArtifactError> {
    let mut report = Report::new(PLUGIN_NAME, cli.phase.as_deref());

    let out_dir = cli
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_OUT));

    if cli.subjects.is_empty() {
        report.findings.push(Finding::warn(
            "no --subject given; statement has no subjects",
        ));
    }

    let statement = build_statement(ctx, &cli.subjects)?;
    let statement_text = to_deterministic_json(&statement)?;

    std::fs::create_dir_all(&out_dir)
        .map_err(|e| ArtifactError::Io(format!("creating {}: {e}", out_dir.display())))?;
    let prov_path = out_dir.join("provenance.json");
    std::fs::write(&prov_path, statement_text.as_bytes())
        .map_err(|e| ArtifactError::Io(format!("writing {}: {e}", prov_path.display())))?;
    report.artifacts.push(Artifact {
        path: prov_path.display().to_string(),
        kind: "provenance".to_string(),
    });

    if cli.sign {
        match sign_provenance(&prov_path) {
            Ok(Some(sig_path)) => {
                report.artifacts.push(Artifact {
                    path: sig_path.display().to_string(),
                    kind: "signature".to_string(),
                });
                report
                    .findings
                    .push(Finding::info(format!("signed via {}", sig_path.display())));
            }
            Ok(None) => {
                report
                    .findings
                    .push(Finding::warn("no signer on PATH; provenance unsigned"));
            }
            Err(e) => {
                report.findings.push(Finding::warn(format!(
                    "signing failed; provenance unsigned: {e}"
                )));
            }
        }
    }

    report.summary = format!(
        "provenance for {} subject(s) over {} material(s)",
        cli.subjects.len(),
        ctx.repos.len()
    );
    Ok(report)
}

/// Attempts to sign the provenance file with `cosign` or `minisign`.
///
/// Returns `Ok(Some(path))` with the signature artifact on success, `Ok(None)` when no
/// signer is available on `PATH`, or an error when a signer ran but failed.
fn sign_provenance(prov_path: &Path) -> Result<Option<PathBuf>, ArtifactError> {
    let sig_path = append_ext(prov_path, "sig");

    if tool_on_path("cosign") {
        let out = Command::new("cosign")
            .arg("sign-blob")
            .arg("--yes")
            .arg("--output-signature")
            .arg(sig_path.as_os_str())
            .arg(prov_path.as_os_str())
            .output()
            .map_err(|e| ArtifactError::Io(format!("running cosign: {e}")))?;
        if out.status.success() {
            return Ok(Some(sig_path));
        }
        return Err(ArtifactError::Io(format!(
            "cosign: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }

    if tool_on_path("minisign") {
        let out = Command::new("minisign")
            .arg("-S")
            .arg("-m")
            .arg(prov_path.as_os_str())
            .arg("-x")
            .arg(sig_path.as_os_str())
            .output()
            .map_err(|e| ArtifactError::Io(format!("running minisign: {e}")))?;
        if out.status.success() {
            return Ok(Some(sig_path));
        }
        return Err(ArtifactError::Io(format!(
            "minisign: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }

    Ok(None)
}

/// Appends an extension component to a path (e.g. `x.json` -> `x.json.sig`).
fn append_ext(path: &Path, ext: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    name.push('.');
    name.push_str(ext);
    path.with_file_name(name)
}

/// Verifies an existing provenance statement against the current context and disk.
///
/// This is the fail-closed admission gate: material SHAs must match the pinned context
/// commits and every subject digest must match the file currently on disk.
fn verify(ctx: &Context, prov_path: &Path) -> Result<Report, ArtifactError> {
    let mut report = Report::new(PLUGIN_NAME, None);

    let raw = std::fs::read_to_string(prov_path)
        .map_err(|e| ArtifactError::Io(format!("reading {}: {e}", prov_path.display())))?;
    let statement: Value = serde_json::from_str(&raw)
        .map_err(|e| ArtifactError::Parse(format!("invalid provenance JSON: {e}")))?;

    let expected: BTreeMap<String, String> = ctx
        .repos
        .iter()
        .map(|r| (r.name.clone(), r.commit.clone().unwrap_or_default()))
        .collect();

    let materials = statement
        .pointer("/predicate/buildDefinition/resolvedDependencies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut checked_materials = 0usize;
    for material in &materials {
        let name = material.get("name").and_then(Value::as_str).unwrap_or("");
        let recorded = material
            .pointer("/digest/sha1")
            .and_then(Value::as_str)
            .unwrap_or("");
        match expected.get(name) {
            Some(current) if current == recorded => {
                checked_materials += 1;
            }
            Some(current) => {
                report.ok = false;
                report.findings.push(Finding::error(format!(
                    "material '{name}' revision mismatch: statement {recorded}, context {current}"
                )));
            }
            None => {
                report.ok = false;
                report.findings.push(Finding::error(format!(
                    "material '{name}' not present in current context"
                )));
            }
        }
    }

    for name in expected.keys() {
        if !materials
            .iter()
            .any(|m| m.get("name").and_then(Value::as_str) == Some(name.as_str()))
        {
            report.ok = false;
            report.findings.push(Finding::error(format!(
                "context material '{name}' missing from statement"
            )));
        }
    }

    let subjects = statement
        .get("subject")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let base = prov_path.parent().unwrap_or_else(|| Path::new("."));
    let mut checked_subjects = 0usize;
    for subject in &subjects {
        let name = subject.get("name").and_then(Value::as_str).unwrap_or("");
        let recorded = subject
            .pointer("/digest/sha256")
            .and_then(Value::as_str)
            .unwrap_or("");
        match resolve_subject(base, name) {
            Some(file) => match sha256_file(&file) {
                Ok(actual) if actual == recorded => {
                    checked_subjects += 1;
                }
                Ok(actual) => {
                    report.ok = false;
                    report.findings.push(Finding::error(format!(
                        "subject '{name}' digest mismatch: statement {recorded}, disk {actual}"
                    )));
                }
                Err(e) => {
                    report.ok = false;
                    report
                        .findings
                        .push(Finding::error(format!("subject '{name}': {e}")));
                }
            },
            None => {
                report.ok = false;
                report.findings.push(Finding::error(format!(
                    "subject '{name}' not found on disk for verification"
                )));
            }
        }
    }

    report.summary = if report.ok {
        format!("verified {checked_subjects} subject(s) and {checked_materials} material(s)")
    } else {
        "verification failed".to_string()
    };
    Ok(report)
}

/// Resolves a recorded subject name to a file on disk, relative to the statement dir.
fn resolve_subject(base: &Path, name: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(name);
    if direct.is_file() {
        return Some(direct);
    }
    let rel = base.join(name);
    if rel.is_file() {
        return Some(rel);
    }
    None
}

/// Prints the report as `haw.plugin.report/1` JSON to stdout.
fn print_report(report: &Report) {
    report.emit();
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use haw_plugin::Repo;
    use std::io::Write;
    use tempfile::tempdir;

    fn fake_context() -> Context {
        Context {
            root: Some("/root".to_string()),
            stack: Some("default".to_string()),
            repos: vec![
                Repo {
                    name: "beta".to_string(),
                    path: "/repos/beta".to_string(),
                    rev: "main".to_string(),
                    commit: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
                    groups: vec!["core".to_string()],
                    ..Repo::default()
                },
                Repo {
                    name: "alpha".to_string(),
                    path: "/repos/alpha".to_string(),
                    rev: "main".to_string(),
                    commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
                    groups: vec![],
                    ..Repo::default()
                },
            ],
            ..Context::default()
        }
    }

    fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).expect("create temp file");
        f.write_all(bytes).expect("write temp file");
        path
    }

    #[test]
    fn an_unlocked_repo_is_refused_not_recorded_as_its_branch() {
        let mut ctx = fake_context();
        assert!(require_locked(&ctx).is_ok());
        ctx.repos[0].commit = None;
        let err = require_locked(&ctx).expect_err("must refuse");
        assert!(err.to_string().contains("beta"), "{err}");
    }

    #[test]
    fn statement_binds_subject_and_all_materials() {
        let dir = tempdir().expect("tempdir");
        let subject = write_file(dir.path(), "artifact.bin", b"hello haw");
        let ctx = fake_context();

        let stmt = build_statement(&ctx, std::slice::from_ref(&subject)).expect("statement");

        assert_eq!(stmt["_type"], STATEMENT_TYPE);
        assert_eq!(stmt["predicateType"], PREDICATE_TYPE);

        let subj_digest = stmt["subject"][0]["digest"]["sha256"]
            .as_str()
            .expect("subject digest");
        let expected = sha256_file(&subject).expect("digest");
        assert_eq!(subj_digest, expected);
        assert_eq!(subj_digest.len(), 64);

        let materials = stmt
            .pointer("/predicate/buildDefinition/resolvedDependencies")
            .and_then(Value::as_array)
            .expect("materials");
        assert_eq!(materials.len(), 2);
        for repo in &ctx.repos {
            let found = materials.iter().any(|m| {
                m["name"].as_str() == Some(repo.name.as_str())
                    && m["digest"]["sha1"].as_str() == repo.commit.as_deref()
            });
            assert!(found, "material {} with its commit present", repo.name);
        }
    }

    #[test]
    fn statement_is_valid_json_and_deterministic() {
        let dir = tempdir().expect("tempdir");
        let subject = write_file(dir.path(), "artifact.bin", b"determinism");
        let ctx = fake_context();
        let subjects = std::slice::from_ref(&subject);

        let first = to_deterministic_json(
            &build_statement_with(&ctx, subjects, "haw", Some(1_700_000_000)).expect("s1"),
        )
        .expect("json1");
        let second = to_deterministic_json(
            &build_statement_with(&ctx, subjects, "haw", Some(1_700_000_000)).expect("s2"),
        )
        .expect("json2");

        let parsed: Value = serde_json::from_str(&first).expect("valid json");
        assert_eq!(parsed["_type"], STATEMENT_TYPE);
        assert_eq!(first, second, "output must be byte-identical across runs");
    }

    #[test]
    fn verify_detects_material_mismatch() {
        let dir = tempdir().expect("tempdir");
        let subject = write_file(dir.path(), "artifact.bin", b"content");
        let mut ctx = fake_context();

        let stmt = build_statement(&ctx, &[subject]).expect("statement");
        let text = to_deterministic_json(&stmt).expect("json");
        let prov = dir.path().join("provenance.json");
        std::fs::write(&prov, text).expect("write prov");

        ctx.repos[0].commit = Some("f".repeat(40));

        let report = verify(&ctx, &prov).expect("verify runs");
        assert!(!report.ok, "verify must fail-closed on material mismatch");
        assert!(
            report.findings.iter().any(|f| f.level == "error"),
            "expected an error finding"
        );
    }

    #[test]
    fn verify_detects_subject_digest_mismatch() {
        let dir = tempdir().expect("tempdir");
        let subject = write_file(dir.path(), "artifact.bin", b"original");
        let ctx = fake_context();

        let stmt = build_statement(&ctx, &[subject]).expect("statement");
        let text = to_deterministic_json(&stmt).expect("json");
        let prov = dir.path().join("provenance.json");
        std::fs::write(&prov, text).expect("write prov");

        write_file(dir.path(), "artifact.bin", b"tampered!!");

        let report = verify(&ctx, &prov).expect("verify runs");
        assert!(!report.ok, "verify must fail-closed on subject mismatch");
    }

    #[test]
    fn verify_passes_when_consistent() {
        let dir = tempdir().expect("tempdir");
        let subject = write_file(dir.path(), "artifact.bin", b"stable");
        let ctx = fake_context();

        let stmt = build_statement(&ctx, &[subject]).expect("statement");
        let text = to_deterministic_json(&stmt).expect("json");
        let prov = dir.path().join("provenance.json");
        std::fs::write(&prov, text).expect("write prov");

        let report = verify(&ctx, &prov).expect("verify runs");
        assert!(report.ok, "verify should pass when nothing changed");
    }

    #[test]
    fn extract_sha256_parses_shasum_style() {
        let line = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  file";
        assert_eq!(
            extract_sha256(line).as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }
}
