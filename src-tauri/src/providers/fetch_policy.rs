use super::{
    lock_or_recover, read_bounded_body,
    ttl_cache::{FetchFailure, TtlCache},
    BoundedBodyError,
};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Semaphore;

const ADDON_REQUESTS_PER_ORIGIN: usize = 4;
const ADDON_RATE_LIMIT_DEFAULT: Duration = Duration::from_secs(30);
const MAX_COOLDOWN: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const ADDON_RATE_LIMITED: &str = "Addon is rate limited. Please try again later.";
static ADDON_ORIGINS: LazyLock<Mutex<HashMap<String, Weak<Semaphore>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static ADDON_RATE_LIMITS: LazyLock<TtlCache<Instant>> =
    LazyLock::new(|| TtlCache::new(128, ADDON_RATE_LIMIT_DEFAULT, ADDON_RATE_LIMIT_DEFAULT));

pub(crate) fn purge_expired_caches() {
    if let Some(limits) = LazyLock::get(&ADDON_RATE_LIMITS) {
        limits.purge_expired();
    }
    if let Some(origins) = LazyLock::get(&ADDON_ORIGINS) {
        let mut origins = lock_or_recover(origins);
        origins.retain(|_, limit| limit.strong_count() > 0);
        if origins.is_empty() || (origins.capacity() > 32 && origins.len() * 4 < origins.capacity())
        {
            origins.shrink_to_fit();
        }
    }
}

pub(super) async fn fetch_addon_body(
    request: reqwest::RequestBuilder,
    max_bytes: usize,
    send_message: impl Fn(&reqwest::Error) -> String,
    status_message: impl FnOnce(reqwest::StatusCode) -> String,
    too_large: impl Fn(Option<u64>) -> String,
) -> Result<Vec<u8>, FetchFailure> {
    let send_error = |error: reqwest::Error| {
        let error = error.without_url();
        FetchFailure::from_send_error(&error, send_message(&error))
    };
    let (client, request) = request.build_split();
    let request = request.map_err(&send_error)?;
    let origin = request.url().origin().ascii_serialization();
    if ADDON_RATE_LIMITS.get(&origin).is_some() {
        return Err(FetchFailure::Deferred(ADDON_RATE_LIMITED.to_string()));
    }
    let limit = {
        let mut origins = lock_or_recover(&ADDON_ORIGINS);
        origins
            .get(&origin)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                origins.retain(|_, limit| limit.strong_count() > 0);
                let limit = Arc::new(Semaphore::new(ADDON_REQUESTS_PER_ORIGIN));
                origins.insert(origin.clone(), Arc::downgrade(&limit));
                limit
            })
    };
    let _permit = limit
        .acquire()
        .await
        .expect("addon semaphore is never closed");
    // A sibling may have received 429 after our first cooldown check.
    if ADDON_RATE_LIMITS.get(&origin).is_some() {
        return Err(FetchFailure::Deferred(ADDON_RATE_LIMITED.to_string()));
    }
    let response = client.execute(request).await.map_err(send_error)?;
    let status = response.status();
    if let Some(delay) = retry_after_delay(&response, ADDON_RATE_LIMIT_DEFAULT) {
        ADDON_RATE_LIMITS.extend_deadline(&origin, delay);
        return Err(FetchFailure::Deferred(status_message(status)));
    }
    if !status.is_success() {
        return Err(FetchFailure::from_http_status(
            status,
            status_message(status),
        ));
    }
    Ok(read_bounded_body(response, max_bytes, too_large).await?)
}

pub(super) fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(super) fn retry_after_delay(
    response: &reqwest::Response,
    minimum: Duration,
) -> Option<Duration> {
    let seconds = match response.status() {
        reqwest::StatusCode::TOO_MANY_REQUESTS => {
            retry_after_seconds(response.headers()).unwrap_or_default()
        }
        reqwest::StatusCode::SERVICE_UNAVAILABLE => {
            retry_after_seconds(response.headers()).filter(|&s| s > 0)?
        }
        _ => return None,
    };
    Some(Duration::from_secs(seconds).clamp(minimum, MAX_COOLDOWN))
}

pub(crate) fn retry_after_seconds(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let value = value.trim();
            value.parse().ok().or_else(|| {
                parse_imf_fixdate(value).map(|epoch| epoch.saturating_sub(unix_now_secs()))
            })
        })
}

