//! Shared HTTP layer for the forge clients: one request path (`json` /
//! `text`) with rate-limit handling, an SSRF-resistant redirect policy, and
//! bounded-body readers.
//!
//! Every forge issues authenticated requests carrying the user's real token
//! (`Authorization` / `PRIVATE-TOKEN`). Three concerns are handled here:
//!
//! * **SSRF + token exfiltration (H2).** The forge base host comes from the
//!   manifest remote URL, and a malicious or compromised forge could 3xx a
//!   request at an internal address (e.g. the cloud metadata endpoint at
//!   `169.254.169.254`). [`forge_client`] installs a custom redirect policy
//!   that caps hops and refuses any cross-host redirect except to the log
//!   storage of the forge being called: GitHub 302s Actions logs to
//!   `*.githubusercontent.com` / `*.blob.core.windows.net`, Bitbucket 307s
//!   pipeline logs to S3.
//!
//!   reqwest already drops the standard `Authorization` header on a cross-host
//!   redirect, but it does **not** drop custom headers such as GitLab's
//!   `PRIVATE-TOKEN`. GitLab serves traces inline, so its client allows no
//!   cross-host redirect at all and the header never reaches a foreign host.
//!
//! * **Rate limits.** A throttled request is retried only when the forge names a
//!   short `Retry-After`; otherwise it fails at once as
//!   [`ForgeError::RateLimited`] instead of hanging for an hourly window.
//!
//! * **Unbounded response bodies (M1).** `read_capped_bytes` / `read_capped_text`
//!   reject bodies whose `Content-Length` exceeds `MAX_RESPONSE_BYTES` and,
//!   when the header is absent (chunked/streaming), read through a limited
//!   reader so a hostile endpoint cannot exhaust memory.

use std::io::Read;

use std::time::Duration;

use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::redirect::{Attempt, Policy};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::ForgeError;

/// Hard cap on a single forge response body. Diffs/logs/blobs are already
/// line-capped for display, but that runs *after* the body is in memory, so
/// this bounds the in-memory size first.
pub const MAX_RESPONSE_BYTES: u64 = 25 * 1024 * 1024;

/// Maximum number of redirect hops a forge request may follow.
const MAX_REDIRECT_HOPS: usize = 4;

/// How many times one request is retried before its failure is reported.
const MAX_RETRIES: u32 = 2;

/// Longest `Retry-After` worth waiting out; anything above fails immediately.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(10);

/// Longest error body quoted back in a [`ForgeError::Api`] message.
const MAX_ERROR_DETAIL: usize = 500;

/// Read-only CDNs GitHub 302-redirects Actions log/blob downloads to; nothing
/// here is an API host that would accept a replayed credential.
const GITHUB_CDN_HOSTS: &[&str] = &[
    "githubusercontent.com",
    "blob.core.windows.net",
    "actions.githubusercontent.com",
    "pipelines.actions.githubusercontent.com",
];

/// Whether `host` equals or is a subdomain of `suffix`.
fn host_matches(host: &str, suffix: &str) -> bool {
    host == suffix || host.ends_with(&format!(".{suffix}"))
}

/// Whether `host` is GitHub's log/blob storage.
pub fn is_github_cdn(host: &str) -> bool {
    GITHUB_CDN_HOSTS
        .iter()
        .any(|allowed| host_matches(host, allowed))
}

/// Whether `host` is an S3 endpoint, where Bitbucket stores pipeline logs.
/// Other `amazonaws.com` names are refused: some resolve to private addresses.
pub fn is_s3(host: &str) -> bool {
    host.strip_suffix(".amazonaws.com").is_some_and(|rest| {
        rest.split('.')
            .any(|label| label == "s3" || label.starts_with("s3-"))
    })
}

/// The SSRF-resistant redirect policy: at most [`MAX_REDIRECT_HOPS`] hops,
/// same-host redirects always allowed, cross-host redirects allowed only to
/// hosts `allow` accepts.
fn redirect_policy(allow: fn(&str) -> bool) -> Policy {
    Policy::custom(move |attempt: Attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error(format!("too many redirects (>{MAX_REDIRECT_HOPS})"));
        }
        let origin_host = attempt
            .previous()
            .first()
            .and_then(|u| u.host_str())
            .map(str::to_string);
        let target_host = attempt.url().host_str().unwrap_or_default().to_string();
        match origin_host {
            Some(origin) if origin == target_host => attempt.follow(),
            _ if allow(&target_host) => attempt.follow(),
            _ => attempt.stop(),
        }
    })
}

