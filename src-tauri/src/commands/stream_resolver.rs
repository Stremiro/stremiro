use crate::providers::fetch_policy::{
    build_media_http_client, follow_media_redirects, same_origin_for_proxy_headers,
};
use serde::Serialize;
use std::sync::LazyLock;
use std::time::Duration;

static PROBE_CLIENT: LazyLock<reqwest::Result<reqwest::Client>> =
    LazyLock::new(|| build_media_http_client(Duration::from_secs(8)));

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedStream {
    pub url: String,
    /// mpv string-list of the final origin's bounded headers. Secrets: never log/persist.
    pub mpv_http_header_fields: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BestResolvedStream {
    pub url: String,
    pub cache_ttl_ms: u64,
    /// Stable addon-instance id of the winner: feeds source-health attribution and resume binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_family: Option<String>,
    /// Winner's stream identity — after a preferred-pick failover this names the actual stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_key: Option<String>,
    /// mpv string-list of the final origin's bounded headers. Secrets: never log/persist.
    pub mpv_http_header_fields: String,
}

/// Why `resolve_best_stream` produced no winner — the frontend picks guidance from `kind`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveStreamErrorKind {
    NoStreams,
    NoDirectUrl,
    RateLimited,
    #[default]
    Failed,
    Cancelled,
}

pub type ResolveStreamError = super::CommandError<ResolveStreamErrorKind>;

/// One candidate probe failure. `rate_limited` comes from the HTTP status so callers never sniff message text.
#[derive(Debug)]
pub(crate) struct ProbeError {
    pub message: String,
    pub rate_limited: bool,
}

impl ProbeError {
    fn status(message: String, status: u16) -> Self {
        Self {
            message,
            rate_limited: status == reqwest::StatusCode::TOO_MANY_REQUESTS.as_u16(),
        }
    }
}

impl From<String> for ProbeError {
    fn from(message: String) -> Self {
        Self {
            message,
            rate_limited: false,
        }
    }
}

/// Statuses where the server refuses the probe itself (auth-gated, HEAD-disabled,
/// range-unsupported), not a dead stream — pass the URL through to libmpv.
/// Every other failure stays hard so dead links fail over to the next candidate.
fn is_advisory_probe_status(status: u16) -> bool {
    matches!(status, 401 | 403 | 407 | 405 | 501 | 416)
}

fn validate_probe_content_type(headers: &reqwest::header::HeaderMap) -> Result<(), String> {
    let Some(content_type) = headers.get(reqwest::header::CONTENT_TYPE) else {
        return Ok(());
    };
    let media_type = content_type
        .as_bytes()
        .split(|byte| *byte == b';')
        .next()
        .unwrap_or_default()
        .trim_ascii();
    if media_type.eq_ignore_ascii_case(b"text/html")
        || media_type.eq_ignore_ascii_case(b"application/xhtml+xml")
        || media_type.eq_ignore_ascii_case(b"application/json")
    {
        return Err("Direct stream probe returned HTML or JSON instead of media.".to_string());
    }
    Ok(())
}

/// Outbound header map for header-gated CDN playback — entries already bounded; never logged.
fn proxy_header_map(headers: &[(String, String)]) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in headers {
        let (Ok(header_name), Ok(header_value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) else {
            continue;
        };
        map.append(header_name, header_value);
    }
    map
}

async fn resolve_stream_redirects(
    client: &reqwest::Client,
    initial: &reqwest::Url,
    response: reqwest::Response,
    headers: &reqwest::header::HeaderMap,
    context: &str,
) -> Result<reqwest::Url, ProbeError> {
    let (landed, response) = follow_media_redirects(initial, response, headers, |url| {
        client.get(url).header(reqwest::header::RANGE, "bytes=0-0")
    })
    .await
    .map_err(|error| format!("{context} {error}"))?;
    let status = response.status();
    if status.is_success() {
        validate_probe_content_type(response.headers())?;
    } else if !is_advisory_probe_status(status.as_u16()) {
        return Err(ProbeError::status(
            format!(
                "{context} redirect chain ended with HTTP {}",
                status.as_u16()
            ),
            status.as_u16(),
        ));
    }
    // Let mpv handle advisory responses at the vetted URL with that origin's headers.
    Ok(landed)
}

