//! Manual, metadata-only stable-release checks against the build's official repository.
//!
//! No configuration, downloads, process execution, browser opening, timers or
//! startup hooks belong here. The settings UI is the only production caller.

use std::fmt;
use std::time::Duration;

use semver::Version;
use serde::Deserialize;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPOSITORY: &str = match option_env!("WINMOOS_GITHUB_REPOSITORY") {
    Some(repository) => repository,
    None => "",
};
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Constructed locally; an API response cannot redirect the user elsewhere.
    pub page_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    NotConfigured,
    NoStableRelease,
    UpToDate { latest: Version },
    Available(Release),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    InvalidRepository,
    InvalidVersion,
    InvalidJson,
    Timeout,
    Network,
    BodyTooLarge,
    RateLimited { retry_after_seconds: Option<u64> },
    Http(u16),
    WorkerUnavailable,
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRepository => f.write_str("此构建的官方更新仓库无效"),
            Self::InvalidVersion => f.write_str("版本号不是有效的语义化版本，无法比较"),
            Self::InvalidJson => f.write_str("GitHub 返回的发布信息格式无效"),
            Self::Timeout => f.write_str("检查更新超时，请稍后手动重试"),
            Self::Network => f.write_str("无法连接 GitHub，请检查网络后手动重试"),
            Self::BodyTooLarge => f.write_str("GitHub 返回的发布信息超过 256 KiB 安全上限"),
            Self::RateLimited {
                retry_after_seconds: Some(seconds),
            } => {
                write!(f, "GitHub 请求受限，请至少等待 {seconds} 秒后手动重试")
            }
            Self::RateLimited {
                retry_after_seconds: None,
            } => f.write_str("GitHub 请求受限，请稍后手动重试"),
            Self::Http(status) => write!(f, "GitHub 返回 HTTP {status}，未能完成检查"),
            Self::WorkerUnavailable => f.write_str("更新检查线程不可用，请稍后手动重试"),
        }
    }
}

pub fn is_configured() -> bool {
    valid_repository(GITHUB_REPOSITORY)
}

/// Only call in response to an explicit user action, and off the UI thread.
pub fn check() -> Result<CheckOutcome, UpdateError> {
    // Keep the fallback at the point of use as well as in the public constant.
    let repository = option_env!("WINMOOS_GITHUB_REPOSITORY").unwrap_or("");
    check_with(repository, CURRENT_VERSION, fetch)
}