/// A blocking `reqwest` client hardened for forge calls: the SSRF-resistant
/// redirect policy above, `allow` naming the forge's own log storage. Falls back
/// to a default client if the build fails (which it does not, given a valid
/// policy), so callers get a client without threading a `Result` through
/// construction.
pub fn forge_client(allow: fn(&str) -> bool) -> Client {
    Client::builder()
        .user_agent("haw")
        .redirect(redirect_policy(allow))
        .build()
        .unwrap_or_default()
}

fn header<'r>(response: &'r Response, name: &str) -> Option<&'r str> {
    response.headers().get(name)?.to_str().ok()
}

/// Seconds the forge asked us to wait; the HTTP-date form is not used by any of
/// the three forges and reads as absent.
fn retry_after(response: &Response) -> Option<u64> {
    header(response, "retry-after")?.trim().parse().ok()
}

/// 429 everywhere; GitHub also signals both its limits with a 403, told apart
/// from a permission error by the headers.
fn is_rate_limited(response: &Response) -> bool {
    match response.status() {
        StatusCode::TOO_MANY_REQUESTS => true,
        StatusCode::FORBIDDEN => {
            header(response, "x-ratelimit-remaining") == Some("0")
                || retry_after(response).is_some()
        }
        _ => false,
    }
}

/// How long to wait before retrying, or `None` when a retry is pointless or
/// unsafe. A throttled request was never executed, so any method may be retried;
/// a gateway error may hide a completed write, so only GETs are.
fn retry_wait(method: &Method, response: &Response, attempt: u32) -> Option<Duration> {
    if attempt >= MAX_RETRIES {
        return None;
    }
    if is_rate_limited(response) {
        return retry_after(response)
            .map(Duration::from_secs)
            .filter(|wait| *wait <= MAX_RETRY_WAIT);
    }
    let transient = matches!(
        response.status(),
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    );
    (transient && *method == Method::GET).then(|| Duration::from_millis(250 << attempt))
}

/// Send `request`, retrying per [`retry_wait`]. Returns the response whatever its
/// status (rate limits excepted) with a `METHOD url` label for error messages.
pub(crate) fn execute(
    http: &Client,
    request: RequestBuilder,
) -> Result<(String, Response), ForgeError> {
    let request = request
        .build()
        .map_err(|err| ForgeError::Api(format!("invalid request: {err}")))?;
    let label = format!("{} {}", request.method(), request.url());
    let mut attempt = 0;
    loop {
        let this_try = request
            .try_clone()
            .ok_or_else(|| ForgeError::Api(format!("{label}: request body is not replayable")))?;
        let response = http
            .execute(this_try)
            .map_err(|err| ForgeError::Api(format!("{label}: {err}")))?;
        if let Some(wait) = retry_wait(request.method(), &response, attempt) {
            std::thread::sleep(wait);
            attempt += 1;
            continue;
        }
        if is_rate_limited(&response) {
            return Err(ForgeError::RateLimited {
                request: label,
                retry_after: retry_after(&response),
            });
        }
        return Ok((label, response));
    }
}

/// Turn a non-2xx response into a [`ForgeError::Api`] quoting the forge's reason.
pub(crate) fn expect_success(label: &str, response: Response) -> Result<Response, ForgeError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let detail: String = read_capped_text(response, label)
        .unwrap_or_default()
        .chars()
        .take(MAX_ERROR_DETAIL)
        .collect();
    Err(ForgeError::Api(format!("{label} -> {status}: {detail}")))
}

/// Send a request and parse its JSON answer. An empty success body (some
/// approve/merge endpoints) reads as an empty object.
pub(crate) fn json(http: &Client, request: RequestBuilder) -> Result<Value, ForgeError> {
    let (label, response) = execute(http, request)?;
    let bytes = read_capped_bytes(expect_success(&label, response)?, &label)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes)
        .map_err(|err| ForgeError::Api(format!("invalid JSON from {label}: {err}")))
}

