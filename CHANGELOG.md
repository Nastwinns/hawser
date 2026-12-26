# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0](https://github.com/Nastwinns/hawser/compare/v0.1.2...v0.2.0) - 2026-12-26

### Added

- *(evidence)* bundle an SBOM and provenance of the locked repos ([#60](https://github.com/Nastwinns/hawser/pull/60))
- audit quick-wins + course restructure — --json on run/build/test/change start|request|land; TUI :build/:test/:verify + 'w' watch mode + haw open CLI; hide legacy aliases from help. docs: restructure the Learn course into the landing's 8 chapters (install-and-first-run, the-manifest, sync-and-the-lockfile, tui-cockpit, changesets, build-test-verify). bump 0.1.8

### Fixed

- *(plugins)* send locked commits and share one contract definition ([#63](https://github.com/Nastwinns/hawser/pull/63))
- *(audit)* drop vulnerable dependencies, close Bitbucket gaps, test the forges offline ([#56](https://github.com/Nastwinns/hawser/pull/56))
- *(clippy)* allow too_many_arguments on publish_cmd (CLI dispatch fn, +insecure)
- *(git)* --recurse-submodules skips broken submodules instead of aborting — per-submodule init (drop all-or-nothing clone recursion + recursive update), warn+continue on failure; submodule fetches keep ext/fd/file transports disabled (RCE guard). Fixes the FreeRTOS submodule-forest abort
- *(land)* keep the order through repos outside the changeset ([#61](https://github.com/Nastwinns/hawser/pull/61))
- *(forge)* GitHub Actions job logs 415 — use application/vnd.github+json Accept (endpoint 302-redirects to the log blob)
- *(haw-tui)* silence Windows-only unused-var clippy in pick_editor test

### Other

- TUI customization + starter plugins + Neovim integration
- navigable file tree + git-ref picker (branches/tags/SHA), local + 3 forges
- split main.rs god-module into controller/commands/ui modules; add TUI render + live-forge smoke tests
- finish the audit polish — not-installed catalog plugin shows an install hint (not an error/log-noise), stable per-drill-in breadcrumb labels (no dup, repo/#N preserved), collapsible header + always-visible ? pointer on short/narrow terminals, help-text spacing, governance 'o' missing-artifact check; +8 tests. bump 0.1.7
- read a PR's changed files, not just the diff — 'f' on a PR/PrDetail lists changed files (A/M/D/R) and Enter reads each file's full content AT the PR's ref (ls→nano style); Forge pr_files + pr_file_content for GitHub/GitLab/Bitbucket (curl-validated); +4 tests. bump 0.1.6
- fix two incoherences surfaced live — (1) Plugins view (P) now lists the official first-party catalog (mirrors 'haw plugins list'), no longer empty when nothing installed; (2) 's' sync works without a pre-selected stack (sync_repo/sync_repos plan across all stacks when none is current, was 'no stack selected')
- drastic coherence pass (audit fixes) — fix file-viewer→back state loss, grep jump-to-line, unbounded back-stack + crumb/version collision, mismapped sort caret, repo actions from PR/CI/grep rows, PR-state write gates, scrollable ? help + honest hints, inapplicable-key feedback, real version footer; +20 tests. cli: live-streamed build/test with per-repo colors. bump 0.1.5
- *(build/test)* distinct stable color per repo in the streamed prefix (docker-compose style) — deterministic from the name, plain under NO_COLOR
- *(build/test)* stream output LIVE with per-repo '<name> │' prefix (docker-compose/k9s style) instead of buffering — real-time progress + attribution across parallel repos, atomic lines, exit codes preserved
- Security hardening: RCE, path-traversal, SSRF, supply-chain (audit remediation) ([#16](https://github.com/Nastwinns/hawser/pull/16))
- Plugin ecosystem: scaffolder, community index, JSON schemas, Python/Go bindings ([#15](https://github.com/Nastwinns/hawser/pull/15))
- haw plugins list/install/path — discover (PATH + manifest [plugins]) + official catalog (6 first-party) + cargo install resolution + haw.plugins/1 json; bump 0.1.3-beta.6
- plugin panels (View::Plugins, P/:plugins — HAW_RENDER=1 + haw.plugin.view/1 contract) + persistent error log (View::Errors, E/:errors, ⚠N header); forge: lock Bitbucket API shapes with doc-verified parse tests; fix(aspice): pinned SHA uses resolved head, not branch
- skip-unchanged snapshot cache + bounded fan-out re-stat; bounded+TTL-cached fleet PR/CI forge calls (force-refresh on refetch); plugin: haw-misra (cppcheck MISRA gate, fail-open); docs: multi-domain positioning (README Who-it's-for + docs/DOMAINS.md) + examples microservices/ml-platform/automotive
- haw completions (bash/zsh/fish/pwsh/elvish) + sync --recurse-submodules + [defaults].submodules + --json for lock/change-status; fix: reset SIGPIPE so piping to head never panics
- full Bitbucket Cloud impl (PR/CI/merge/approve/diff/logs/tree at GitLab parity) + ForgeKind::Bitbucket/detect/factory; cli: haw publish (Nexus/Artifactory/GitLab/Bitbucket, dry-run, --json); ci: distribute job to 4 registries + docs/DISTRIBUTION.md
- shallow (--depth) + partial (--filter) clone on sync/switch, with reproducibility-safe SHA deepen/unshallow recovery + manifest [defaults]; scales to large fleets
- cross-repo grep (haw grep + :grep), problems-only filter (p), loud drift ⚠ highlight, single-repo exec (!)/fetch (F), : command palette; add docs/ARCHITECTURE.md
- CI/CD progress bar + per-job runner in the run detail; status/state emojis (CI ✅🔄❌⏳ · PR 🟢🟣📝🔴) + section-header icons
- shell-in-repo (x) + file browser (f, local + remote forge) with file view; version -> 0.1.3-beta.1 (pre-release; stable stays 0.1.2)
- render expired CI logs (410 Gone) cleanly instead of dumping raw API error body
- show @<ref> in the flat file-list panel title (match the tree view)
- edit files in $EDITOR from the file browser (e key)
- remap keybindings to k9s/lazygit conventions

### Security

- *(publish)* reject http:// registry (cleartext credential leak) unless --insecure — closes the one High from the product audit; internal https registries unaffected