/// An owner/repository identifier, never a URL or a user-configurable endpoint.
fn valid_repository(repository: &str) -> bool {
    let Some((owner, name)) = repository.split_once('/') else {
        return false;
    };
    !owner.is_empty()
        && owner.len() <= 39
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

struct HttpResponse {
    status: u16,
    rate_remaining: Option<u64>,
    retry_after_seconds: Option<u64>,
    body: Vec<u8>,
}

/// Injectable transport keeps all decision/validation tests completely offline.
fn check_with(
    repository: &str,
    current: &str,
    transport: impl FnOnce(&str) -> Result<HttpResponse, UpdateError>,
) -> Result<CheckOutcome, UpdateError> {
    if repository.is_empty() {
        return Ok(CheckOutcome::NotConfigured);
    }
    if !valid_repository(repository) {
        return Err(UpdateError::InvalidRepository);
    }
    let current = Version::parse(current).map_err(|_| UpdateError::InvalidVersion)?;
    // /latest is GitHub's latest non-draft, non-prerelease endpoint. Do not
    // enumerate assets, follow pagination or fall back to tags/prereleases.
    let url = format!("https://api.github.com/repos/{repository}/releases/latest");
    let response = transport(&url)?;
    match response.status {
        429 => Err(UpdateError::RateLimited {
            retry_after_seconds: response.retry_after_seconds,
        }),
        403 if response.rate_remaining == Some(0) || response.retry_after_seconds.is_some() => {
            Err(UpdateError::RateLimited {
                retry_after_seconds: response.retry_after_seconds,
            })
        }
        404 => Ok(CheckOutcome::NoStableRelease),
        200 => parse_release(repository, &current, &response.body),
        status => Err(UpdateError::Http(status)),
    }
}

fn agent_config() -> ureq::config::Config {
    // ring keeps the Windows build on the existing MSVC/SDK prerequisites
    // without aws-lc's CMake dependency. It lacks post-quantum algorithms;
    // standard TLS and certificate/hostname verification remain enabled.
    #[expect(
        deprecated,
        reason = "ring avoids a new CMake prerequisite; standard verified TLS is retained without post-quantum algorithms"
    )]
    let crypto_provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .root_certs(ureq::tls::RootCerts::WebPki)
                .unversioned_rustls_crypto_provider(crypto_provider)
                .build(),
        )
        .https_only(true)
        // Even an official repository move must not silently change the
        // endpoint trusted by this build. 3xx responses are reported as errors.
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(REQUEST_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_body(Some(REQUEST_TIMEOUT))
        .user_agent(concat!("winMoos/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn fetch(url: &str) -> Result<HttpResponse, UpdateError> {
    let agent = ureq::Agent::new_with_config(agent_config());
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(network_error)?;
    let status = response.status().as_u16();
    let header_number = |name: &str| {
        response
            .headers()
            .get(name)?
            .to_str()
            .ok()?
            .parse::<u64>()
            .ok()
    };
    let rate_remaining = header_number("x-ratelimit-remaining");
    let retry_after_seconds = header_number("retry-after");
    // Error bodies are not needed, not displayed, and not consumed. A 200
    // response has both an early Content-Length check and a streaming cap
    // (including for missing/incorrect lengths and chunked transfer).
    let body = if status == 200 {
        if header_number("content-length").is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) {
            return Err(UpdateError::BodyTooLarge);
        }
        response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES as u64)
            .read_to_vec()
            .map_err(network_error)?
    } else {
        Vec::new()
    };
    Ok(HttpResponse {
        status,
        rate_remaining,
        retry_after_seconds,
        body,
    })
}

fn network_error(error: ureq::Error) -> UpdateError {
    match error {
        ureq::Error::Timeout(_) => UpdateError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => UpdateError::BodyTooLarge,
        _ => UpdateError::Network,
    }
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn parse_release(
    repository: &str,
    current: &Version,
    bytes: &[u8],
) -> Result<CheckOutcome, UpdateError> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(UpdateError::BodyTooLarge);
    }
    let release: ApiRelease =
        serde_json::from_slice(bytes).map_err(|_| UpdateError::InvalidJson)?;
    if release.draft || release.prerelease {
        return Ok(CheckOutcome::NoStableRelease);
    }
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name),
    )
    .map_err(|_| UpdateError::InvalidVersion)?;
    // Defend against a semver prerelease incorrectly marked stable by GitHub.
    if !version.pre.is_empty() {
        return Ok(CheckOutcome::NoStableRelease);
    }
    // Build metadata has no precedence in semver (Version's total ordering
    // includes it, so use cmp_precedence explicitly).
    if !version.cmp_precedence(current).is_gt() {
        return Ok(CheckOutcome::UpToDate { latest: version });
    }
    let page_url = format!(
        "https://github.com/{repository}/releases/tag/{}",
        encode_segment(&release.tag_name)
    );
    Ok(CheckOutcome::Available(Release { version, page_url }))
}

