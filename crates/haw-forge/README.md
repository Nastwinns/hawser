# haw-forge

Pull/merge-request orchestration behind one `Forge` trait: GitHub, GitLab and
Bitbucket Cloud.

## Credentials

| Forge | Variables, first match wins |
|-------|-----------------------------|
| GitHub | `HAW_GITHUB_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`, `HAW_FORGE_TOKEN`, then the `gh` CLI |
| GitLab | `HAW_GITLAB_TOKEN`, `GITLAB_TOKEN`, `HAW_FORGE_TOKEN` |
| Bitbucket | `HAW_BITBUCKET_TOKEN`, `BITBUCKET_TOKEN`, `HAW_FORGE_TOKEN` |

For a Bitbucket **API token**, also set `BITBUCKET_USER` to the Atlassian account
email (Basic auth). Repository, project and workspace **access tokens** are sent
as Bearer tokens: leave `BITBUCKET_USER` unset.

## Behaviour shared by the three forges

- **Rate limits.** A `Retry-After` of 10 seconds or less is waited out, at most
  twice. Anything longer, or no `Retry-After`, fails with
  `ForgeError::RateLimited`.
- **Gateway errors** (502, 503, 504) are retried on reads only. A write is never
  repeated, because it may already have gone through.
- **Redirects** to a host outside the forge's allow-list are refused.
- **`land`** merges in dependency order and stops at the first failure.
  Running it again skips what is already merged.

## Bitbucket limits

- **Bitbucket Data Center / Server is not supported.** It has a different API;
  its hosts are refused with `NotImplemented` before any request is sent.
- Bitbucket pull requests have no labels.
- A pull request opened from a fork cannot be checked out.
- A merge that Bitbucket only queues is polled for a while, then reported as
  `ForgeError::MergePending`, which stops `land` before the dependent repos.

## Tests

`tests/http.rs` drives the real clients against a loopback server, offline.
`tests/fixtures/README.md` says which answers were recorded and which are written
by hand from the vendors' documentation.
