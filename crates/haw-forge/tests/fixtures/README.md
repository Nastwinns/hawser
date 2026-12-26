# Forge API fixtures

Every file here was **recorded** on 2026-12-26 by an anonymous GET on a public
repository, then trimmed to the fields `haw-forge` reads. Values were not edited.
No token was sent, and author, reviewer and commit-message fields were dropped.

| File | Request |
|------|---------|
| `github/pull.json` | `GET api.github.com/repos/octocat/Hello-World/pulls/1` |
| `github/branches.json` | `GET …/repos/octocat/Hello-World/branches?per_page=100&page=1` |
| `github/commit_status.json` | `GET …/repos/octocat/Hello-World/commits/7fd1a60b…/status` |
| `github/not_found.json` | `GET …/repos/octocat/Hello-World/pulls/999999999` (404) |
| `gitlab/merge_request.json` | `GET gitlab.com/api/v4/projects/gitlab-org%2Fgitlab-runner/merge_requests/1` |
| `gitlab/tags.json` | `GET …/repository/tags?per_page=2&page=1` |
| `gitlab/not_found.json` | `GET …/merge_requests/999999999` (404) |
| `bitbucket/tags_page1.json`, `tags_page2.json` | `GET api.bitbucket.org/2.0/repositories/atlassian/aws-s3-deploy/refs/tags?pagelen=2` and its `next` link |
| `bitbucket/rate_limited.txt` | body of a real 429 from `api.bitbucket.org` (its headers were not kept) |

Everything else the tests serve is **written by hand** inside `tests/http.rs`:
write endpoints (create, update, merge), Bitbucket's 202 merge task, full
100-item pages, and the rate-limit headers. Those follow the vendors' public API
documentation and have not been checked against a live server.