fn encode_segment(value: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const REPOSITORY: &str = "official-owner/winMoos";

    fn response(status: u16, body: &[u8]) -> HttpResponse {
        HttpResponse {
            status,
            rate_remaining: None,
            retry_after_seconds: None,
            body: body.to_vec(),
        }
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag, "draft": draft, "prerelease": prerelease,
            // Never trust server-supplied links or asset URLs.
            "html_url": "https://evil.example/download.exe",
            "assets": [{"browser_download_url": "file:///C:/evil.exe"}]
        }))
        .unwrap()
    }

    fn compare(current: &str, tag: &str) -> Result<CheckOutcome, UpdateError> {
        check_with(REPOSITORY, current, |_| {
            Ok(response(200, &release(tag, false, false)))
        })
    }

    #[test]
    fn agent_is_https_only_verified_bounded_and_does_not_follow_redirects() {
        let config = agent_config();
        assert!(config.https_only());
        assert_eq!(config.max_redirects(), 0);
        assert!(!config.http_status_as_error());
        assert_eq!(config.timeouts().global, Some(REQUEST_TIMEOUT));
        assert_eq!(config.timeouts().connect, Some(CONNECT_TIMEOUT));
        assert_eq!(config.timeouts().recv_body, Some(REQUEST_TIMEOUT));
        let tls = config.tls_config();
        assert_eq!(tls.provider(), ureq::tls::TlsProvider::Rustls);
        assert!(!tls.disable_verification());
        assert!(tls.use_sni());
        assert!(matches!(tls.root_certs(), ureq::tls::RootCerts::WebPki));
        assert!(tls.unversioned_rustls_crypto_provider().is_some());
    }

    #[test]
    fn unconfigured_and_invalid_builds_make_zero_requests() {
        let calls = Cell::new(0);
        let transport = |_: &str| {
            calls.set(calls.get() + 1);
            Ok(response(500, b""))
        };
        assert_eq!(
            check_with("", "not-even-semver", transport),
            Ok(CheckOutcome::NotConfigured)
        );
        for repository in [
            " ",
            "https://github.com/owner/repo",
            "owner",
            "/repo",
            "owner/",
            "owner/repo/extra",
            "owner/..",
            "owner/.",
            "owner/repo?x=1",
            "owner/repo#x",
            "owner/repo%2Fextra",
            "owner\\repo",
            "owner/repo\n",
            "-owner/repo",
            "owner-/repo",
            "owner@evil.example/repo",
            "拥有者/repo",
        ] {
            assert_eq!(
                check_with(repository, "1.0.0", transport),
                Err(UpdateError::InvalidRepository)
            );
        }
        assert_eq!(
            check_with(REPOSITORY, "bad", transport),
            Err(UpdateError::InvalidVersion)
        );
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn uses_exact_official_api_and_constructs_official_release_url() {
        let calls = Cell::new(0);
        let result = check_with(REPOSITORY, "1.0.0", |url| {
            calls.set(calls.get() + 1);
            assert_eq!(
                url,
                "https://api.github.com/repos/official-owner/winMoos/releases/latest"
            );
            Ok(response(200, &release("v2.0.0+build.1", false, false)))
        })
        .unwrap();
        let CheckOutcome::Available(release) = result else {
            panic!("expected update")
        };
        assert_eq!(
            release.page_url,
            "https://github.com/official-owner/winMoos/releases/tag/v2.0.0%2Bbuild.1"
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(encode_segment("a/b?#%\\"), "a%2Fb%3F%23%25%5C");
    }

    #[test]
    fn compares_semver_not_lexical_order_and_never_downgrades() {
        for (current, tag, newer) in [
            ("1.9.0", "v1.10.0", true),
            ("1.10.0", "1.9.0", false),
            ("1.0.0", "v1.0.0", false),
            ("2.0.0", "1.99.0", false),
            ("1.0.0-rc.1", "1.0.0", true),
            ("1.0.0+aaa", "1.0.0+zzz", false),
            ("1.0.0+zzz", "1.0.0+aaa", false),
        ] {
            let result = compare(current, tag).unwrap();
            assert_eq!(
                matches!(result, CheckOutcome::Available(_)),
                newer,
                "{current} vs {tag}"
            );
        }
    }

    #[test]
    fn excludes_drafts_prereleases_and_semver_prereleases() {
        for (tag, draft, prerelease) in [
            ("v9.0.0", true, false),
            ("v9.0.0", false, true),
            ("v9.0.0-beta.1", false, false),
            ("not-a-version", true, true),
        ] {
            assert_eq!(
                check_with(REPOSITORY, "1.0.0", |_| {
                    Ok(response(200, &release(tag, draft, prerelease)))
                }),
                Ok(CheckOutcome::NoStableRelease)
            );
        }
        assert_eq!(
            check_with(REPOSITORY, "1.0.0", |_| Ok(response(404, b"not JSON"))),
            Ok(CheckOutcome::NoStableRelease)
        );
    }

    #[test]
    fn rejects_invalid_json_schema_and_versions() {
        for body in [
            b"".as_slice(),
            b"{broken",
            b"[]",
            b"null",
            b"{}",
            br#"{"tag_name":"2.0.0","draft":false}"#,
            br#"{"tag_name":2,"draft":false,"prerelease":false}"#,
            br#"{"tag_name":"2.0.0","draft":false,"prerelease":"false"}"#,
            b"\xff",
        ] {
            assert_eq!(
                check_with(REPOSITORY, "1.0.0", |_| Ok(response(200, body))),
                Err(UpdateError::InvalidJson)
            );
        }
        for tag in [
            "latest",
            "V2.0.0",
            "v2.0",
            "2.0.0/../../evil",
            " 2.0.0",
            "2.0.0\n",
        ] {
            assert_eq!(compare("1.0.0", tag), Err(UpdateError::InvalidVersion));
        }
    }

    #[test]
    fn reports_http_errors_and_does_not_parse_error_bodies_or_follow_redirects() {
        for status in [301, 302, 307, 308, 401, 403, 500, 503] {
            assert_eq!(
                check_with(REPOSITORY, "1.0.0", |_| Ok(response(status, b"bad JSON"))),
                Err(UpdateError::Http(status))
            );
        }
        for status in [403, 429] {
            assert_eq!(
                check_with(REPOSITORY, "1.0.0", |_| {
                    let mut r = response(status, b"bad JSON");
                    r.rate_remaining = Some(0);
                    r.retry_after_seconds = Some(60);
                    Ok(r)
                }),
                Err(UpdateError::RateLimited {
                    retry_after_seconds: Some(60)
                })
            );
        }
        assert_eq!(
            check_with(REPOSITORY, "1.0.0", |_| Ok(response(429, b""))),
            Err(UpdateError::RateLimited {
                retry_after_seconds: None
            })
        );
        assert_eq!(
            check_with(REPOSITORY, "1.0.0", |_| {
                let mut r = response(403, b"");
                r.retry_after_seconds = Some(10);
                Ok(r)
            }),
            Err(UpdateError::RateLimited {
                retry_after_seconds: Some(10)
            })
        );
    }

    #[test]
    fn propagates_transport_failures_without_retry() {
        for error in [
            UpdateError::Timeout,
            UpdateError::Network,
            UpdateError::BodyTooLarge,
        ] {
            let calls = Cell::new(0);
            assert_eq!(
                check_with(REPOSITORY, "1.0.0", |_| {
                    calls.set(calls.get() + 1);
                    Err(error.clone())
                }),
                Err(error)
            );
            assert_eq!(calls.get(), 1);
        }
        assert_eq!(
            network_error(ureq::Error::BodyExceedsLimit(1)),
            UpdateError::BodyTooLarge
        );
    }

    #[test]
    fn enforces_body_limit_before_json_parsing_and_accepts_exact_limit() {
        let mut body = release("2.0.0", false, false);
        body.resize(MAX_RESPONSE_BYTES, b' ');
        assert!(matches!(
            check_with(REPOSITORY, "1.0.0", |_| Ok(response(200, &body))),
            Ok(CheckOutcome::Available(_))
        ));
        body.push(b' ');
        assert_eq!(
            check_with(REPOSITORY, "1.0.0", |_| Ok(response(200, &body))),
            Err(UpdateError::BodyTooLarge)
        );
    }
}