async fn resolve_final_direct_url(
    direct_url: &reqwest::Url,
    request_headers: &[(String, String)],
) -> Result<reqwest::Url, ProbeError> {
    let client = PROBE_CLIENT
        .as_ref()
        .map_err(|_| "Could not initialize the stream probe HTTP client.".to_string())?;
    // Header-gated CDNs answer probes only with their required headers — the same entries libmpv will send.
    let headers = proxy_header_map(request_headers);
    let head_error = match client
        .head(direct_url.clone())
        .headers(headers.clone())
        .send()
        .await
    {
        Ok(resp) if resp.status().is_redirection() => {
            return resolve_stream_redirects(client, direct_url, resp, &headers, "HEAD").await;
        }
        // Some servers report a default type on HEAD only; the range GET decides.
        Ok(resp) if resp.status().is_success() => match validate_probe_content_type(resp.headers())
        {
            Ok(()) => return Ok(direct_url.clone()),
            Err(message) => message,
        },
        Ok(resp) => {
            let status = resp.status();
            let message = format!("HEAD probe returned HTTP {}", status.as_u16());
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                return Err(ProbeError::status(message, status.as_u16()));
            }
            message
        }
        // reqwest errors embed the full URL (possibly a signed token) — drop it before IPC.
        Err(error) => format!("HEAD probe failed: {}", error.without_url()),
    };

    match client
        .get(direct_url.clone())
        .headers(headers.clone())
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_redirection() => {
            resolve_stream_redirects(
                client,
                direct_url,
                resp,
                &headers,
                &format!("{head_error};"),
            )
            .await
        }
        Ok(resp) if resp.status().is_success() => {
            validate_probe_content_type(resp.headers())?;
            Ok(direct_url.clone())
        }
        // Only the GET's own advisory statuses pass — a HEAD-only advisory never overrides a hard GET failure.
        Ok(resp) if is_advisory_probe_status(resp.status().as_u16()) => Ok(direct_url.clone()),
        Ok(resp) => {
            let status = resp.status().as_u16();
            Err(ProbeError::status(
                format!("{head_error}; range probe returned HTTP {status}"),
                status,
            ))
        }
        Err(error) => {
            Err(format!("{head_error}; range probe failed: {}", error.without_url()).into())
        }
    }
}

fn format_mpv_http_header_fields(headers: &[(String, String)]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let capacity = headers
        .iter()
        .map(|(name, value)| name.len() + value.len() + 3)
        .sum();
    // mpv's string-list uses comma separators and backslash escaping.
    let mut formatted = String::with_capacity(capacity);
    for (index, (name, value)) in headers.iter().enumerate() {
        if index > 0 {
            formatted.push(',');
        }
        for ch in name.chars().chain(": ".chars()).chain(value.chars()) {
            if matches!(ch, '\\' | ',') {
                formatted.push('\\');
            }
            formatted.push(ch);
        }
    }
    formatted
}

const INVALID_RESOLVED_URL_MESSAGE: &str =
    "Resolved stream URL is invalid, oversized or an unverifiable HTTPS IP address.";

fn resolved_mpv_headers(
    initial: &reqwest::Url,
    landed: &reqwest::Url,
    request_headers: &[(String, String)],
) -> String {
    if same_origin_for_proxy_headers(initial, landed) {
        format_mpv_http_header_fields(request_headers)
    } else {
        String::new()
    }
}

fn build_resolved_direct_stream_from_url(
    initial: &reqwest::Url,
    landed: reqwest::Url,
    request_headers: &[(String, String)],
) -> Result<ResolvedStream, String> {
    if !super::streaming_helpers::is_valid_playback_url(&landed) {
        return Err(INVALID_RESOLVED_URL_MESSAGE.to_string());
    }
    let mpv_http_header_fields = resolved_mpv_headers(initial, &landed, request_headers);
    Ok(ResolvedStream {
        url: landed.into(),
        mpv_http_header_fields,
    })
}

pub(crate) const MISSING_DIRECT_URL_MESSAGE: &str = "This stream has no direct playback URL. Use a source addon that returns direct-link streams for this content.";

/// Resolve an addon direct stream URL to its playable landing URL, following redirects under the fetch policy.
pub(crate) async fn resolve_stream_inner(
    url: &reqwest::Url,
    request_headers: &[(String, String)],
) -> Result<ResolvedStream, ProbeError> {
    let landed = resolve_final_direct_url(url, request_headers)
        .await
        .map_err(|error| ProbeError {
            message: format!("Direct stream validation failed: {}", error.message),
            rate_limited: error.rate_limited,
        })?;

    build_resolved_direct_stream_from_url(url, landed, request_headers).map_err(ProbeError::from)
}

#[cfg(test)]
mod tests;
