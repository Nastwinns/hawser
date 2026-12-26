//! Every first-party plugin, run by the real `haw` binary.
//!
//! The unit tests of a plugin cannot see that haw rejects its report or sends
//! it something else than it expects. Only this test crosses that boundary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use serde_json::Value;

/// Subcommand name and the name each plugin reports under.
const PLUGINS: [(&str, &str); 6] = [
    ("artifact", "haw-artifact"),
    ("aspice", "aspice"),
    ("compliance", "haw-compliance"),
    ("git-gate", "haw-git-gate"),
    ("jira", "jira"),
    ("misra", "misra"),
];

/// `PATH` with `haw` and the plugins first. Cargo builds the binaries of
/// another package only when asked to, so build them once here.
fn path() -> &'static OsString {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let haw_dir = Path::new(env!("CARGO_BIN_EXE_haw")).parent().unwrap();
        let target = haw_dir.parent().unwrap();
        let mut build = Command::new(env!("CARGO"));
        build
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["build", "--quiet", "--target-dir"])
            .arg(target);
        for (name, _) in PLUGINS {
            build.args(["-p", &format!("haw-{name}")]);
        }
        assert!(build.status().unwrap().success(), "plugins build");
        let dirs = [haw_dir.to_path_buf(), target.join("debug")];
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        std::env::join_paths(dirs.into_iter().chain(std::env::split_paths(&inherited))).unwrap()
    })
}

fn haw(ws: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_haw"));
    command
        .args(args)
        .current_dir(ws)
        .env("PATH", path())
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("SOURCE_DATE_EPOCH", "1700000000");
    for var in ["CLICOLOR_FORCE", "JIRA_URL", "JIRA_USER", "JIRA_TOKEN"] {
        command.env_remove(var);
    }
    command.output().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Two repos on branches, `app` depending on `hal`, every plugin subscribed to
/// `post-build`. Returns the workspace and the commits of `app` and `hal`.
fn workspace(root: &Path) -> (PathBuf, [String; 2]) {
    let commits = [("app", "change/PROJ-1"), ("hal", "main")].map(|(name, branch)| {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", branch]);
        std::fs::write(repo.join("README.md"), format!("{name}\n")).unwrap();
        git(&repo, &["add", "."]);
        git(
            &repo,
            &[
                "-c",
                "user.email=test@hawser.dev",
                "-c",
                "user.name=hawser Test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "init",
            ],
        );
        git(&repo, &["rev-parse", "HEAD"])
    });
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let plugins: String = PLUGINS
        .iter()
        .map(|(name, _)| format!("{name} = [\"post-build\"]\n"))
        .collect();
    std::fs::write(
        ws.join("haw.toml"),
        format!(
            "[repo.app]\nurl = \"{lab}/app\"\nrev = \"change/PROJ-1\"\ndeps = [\"hal\"]\n\
             build = \"exit 0\"\n\n[repo.hal]\nurl = \"{lab}/hal\"\nrev = \"main\"\n\n\
             [stack.s]\nrepos = [\"app\", \"hal\"]\n\n[plugins]\n{plugins}",
            lab = root.display().to_string().replace('\\', "/"),
        ),
    )
    .unwrap();
    (ws, commits)
}

fn read(path: PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn haw_reads_every_plugin_report_and_they_record_locked_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, commits) = workspace(tmp.path());
    let sync = haw(&ws, &["sync"]);
    assert!(sync.status.success(), "{sync:?}");

    let build = haw(&ws, &["build"]);
    let stdout = String::from_utf8_lossy(&build.stdout);
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(build.status.success(), "{stdout}{stderr}");
    for (_, reported) in PLUGINS {
        assert!(
            stdout.contains(&format!("✓ {reported} ")),
            "haw did not accept the report of {reported}:\n{stdout}{stderr}"
        );
    }
    assert!(stdout.contains("PROJ-1"), "jira reads `rev`:\n{stdout}");

    let provenance = read(ws.join(".haw/provenance/provenance.json"));
    let materials = provenance
        .pointer("/predicate/buildDefinition/resolvedDependencies")
        .unwrap();
    for (index, commit) in commits.iter().enumerate() {
        assert_eq!(materials[index]["digest"]["sha1"], commit.as_str());
    }
    let verify = haw(
        &ws,
        &["artifact", "--verify", ".haw/provenance/provenance.json"],
    );
    assert!(verify.status.success(), "{verify:?}");

    let aspice = haw(&ws, &["aspice", "--format", "json"]);
    let aspice: Value = serde_json::from_slice(&aspice.stdout).unwrap();
    assert_eq!(aspice["repos"][0]["pinned_sha"], commits[0].as_str());

    let sbom = read(ws.join(".haw/sbom/sbom.cdx.json"));
    assert_eq!(sbom["components"][0]["version"], commits[0].as_str());
    assert_eq!(
        sbom["dependencies"][1]["dependsOn"],
        serde_json::json!(["repo:hal"])
    );
    assert!(haw(&ws, &["evidence"]).status.success());
    let bundle = tmp.path().join("bundle");
    std::fs::create_dir(&bundle).unwrap();
    let untar = Command::new("tar")
        .args(["-xzf", "../ws/haw-evidence.tar.gz"])
        .current_dir(&bundle)
        .status()
        .unwrap();
    assert!(untar.success());
    for name in ["sbom.cdx.json", "sbom.spdx.json"] {
        assert_eq!(
            read(ws.join(".haw/sbom").join(name)),
            read(bundle.join(name)),
            "the plugin and `haw evidence` describe the same baseline"
        );
    }
}

#[test]
fn without_a_lock_no_plugin_records_a_branch_as_a_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, _) = workspace(tmp.path());
    for name in ["artifact", "compliance"] {
        let out = haw(&ws, &[name]);
        assert!(!out.status.success(), "{name} must refuse");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["ok"], false);
        assert!(report["summary"].as_str().unwrap().contains("haw lock"));
    }
    assert!(!ws.join(".haw/provenance/provenance.json").exists());
    assert!(!ws.join(".haw/sbom").exists());

    let aspice = haw(&ws, &["aspice", "--format", "json"]);
    let aspice: Value = serde_json::from_slice(&aspice.stdout).unwrap();
    assert_eq!(aspice["repos"][1]["rev"], "main");
    assert_eq!(aspice["repos"][1]["pinned_sha"], "");
}