pub(super) fn cooldown_from_now(delay: Duration) -> Instant {
    Instant::now() + delay.min(MAX_COOLDOWN)
}

/// IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`) - epoch seconds; reuses the
/// validated Gregorian ordinal, relative to 1970-01-01.
fn parse_imf_fixdate(value: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_, date) = value.split_once(", ")?;
    let mut parts = date.split(' ');
    let day = parts.next()?;
    let month_name = parts.next()?;
    let month = MONTHS.iter().position(|name| *name == month_name)? + 1;
    let year = parts.next()?;
    let mut clock = parts.next()?.split(':');
    let hour: u32 = clock.next()?.parse().ok()?;
    let minute: u32 = clock.next()?.parse().ok()?;
    let second: u32 = clock.next()?.parse().ok()?;
    // Exactly three clock components and exactly one GMT token - no extras.
    if clock.next().is_some() || parts.next() != Some("GMT") || parts.next().is_some() {
        return None;
    }
    if hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let date = format!("{year}-{month:02}-{day}");
    let ordinal = crate::commands::calendar_commands::date_ordinal(&date)?;
    let epoch = crate::commands::calendar_commands::date_ordinal("1970-01-01")?;
    let days = ordinal.checked_sub(epoch)?;
    Some(days as u64 * 86_400 + hour as u64 * 3_600 + minute as u64 * 60 + second as u64)
}

impl From<BoundedBodyError> for FetchFailure {
    fn from(error: BoundedBodyError) -> Self {
        match error {
            BoundedBodyError::TooLarge(message) => Self::Fatal(message),
            BoundedBodyError::Read(message) => Self::Retryable(message),
        }
    }
}

/// Max redirects per addon/stream fetch — shared with the direct-stream probe (`commands::stream_resolver`).
pub(crate) const MAX_REDIRECT_HOPS: usize = 5;

fn ip_literal(url: &reqwest::Url) -> Option<IpAddr> {
    url.host_str()?.trim_matches(['[', ']']).parse().ok()
}

/// The URL parser canonicalizes IPv4 spellings before this check.
pub(crate) fn is_blocked_ip_literal(url: &reqwest::Url) -> bool {
    ip_literal(url).is_some_and(|ip| is_non_routable_ip(&ip.to_canonical()))
}

pub(crate) fn is_local_address(url: &reqwest::Url) -> bool {
    is_blocked_ip_literal(url)
        || url
            .host_str()
            .is_some_and(|host| host.trim_end_matches('.').rsplit('.').next() == Some("localhost"))
}

fn is_non_routable_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(value) => {
            let octets = value.octets();
            // Loopback, unspecified, link-local, private, multicast, shared
            // 100.64/10, broadcast, documentation/benchmark, reserved IANA blocks.
            octets[0] == 0
                || octets[0] == 10
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || octets[0] == 127
                || (octets[0] == 169 && octets[1] == 254)
                || (octets[0] == 172 && (16..=31).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 168)
                || octets[0] >= 224
                || (octets[0] == 192 && octets[1] == 0 && (octets[2] == 0 || octets[2] == 2))
                || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
                || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
                || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        }
        IpAddr::V6(value) => {
            let segments = value.segments();
            // Unspecified, loopback, link-local fe80::/10, site-local fec0::/10, ULA fc00::/7,
            // doc 2001:db8::/32, benchmark 2001:2::/48, multicast, discard
            // 100::/64, and the IPv4-embedding transition leftovers
            // (6to4 2002::/16, Teredo 2001::/32).
            value.is_unspecified()
                || value.is_loopback()
                || value.is_multicast()
                || (segments[0] & 0xffc0) == 0xfe80
                || (segments[0] & 0xffc0) == 0xfec0
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] == 0x2001 && segments[1] == 0x0db8)
                || (segments[0] == 0x2001 && segments[1] == 0x0002)
                || (segments[0] == 0x0064 && segments[1] == 0xff9b)
                || (segments[0] == 0x0100 && segments[1] == 0)
                || segments[0] == 0x2002
                || (segments[0] == 0x2001 && segments[1] == 0)
        }
    }
}