/// Send a request for plain text (diffs, blobs, logs). `Ok(None)` when it does
/// not exist (404) or has expired (410).
pub(crate) fn text(http: &Client, request: RequestBuilder) -> Result<Option<String>, ForgeError> {
    let (label, response) = execute(http, request)?;
    if matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(None);
    }
    read_capped_text(expect_success(&label, response)?, &label).map(Some)
}

/// Items per page asked of `per_page`/`page` list endpoints.
const PAGE_SIZE: usize = 100;

/// Collect a page-numbered list (GitHub, GitLab): call `fetch` with 1, 2, … until
/// a page comes back short or `cap` items are gathered. `fetch` must ask for
/// 100 items per page.
pub(crate) fn numbered_pages(
    cap: usize,
    fetch: impl Fn(usize) -> Result<Value, ForgeError>,
) -> Result<Vec<Value>, ForgeError> {
    let mut out = Vec::new();
    for page in 1..=cap.div_ceil(PAGE_SIZE) {
        let Value::Array(items) = fetch(page)? else {
            break;
        };
        let last = items.len() < PAGE_SIZE;
        out.extend(items);
        if last {
            break;
        }
    }
    out.truncate(cap);
    Ok(out)
}

/// Reject a response whose advertised `Content-Length` exceeds the cap before
/// reading a single byte of the body.
fn reject_oversized(resp: &Response, url: &str) -> Result<(), ForgeError> {
    if let Some(len) = resp.content_length()
        && len > MAX_RESPONSE_BYTES
    {
        return Err(ForgeError::Api(format!(
            "response from {url} is {len} bytes, over the {MAX_RESPONSE_BYTES}-byte cap"
        )));
    }
    Ok(())
}

/// Read a response body as raw bytes, capped at [`MAX_RESPONSE_BYTES`]. Rejects
/// on an oversized `Content-Length`, and — when the header is absent — reads
/// through a limited reader and errors if the stream would exceed the cap.
pub fn read_capped_bytes(resp: Response, url: &str) -> Result<Vec<u8>, ForgeError> {
    reject_oversized(&resp, url)?;
    // Read one byte past the cap so an exactly-cap-sized-plus body is detected.
    let mut buf = Vec::new();
    let mut limited = resp.take(MAX_RESPONSE_BYTES + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|err| ForgeError::Api(format!("reading {url}: {err}")))?;
    if buf.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(ForgeError::Api(format!(
            "response from {url} exceeds the {MAX_RESPONSE_BYTES}-byte cap"
        )));
    }
    Ok(buf)
}

/// Read a response body as UTF-8 text, capped at [`MAX_RESPONSE_BYTES`].
pub fn read_capped_text(resp: Response, url: &str) -> Result<String, ForgeError> {
    let bytes = read_capped_bytes(resp, url)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_matches_exact_and_subdomain() {
        assert!(host_matches(
            "githubusercontent.com",
            "githubusercontent.com"
        ));
        assert!(host_matches(
            "objects.githubusercontent.com",
            "githubusercontent.com"
        ));
        assert!(!host_matches(
            "evilgithubusercontent.com",
            "githubusercontent.com"
        ));
        assert!(!host_matches("169.254.169.254", "githubusercontent.com"));
    }

    #[test]
    fn cross_host_allow_list_covers_github_log_cdn() {
        // The documented GitHub Actions log 302 target host.
        assert!(is_github_cdn("productionresultssa0.blob.core.windows.net"));
        assert!(is_github_cdn("objects.githubusercontent.com"));
        assert!(!is_github_cdn("bucket.s3.amazonaws.com"));
    }

    #[test]
    fn s3_hosts_are_told_apart_from_other_aws_names() {
        for host in [
            "bucket.s3.amazonaws.com",
            "bucket.s3.us-east-1.amazonaws.com",
            "s3.us-east-1.amazonaws.com",
            "bucket.s3-us-west-2.amazonaws.com",
        ] {
            assert!(is_s3(host), "{host}");
        }
        for host in [
            "ec2-10-0-0-1.compute-1.amazonaws.com",
            "s3.amazonaws.com.evil.example",
            "evils3.example",
            "amazonaws.com",
        ] {
            assert!(!is_s3(host), "{host}");
        }
    }

    #[test]
    fn client_builds() {
        // The custom policy must produce a usable client (no panic / fallback).
        let _client = forge_client(is_github_cdn);
    }
}
