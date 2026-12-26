#![allow(clippy::unwrap_used)]

use haw_core::manifest::import::{DEFAULT_STACK, from_repo_xml_str, from_west_str};

const WEST: &str = r#"
manifest:
  defaults:
    remote: upstream
    revision: main
  remotes:
    - name: upstream
      url-base: https://github.com/zephyrproject-rtos
  projects:
    - name: zephyr
      revision: v3.6.0
      path: zephyr
    - name: hal_stm32
      path: modules/hal/stm32
      groups: [hal]
    - name: extern
      url: https://example.com/extern.git
"#;

const REPO_XML: &str = r#"
<manifest>
  <remote name="aosp" fetch="https://android.googlesource.com/" />
  <default revision="main" remote="aosp" />
  <project name="platform/build" path="build" groups="pdk,tools" />
  <project name="kernel/common" revision="android-mainline" />
</manifest>
"#;

#[test]
fn west_projects_become_repos_with_defaults_applied() {
    let manifest = from_west_str(WEST).unwrap();
    assert_eq!(
        manifest.remotes["upstream"].url.as_str(),
        "https://github.com/zephyrproject-rtos"
    );

    let zephyr = &manifest.repos["zephyr"];
    assert_eq!(zephyr.rev, "v3.6.0");
    assert_eq!(zephyr.remote.as_deref(), Some("upstream"));

    let hal = &manifest.repos["hal_stm32"];
    assert_eq!(hal.rev, "main", "defaults.revision applies");
    assert_eq!(hal.groups, vec!["hal"]);

    let ext = &manifest.repos["extern"];
    assert_eq!(ext.url.as_deref(), Some("https://example.com/extern.git"));

    assert_eq!(manifest.stacks[DEFAULT_STACK].repos.len(), 3);
}

#[test]
fn repo_xml_projects_become_repos() {
    let manifest = from_repo_xml_str(REPO_XML).unwrap();
    assert_eq!(
        manifest.remotes["aosp"].url.as_str(),
        "https://android.googlesource.com",
        "trailing slash trimmed"
    );

    let build = &manifest.repos["build"];
    assert_eq!(build.repo.as_deref(), Some("platform/build"));
    assert_eq!(build.rev, "main");
    assert_eq!(build.groups, vec!["pdk", "tools"]);

    let kernel = &manifest.repos["common"];
    assert_eq!(kernel.rev, "android-mainline");
    assert_eq!(
        kernel
            .path
            .as_deref()
            .map(|p| p.to_string_lossy().into_owned()),
        Some("kernel/common".to_string()),
        "path defaults to the full project name"
    );
}

#[test]
fn imported_manifest_serializes_deterministically() {
    let a = toml::to_string_pretty(&from_west_str(WEST).unwrap()).unwrap();
    let b = toml::to_string_pretty(&from_west_str(WEST).unwrap()).unwrap();
    assert_eq!(a, b, "same input -> byte-identical manifest");
    assert!(a.parse::<haw_core::manifest::Manifest>().is_ok());
}

/// Scalar and structure shapes real `west.yml` files use. Written against
/// `serde_yaml` before the parser was replaced, so it pins the old behaviour.
#[test]
fn west_yaml_edge_shapes_are_stable() {
    let manifest = from_west_str(
        "# comment\n\
         manifest:\n\
        \x20 defaults: { remote: up, revision: 1.10 }\n\
        \x20 remotes:\n\
        \x20   - { name: up, url-base: \"https://example.com/up\" }\n\
        \x20 projects:\n\
        \x20   - name: float\n\
        \x20   - name: sha\n\
        \x20     revision: 0123456\n\
        \x20   - name: exp\n\
        \x20     revision: 12e4567\n\
        \x20   - name: word\n\
        \x20     revision: no\n\
        \x20     path: ~\n\
        \x20   - &base\n\
        \x20     name: anchored\n\
        \x20     groups: &g [hal, optional]\n\
        \x20   - name: aliased\n\
        \x20     groups: *g\n\
        \x20 group-filter: [-optional]\n\
        \x20 self:\n\
        \x20   path: app\n",
    )
    .unwrap();
    let rev = |name: &str| manifest.repos[name].rev.as_str();
    assert_eq!(rev("float"), "1.10");
    assert_eq!(rev("sha"), "0123456");
    assert_eq!(rev("exp"), "12e4567");
    assert_eq!(rev("word"), "no");
    assert_eq!(manifest.repos["word"].path, None);
    assert_eq!(manifest.repos["aliased"].groups, ["hal", "optional"]);
    assert!(from_west_str("manifest: [").is_err());
    assert!(from_west_str("other: 1").is_err());
}