/// A `user:pass@host` target would leak secrets into request lines and logs.
fn redirect_target_has_userinfo(next: &reqwest::Url) -> bool {
    !next.username().is_empty() || next.password().is_some()
}

/// http(s) scheme with no embedded credentials — the shared gate for privileged fetch/redirect targets.
pub(crate) fn is_plain_http_url(parsed: &reqwest::Url) -> bool {
    matches!(parsed.scheme(), "http" | "https") && !redirect_target_has_userinfo(parsed)
}

/// HTTPS to an IP literal: the bundled FFmpeg skips TLS identity checks for it. `Url` normalizes numeric IPv4 forms.
pub(crate) fn is_ip_literal_https(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && ip_literal(url).is_some()
}

/// HTTPS stays encrypted. A redirect to a local address must match the configured host and port.
pub(crate) fn redirect_target_allowed(
    initial: &reqwest::Url,
    previous: &reqwest::Url,
    next: &reqwest::Url,
) -> bool {
    if !is_plain_http_url(next) || (previous.scheme() == "https" && next.scheme() == "http") {
        return false;
    }
    if !is_local_address(next) {
        return true;
    }
    match (initial.host_str(), next.host_str()) {
        (Some(first), Some(target)) => {
            first.eq_ignore_ascii_case(target)
                && initial.port_or_known_default() == next.port_or_known_default()
        }
        _ => false,
    }
}

/// True on same origin (scheme, host, effective port) — cross-origin hops must
/// drop secret headers or a CDN `302` exfiltrates tokens to an attacker host.
pub(crate) fn same_origin_for_proxy_headers(initial: &reqwest::Url, next: &reqwest::Url) -> bool {
    initial.scheme().eq_ignore_ascii_case(next.scheme())
        && initial
            .host_str()
            .zip(next.host_str())
            .is_some_and(|(first, target)| first.eq_ignore_ascii_case(target))
        && initial.port_or_known_default() == next.port_or_known_default()
}

pub(crate) fn resolve_redirect_url(
    base: &reqwest::Url,
    location: &str,
) -> Result<reqwest::Url, String> {
    let mut target = base
        .join(location)
        .map_err(|_| "redirect target URL is invalid".to_string())?;
    if !location.contains('#') {
        target.set_fragment(base.fragment());
    }
    Ok(target)
}

pub(crate) fn build_media_http_client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    super::ensure_rustls_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        .build()
}

/// Follow media redirects from a client built with automatic redirects disabled.
pub(crate) async fn follow_media_redirects(
    initial: &reqwest::Url,
    mut response: reqwest::Response,
    headers: &reqwest::header::HeaderMap,
    request: impl Fn(reqwest::Url) -> reqwest::RequestBuilder,
) -> Result<(reqwest::Url, reqwest::Response), String> {
    let mut current = initial.clone();
    for _ in 0..MAX_REDIRECT_HOPS {
        if !response.status().is_redirection() {
            return Ok((current, response));
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| "redirect chain had no followable target".to_string())?;
        let next = resolve_redirect_url(&current, location)?;
        if !redirect_target_allowed(initial, &current, &next) {
            return Err("redirect target was blocked by fetch policy".to_string());
        }
        drop(response);
        let mut outgoing = request(next.clone());
        if same_origin_for_proxy_headers(initial, &next) {
            outgoing = outgoing.headers(headers.clone());
        }
        response = outgoing
            .send()
            .await
            .map_err(|error| format!("redirect request failed: {}", error.without_url()))?;
        current = next;
    }
    if response.status().is_redirection() {
        return Err("redirect chain exceeded the hop limit".to_string());
    }
    Ok((current, response))
}

/// Redirect policy for every client touching addon-controlled URLs — violations
/// fail the request with a static, credential-free message.
pub(crate) fn ssrf_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt: reqwest::redirect::Attempt| {
        if attempt.previous().len() > MAX_REDIRECT_HOPS {
            return attempt.error("too many redirects");
        }
        let hops = attempt.previous();
        let allowed = hops
            .first()
            .zip(hops.last())
            .is_some_and(|(initial, previous)| {
                redirect_target_allowed(initial, previous, attempt.url())
            });
        if allowed {
            attempt.follow()
        } else {
            attempt.error("redirect target blocked by fetch policy")
        }
    })
}

#[cfg(test)]
mod tests;
