//! Finds the changeset id in the `haw.plugin/1` context.

use haw_plugin::Context;

/// Best-effort changeset id from a `change/<ID>` branch in any repo `rev`.
pub fn changeset_from_revs(ctx: &Context) -> Option<String> {
    ctx.repos.iter().find_map(|r| changeset_from_branch(&r.rev))
}

/// Extract `<ID>` from a `change/<ID>` branch name.
pub fn changeset_from_branch(branch: &str) -> Option<String> {
    branch
        .strip_prefix("change/")
        .filter(|rest| !rest.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_parsing() {
        assert_eq!(
            changeset_from_branch("change/PROJ-1").as_deref(),
            Some("PROJ-1")
        );
        assert_eq!(changeset_from_branch("main"), None);
        assert_eq!(changeset_from_branch("change/"), None);
        assert_eq!(changeset_from_revs(&Context::default()), None);
    }
}
