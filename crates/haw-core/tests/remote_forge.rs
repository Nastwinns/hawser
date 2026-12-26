#![allow(clippy::unwrap_used)]

use haw_core::manifest::{Manifest, ManifestError};

fn parse(forge: &str) -> Result<Manifest, ManifestError> {
    format!("[remote.corp]\nurl = \"https://git.example.com/acme\"\nforge = \"{forge}\"\n").parse()
}

#[test]
fn a_remote_may_name_any_supported_forge() {
    for forge in ["github", "gitlab", "bitbucket"] {
        parse(forge).unwrap();
    }
    assert!(matches!(
        parse("gitea"),
        Err(ManifestError::UnknownForge { .. })
    ));
}
