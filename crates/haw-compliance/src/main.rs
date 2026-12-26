//! `haw-compliance` — a haw plugin binary that generates a composition-level SBOM.
//!
//! Reads a `haw.plugin/1` context (from the `HAW_JSON` env var, falling back to
//! stdin) and writes `sbom.cdx.json` (CycloneDX 1.5) and `sbom.spdx.json`
//! (SPDX 2.3) to the out dir: the documents `haw evidence` bundles, one
//! component per repo at the commit `haw.lock` pins. It prints a
//! `haw.plugin.report/1` report to stdout, and fails without writing anything
//! when a repo is not locked.

// Test code is permitted to use `unwrap`/`expect`/`panic` per project rules.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod cli;

use std::path::Path;
use std::process::ExitCode;

use haw_core::evidence::{Baseline, timestamp};
use haw_core::lock::Lockfile;
use haw_core::workspace::LOCK_FILE;
use haw_plugin::{Context, Report};

const PLUGIN: &str = "haw-compliance";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match cli::parse(&args) {
        Ok(cli::ParseOutcome::Help(text)) => {
            print!("{text}");
            return ExitCode::SUCCESS;
        }
        Ok(cli::ParseOutcome::Run(opts)) => opts,
        Err(err) => {
            eprintln!("{PLUGIN}: {err}");
            return ExitCode::FAILURE;
        }
    };

    let report = run(&opts).unwrap_or_else(|err| {
        Report::new(PLUGIN, opts.phase.as_deref())
            .ok(false)
            .summary(err.clone())
            .finding("error", err)
    });
    report.emit();
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Run the plugin end to end, returning the report to be printed to stdout.
fn run(opts: &cli::Options) -> Result<Report, String> {
    let ctx = Context::load().map_err(|err| err.to_string())?;
    let root = ctx.root.as_deref().ok_or("not inside a haw workspace")?;
    let unlocked = ctx.unlocked();
    if !unlocked.is_empty() {
        return Err(format!(
            "no locked commit for {}; run `haw lock` first",
            unlocked.join(", ")
        ));
    }

    let lock_path = Path::new(root).join(LOCK_FILE);
    let lock_bytes = std::fs::read(&lock_path)
        .map_err(|err| format!("failed to read {}: {err}", lock_path.display()))?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &lock_bytes);
    let lock_sha256: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let lock = Lockfile::load(&lock_path).map_err(|err| err.to_string())?;
    let baseline = Baseline {
        context: &ctx,
        lock: &lock,
        lock_sha256: &lock_sha256,
        tool_version: env!("CARGO_PKG_VERSION"),
        created: &timestamp().ok_or("SOURCE_DATE_EPOCH is not a number of seconds")?,
    };

    let out_dir = opts.resolve_out_dir(Some(root));
    std::fs::create_dir_all(&out_dir)
        .map_err(|err| format!("failed to create {}: {err}", out_dir.display()))?;
    let mut report = Report::new(PLUGIN, opts.phase.as_deref())
        .summary(format!(
            "composition-level SBOM generated for {} component(s)",
            lock.repos.len()
        ))
        .finding(
            "info",
            "the SBOM lists the locked repos, not the packages inside them",
        );
    for (name, doc) in [
        ("sbom.cdx.json", baseline.cyclonedx()),
        ("sbom.spdx.json", baseline.spdx()),
    ] {
        let path = out_dir.join(name);
        serde_json::to_string_pretty(&doc)
            .map_err(std::io::Error::other)
            .and_then(|text| std::fs::write(&path, text))
            .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
        report = report.artifact(path.to_string_lossy(), "sbom");
    }
    Ok(report)
}
