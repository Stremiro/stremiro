use super::config_store::{strip_ascii_prefix_ignore_case, AddonConfig};
use super::history_helpers::STREAM_KEY_MAX_CHARS;
use super::language::{bracketed_language_tags, flag_language_tags};
use crate::providers::addon_resource::is_magnet_url;
use crate::providers::addons::{
    language_mention_is_audio, normalize_separators, stream_contains_batch_texts, AddonStream,
    StreamDeliveryKind, StreamFlags, StreamPresentation, StreamReleaseKind, StreamResolution,
    StreamResolutionTier,
};
use crate::providers::fetch_policy::{is_ip_literal_https, is_plain_http_url};
use crate::providers::{non_blank, push_unique, CONTENT_HASH_URN_PREFIX};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

static STREAM_FAMILY_EPISODE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)",
        r"\bs\d{1,2}[\s._]*e\d{1,4}(?:-?e\d{1,4})*\b",
        r"|\b\d{1,2}x\d{1,4}\b",
        r"|\b(?:episode|ep)\.?\s*\d{1,4}\b",
        r"|(?:^|\s|\b)(?:#(?P<hash_episode>\d{1,4})",
        r"|(?:season\s*\d+\s*)?-\s*(?P<dash_episode>\d{2,4}))\b"
    ))
    .expect("valid stream family episode regex")
});
static STREAM_FAMILY_SIZE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b\d+(?:[.,]\d+)?\s*(?:k|m|g|t)i?b\b").expect("valid stream family size regex")
});
static STREAM_FAMILY_SEASON_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bseason[\s._-]*\d+\b").expect("valid stream family season regex")
});
/// Emoji/pictograph blocks addons decorate names with, plus joiners and variation selectors.
fn is_display_pictograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1F000..=0x1FAFF
            | 0x2300..=0x23FF
            | 0x2600..=0x27BF
            | 0x2B00..=0x2BFF
            | 0x200D
            | 0x20E3
            | 0xFE0E
            | 0xFE0F
            | 0xE0020..=0xE007F
    )
}
static STREAM_BRACKET_PADDING_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([\[(])\s+|\s+([\])])").expect("valid stream bracket padding regex")
});
static STREAM_EMPTY_BRACKETS_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\]|\(\)").expect("valid stream empty brackets regex"));
static STREAM_FILENAME_HINT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([\w].*\d{3,4}p|S\d{1,2}E\d{1,4})").expect("valid stream filename hint regex")
});
static STREAM_CLIP_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    // Only release-position markers count; title words before episode/year/quality tokens do not.
    // Inputs come from `StreamMatchText` which is already lowercased.
    Regex::new(concat!(
        r"\b(?:s[0-9]{1,2}(?:e[0-9]{1,4})*|[0-9]{1,2}x[0-9]{1,4}",
        r"|(?:19|20)[0-9]{2}|[0-9]{3,4}p|[48]k)\b[^\r\n]*\b(?:sample|trailer|teaser)\b",
        r"|\b(?:sample|trailer|teaser)\.(?:mkv|mp4|avi|webm|mov|m4v|ts|m2ts)\b"
    ))
    .expect("valid stream clip regex")
});

fn normalize_stream_family_component(value: &str) -> Option<String> {
    // `_` is a word char and defeats the `\b` anchors below — normalize separators
    // first or `_`-joined release names keep episode/size tokens and fragment the key.
    let value = normalize_separators(value);
    // Strip sizes first so a dash followed by "12 GB" cannot leave a stray "GB".
    let normalized = STREAM_FAMILY_SIZE_REGEX.replace_all(&value, " ");
    let normalized =
        STREAM_FAMILY_EPISODE_REGEX.replace_all(&normalized, |captures: &regex::Captures<'_>| {
            let bare_episode = captures
                .name("hash_episode")
                .or_else(|| captures.name("dash_episode"))
                .and_then(|value| value.as_str().parse::<u32>().ok());
            if bare_episode.is_some_and(|number| (1900..=2099).contains(&number)) {
                &normalized[captures.get(0).expect("episode match").range()]
            } else {
                " "
            }
        });
    let mut component = String::with_capacity(normalized.len().min(64));
    for word in normalized
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(12)
    {
        if !component.is_empty() {
            component.push('-');
        }
        for byte in word.bytes() {
            component.push(byte.to_ascii_lowercase() as char);
        }
    }
    (!component.is_empty()).then_some(component)
}

fn join_words<'a>(words: impl Iterator<Item = &'a str>, separator: char) -> String {
    let mut joined = String::new();
    for word in words {
        if !joined.is_empty() {
            joined.push(separator);
        }
        joined.push_str(word);
    }
    joined
}

fn stream_family_source_key(source_id: &str) -> Option<String> {
    let source_id = normalize_source_id(source_id)?;
    // URL ids already contain the original source digest; keep saved release-family matches.
    if let Some(digest) = source_id
        .strip_prefix("addon-url:")
        .filter(|digest| is_lower_sha256_hex(digest))
    {
        return Some(format!("v2:{digest}"));
    }
    Some(format!("v2:{:x}", Sha256::digest(source_id.as_bytes())))
}

fn is_lower_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn remap_stream_family_source(family: &str, from: &str, to: &str) -> Option<String> {
    let (source, suffix) = family.split_once('|')?;
    if source != stream_family_source_key(from)? {
        return None;
    }
    Some(format!("{}|{suffix}", stream_family_source_key(to)?))
}

pub(crate) fn is_current_stream_family(value: &str) -> bool {
    let Some((source, family)) = value.split_once('|') else {
        return false;
    };
    source.strip_prefix("v2:").is_some_and(is_lower_sha256_hex)
        && family.split_once(':').is_some_and(|(kind, component)| {
            matches!(kind, "binge" | "release" | "delivery")
                && !component.is_empty()
                && component
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

/// Source digest is constant across the batch and never exposes credential-bearing addon ids.
fn derive_stream_family_normalized(
    stream: &AddonStream,
    source_key: &str,
    delivery_kind: StreamDeliveryKind,
) -> String {
    if let Some(binge_group) = stream
        .behavior_hints
        .as_ref()
        .and_then(|hints| hints.binge_group.as_deref())
        .and_then(normalize_stream_family_component)
    {
        return stream_family(source_key, "binge", &binge_group);
    }

    let hint = stream
        .behavior_hints
        .as_ref()
        .and_then(|hints| hints.filename.as_deref())
        .or_else(|| {
            let name_is_release = stream.name.as_deref().is_some_and(|name| {
                let name = normalize_separators(name);
                STREAM_FAMILY_EPISODE_REGEX.is_match(&name)
                    || STREAM_FAMILY_SEASON_REGEX.is_match(&name)
            });
            if name_is_release {
                return None;
            }
            stream
                .title
                .as_deref()
                .and_then(|title| title.lines().map(str::trim).find(|line| !line.is_empty()))
                .filter(|line| {
                    STREAM_FILENAME_HINT_REGEX.is_match(line)
                        && line
                            .split(|ch: char| !ch.is_alphanumeric())
                            .filter(|word| !word.is_empty())
                            .take(3)
                            .count()
                            >= 3
                })
        })
        .or(stream.name.as_deref())
        .or(stream.title.as_deref())
        .and_then(normalize_stream_family_component);

    hint.map_or_else(
        || {
            let delivery = match delivery_kind {
                StreamDeliveryKind::Cached => "cached",
                StreamDeliveryKind::Http => "http",
                StreamDeliveryKind::PeerToPeer => "p2p",
            };
            stream_family(source_key, "delivery", delivery)
        },
        |value| stream_family(source_key, "release", &value),
    )
}

fn stream_family(source_key: &str, kind: &str, component: &str) -> String {
    // Consumers drop identities past this bound; digest long components instead.
    if source_key.len() + kind.len() + component.len() + 2 > SOURCE_IDENTITY_MAX_CHARS {
        format!(
            "{source_key}|{kind}:{:x}",
            Sha256::digest(component.as_bytes())
        )
    } else {
        format!("{source_key}|{kind}:{component}")
    }
}

fn stream_delivery_kind(stream: &AddonStream, has_http_url: bool) -> StreamDeliveryKind {
    // Without a direct HTTP URL the row resolves as P2P whatever the `cached` hint claims.
    if !has_http_url {
        StreamDeliveryKind::PeerToPeer
    } else if stream.cached {
        StreamDeliveryKind::Cached
    } else {
        StreamDeliveryKind::Http
    }
}

/// Covers percent-encoding of every accepted 2,048-character ingress URL.
pub(crate) const PLAYBACK_URL_MAX_BYTES: usize = 32 * 1024;

pub(crate) fn is_valid_playback_url(parsed: &reqwest::Url) -> bool {
    parsed.as_str().len() <= PLAYBACK_URL_MAX_BYTES
        && is_plain_http_url(parsed)
        && parsed.has_host()
        && !is_ip_literal_https(parsed)
}

pub(crate) fn parse_playback_url(input: &str) -> Option<reqwest::Url> {
    if input.len() > PLAYBACK_URL_MAX_BYTES {
        return None;
    }
    let parsed = reqwest::Url::parse(input).ok()?;
    is_valid_playback_url(&parsed).then_some(parsed)
}

fn parse_http_url(input: &str) -> Option<reqwest::Url> {
    let parsed = reqwest::Url::parse(input.trim()).ok()?;
    matches!(parsed.scheme(), "http" | "https").then_some(parsed)
}

fn has_playable_stream_source_with_http(stream: &AddonStream, has_http_url: bool) -> bool {
    has_http_url
        || stream.content_hash.as_deref().is_some_and(non_blank)
        || stream
            .url
            .as_deref()
            .map(str::trim)
            .is_some_and(|url| !url.is_empty() && is_magnet_url(url))
}

fn is_placeholder_no_stream(stream: &AddonStream) -> bool {
    let texts = stream.match_texts();
    let name = texts.name.as_deref().unwrap_or("");
    let title = texts.title.as_deref().unwrap_or("");
    // `no_streams_available` arrives as an underscore literal; match texts normalize `_` to space.
    let filename = texts.filename.as_deref().unwrap_or("");

    name.contains("[blocked]")
        || name.contains("no streams available")
        || title.contains("no streams found for this content")
        || title.contains("no streams available")
        || filename.contains("no streams available")
}

/// Hash segment cap so `h:{hash}:{file_idx}` fits `STREAM_KEY_MAX_CHARS` (persisted as
/// `last_stream_key`). Real btih/btmh values are far shorter; only hostile payloads reach this.
const STREAM_HASH_KEY_MAX_CHARS: usize = STREAM_KEY_MAX_CHARS - 16;

fn stream_hash_dedup_key(hash: &str, file_idx: Option<u32>) -> String {
    use std::fmt::Write as _;

    let mut key = String::with_capacity(hash.len().min(STREAM_HASH_KEY_MAX_CHARS) + 12);
    key.push_str("h:");
    for ch in hash.chars().take(STREAM_HASH_KEY_MAX_CHARS) {
        key.push(ch.to_ascii_lowercase());
    }
    let _ = write!(key, ":{}", file_idx.unwrap_or(0));
    key
}

pub(crate) fn stream_dedup_key(stream: &AddonStream) -> Option<String> {
    stream_content_hash_key(stream).or_else(|| {
        let parsed = stream.url.as_deref().and_then(parse_http_url)?;
        Some(stream_http_dedup_key(parsed, stream.file_idx))
    })
}

fn stream_content_hash_key(stream: &AddonStream) -> Option<String> {
    if let Some(hash) = stream
        .content_hash
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        return Some(stream_hash_dedup_key(hash, stream.file_idx));
    }

    // Magnet-only streams (URL but no `content_hash` — allowed by the addon spec) reuse the
    // `xt` hash as the `h:` identity so they dedupe against field-carrying duplicates.
    stream
        .url
        .as_deref()
        .and_then(magnet_xt_hash)
        .map(|hash| stream_hash_dedup_key(&hash, stream.file_idx))
}

fn stream_http_dedup_key(parsed: reqwest::Url, file_idx: Option<u32>) -> String {
    // URL variants of one file dedupe together; distinct file_idx stay separate. The URL is
    // hashed — `stream_key` is webview-facing/persisted and may carry signed-query credentials.
    let url = normalize_stream_dedup_url(parsed);
    format!(
        "uh:{:016x}:{}",
        stream_url_key_digest(&url),
        file_idx.unwrap_or(0)
    )
}

/// `xt` content hash from a `magnet:` URL (`urn:btih:`/`urn:btmh:`), lowercased.
/// Content-derived (not credential-bearing), so safe as a persisted dedup identity.
fn magnet_xt_hash(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if !is_magnet_url(trimmed) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    parsed
        .query_pairs()
        .filter(|(key, _)| key.eq_ignore_ascii_case("xt"))
        .find_map(|(_, value)| {
            let hash = strip_ascii_prefix_ignore_case(&value, CONTENT_HASH_URN_PREFIX)
                .or_else(|| strip_ascii_prefix_ignore_case(&value, "urn:btmh:"))?;
            (!hash.is_empty()).then(|| hash.to_ascii_lowercase())
        })
}

/// 64-bit stream-URL fingerprint: first 8 bytes of SHA-256 over the canonicalized URL.
/// Truncation is safe — streams per title sit far below the birthday bound — and the
/// digest is irreversible, so dedup keys carry no credential material.
fn stream_url_key_digest(normalized_url: &str) -> u64 {
    let digest = Sha256::digest(normalized_url.as_bytes());
    digest[..8]
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
}

/// Canonical stream-URL form for dedup: lowercase host, sorted query (tracking keys dropped),
/// credentials/fragment cleared. The caller supplies a validated HTTP URL.
fn normalize_stream_dedup_url(mut parsed: reqwest::Url) -> String {
    parsed.set_username("").ok();
    parsed.set_password(None).ok();
    parsed.set_fragment(None);
    if parsed.query().is_some() {
        let mut pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(key, _)| {
                ![
                    "utm_source",
                    "utm_medium",
                    "utm_campaign",
                    "utm_term",
                    "utm_content",
                    "fbclid",
                    "gclid",
                    "msclkid",
                    "ref",
                    "referrer",
                ]
                .iter()
                .any(|tracking_key| key.eq_ignore_ascii_case(tracking_key))
            })
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        pairs.sort_unstable();
        parsed.query_pairs_mut().clear().extend_pairs(
            pairs
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
    } else {
        // Saved stream keys hash this same empty query for bare and tracking-only URLs.
        parsed.set_query(Some(""));
    }
    parsed.into()
}

/// Resolution points for the composite quality score (`StreamMatchText::flags` classifier).
fn stream_resolution_quality_points(tier: StreamResolutionTier) -> i32 {
    match tier {
        StreamResolutionTier::P2160 => 400,
        StreamResolutionTier::P1080 => 300,
        StreamResolutionTier::P720 => 200,
        StreamResolutionTier::P480 => 100,
        StreamResolutionTier::Sd => 0,
    }
}

fn stream_resolution(tier: StreamResolutionTier) -> StreamResolution {
    match tier {
        StreamResolutionTier::P2160 => StreamResolution::P2160,
        StreamResolutionTier::P1080 => StreamResolution::P1080,
        StreamResolutionTier::P720 => StreamResolution::P720,
        // Badge enum stops at three tiers: 480p ranks above SD but presents as SD.
        StreamResolutionTier::P480 | StreamResolutionTier::Sd => StreamResolution::Sd,
    }
}

fn is_meta_only(value: &str) -> bool {
    value.len() < 6
        || value.chars().all(|ch| {
            is_display_pictograph(ch) || ch.is_whitespace() || matches!(ch, '[' | ']' | '|')
        })
}

fn looks_like_filename(value: &str) -> bool {
    STREAM_FILENAME_HINT_REGEX.is_match(value) || value.len() > 30
}

fn get_display_lines(stream: &AddonStream) -> (&str, Cow<'_, str>) {
    let raw_name = stream.name.as_deref().unwrap_or("");
    let raw_title = stream.title.as_deref().unwrap_or("");
    let name_first_line = raw_name.lines().next().map_or("", str::trim);
    let title_first_line = raw_title.lines().next().map_or("", str::trim);

    if is_meta_only(name_first_line) && looks_like_filename(title_first_line) {
        let mut stream_title = String::new();
        for line in raw_name.lines().skip(1) {
            if stream_title.is_empty() {
                stream_title.push_str(line.trim_start());
            } else {
                stream_title.push(' ');
                stream_title.push_str(line);
            }
        }
        stream_title.truncate(stream_title.trim_end().len());

        return (
            title_first_line,
            if stream_title.is_empty() {
                Cow::Borrowed(title_first_line)
            } else {
                Cow::Owned(stream_title)
            },
        );
    }

    let source = [name_first_line, title_first_line]
        .into_iter()
        .find(|line| !line.is_empty())
        .unwrap_or("Unknown");
    let title = if title_first_line.is_empty() {
        source
    } else {
        title_first_line
    };
    (source, Cow::Borrowed(title))
}

fn format_stream_size_label(size_bytes: Option<u64>) -> Option<String> {
    use std::fmt::Write as _;

    let size_bytes = size_bytes?;
    for (unit, scale) in [
        ("TB", 1_u64 << 40),
        ("GB", 1_u64 << 30),
        ("MB", 1_u64 << 20),
        ("KB", 1_u64 << 10),
    ] {
        if size_bytes >= scale {
            // Display-only; precision loss past 2^53 only affects the fractional digit.
            let mut label = String::with_capacity(8);
            let _ = write!(label, "{:.1}", size_bytes as f64 / scale as f64);
            if label.ends_with(".0") {
                label.truncate(label.len() - 2);
            }
            label.push_str(unit);
            return Some(label);
        }
    }
    Some(format!("{size_bytes}B"))
}

/// Display-only cleanup: drops addon emoji decoration. Pictographs become spaces first
/// so `💾1.2GB👤5` cannot fuse into `1.2GB5`.
fn strip_display_pictographs(value: &str) -> Cow<'_, str> {
    let is_display_edge = |c: char| matches!(c, '|' | '·' | '•' | '-' | ':') || c.is_whitespace();
    let trimmed = value.trim_matches(is_display_edge);
    let mut previous_space = false;
    let mut needs_spacing = false;
    let mut has_pictograph = false;
    let mut has_brackets = false;
    for ch in trimmed.chars() {
        let whitespace = ch.is_whitespace();
        if whitespace && (ch != ' ' || previous_space) {
            needs_spacing = true;
        }
        previous_space = whitespace;
        if !ch.is_ascii() && is_display_pictograph(ch) {
            has_pictograph = true;
        } else if matches!(ch, '[' | ']' | '(' | ')') {
            has_brackets = true;
        }
    }
    if !needs_spacing && !has_pictograph && !has_brackets {
        return Cow::Borrowed(trimmed);
    }
    let spaced: Cow<'_, str> = if has_pictograph {
        let mut out = String::with_capacity(trimmed.len());
        for ch in trimmed.chars() {
            if is_display_pictograph(ch) {
                out.push(' ');
            } else {
                out.push(ch);
            }
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(trimmed)
    };
    let cleaned: Cow<'_, str> = if has_brackets {
        let unpadded = STREAM_BRACKET_PADDING_REGEX.replace_all(&spaced, "${1}${2}");
        match STREAM_EMPTY_BRACKETS_REGEX.replace_all(&unpadded, " ") {
            Cow::Borrowed(_) => unpadded,
            Cow::Owned(owned) => Cow::Owned(owned),
        }
    } else {
        spaced
    };
    if !needs_spacing && !has_pictograph && matches!(cleaned, Cow::Borrowed(_)) {
        return Cow::Borrowed(trimmed);
    }
    Cow::Owned(join_words(
        cleaned.trim_matches(is_display_edge).split_whitespace(),
        ' ',
    ))
}

fn stream_audio_evidence(stream: &AddonStream, flags: StreamFlags) -> (bool, bool) {
    let mut languages = [""; 3];
    let mut language_tag_count = 0;
    'fields: for text in [stream.name.as_deref(), stream.title.as_deref()]
        .into_iter()
        .flatten()
    {
        let mut push_language = |range: std::ops::Range<usize>, language: &'static str| -> bool {
            if !language_mention_is_audio(&text[range.end..])
                || languages[..language_tag_count].contains(&language)
            {
                return false;
            }
            languages[language_tag_count] = language;
            language_tag_count += 1;
            language_tag_count == languages.len()
        };
        if text.as_bytes().iter().any(|&b| b == b'[' || b == b'(') {
            for (range, language) in bracketed_language_tags(text) {
                if push_language(range, language) {
                    break 'fields;
                }
            }
        }
        if !text.is_ascii() {
            for (range, language) in flag_language_tags(text) {
                if push_language(range, language) {
                    break 'fields;
                }
            }
        }
    }
    (
        language_tag_count == 2 || flags.dual_audio || flags.english_japanese_pair,
        language_tag_count > 2 || flags.multi_audio,
    )
}

fn build_stream_presentation(
    stream: &AddonStream,
    delivery_kind: StreamDeliveryKind,
) -> StreamPresentation {
    let (raw_source_name, raw_stream_title) = get_display_lines(stream);
    let source_name = strip_display_pictographs(raw_source_name);
    let stream_title = match strip_display_pictographs(&raw_stream_title) {
        cleaned if cleaned.is_empty() || cleaned == raw_stream_title => {
            raw_stream_title.into_owned()
        }
        cleaned => cleaned.into_owned(),
    };
    let texts = stream.match_texts();
    let flags = texts.flags;

    let (is_dual_audio, is_multi_audio) = stream_audio_evidence(stream, flags);

    StreamPresentation {
        source_name: if source_name.is_empty() {
            "Unknown".to_string()
        } else {
            source_name.into_owned()
        },
        stream_title,
        resolution: stream_resolution(flags.resolution),
        delivery_kind,
        delivery_label: match delivery_kind {
            // Wire `cached` flag carries no resolver-service identity — never a branded badge.
            StreamDeliveryKind::Cached => "Cached",
            StreamDeliveryKind::Http => "HTTP",
            StreamDeliveryKind::PeerToPeer => "P2P",
        },
        is_instantly_playable: !matches!(delivery_kind, StreamDeliveryKind::PeerToPeer),
        hdr_label: if flags.dolby_vision {
            Some("Dolby Vision")
        } else if flags.hdr10_plus {
            Some("HDR10+")
        } else if flags.hdr10 {
            Some("HDR10")
        } else if flags.hdr {
            Some("HDR")
        } else {
            None
        },
        audio_label: if flags.atmos {
            Some("Atmos")
        } else if flags.truehd {
            Some("TrueHD")
        } else if flags.dts_hd {
            Some("DTS-HD")
        } else if flags.dts {
            Some("DTS")
        } else if flags.eac3 {
            Some("DD+")
        } else if flags.aac {
            Some("AAC")
        } else {
            None
        },
        codec_label: if flags.av1 {
            Some("AV1")
        } else if flags.hevc {
            Some("HEVC")
        } else {
            None
        },
        multi_audio_label: if is_multi_audio {
            Some("MULTI")
        } else if is_dual_audio {
            Some("DUAL")
        } else {
            None
        },
        size_label: format_stream_size_label(stream.size_bytes),
        is_batch: stream_contains_batch_texts(texts),
    }
}

pub(crate) fn prepare_addon_streams(
    mut streams: Vec<AddonStream>,
    source_name: &str,
    source_id: &str,
) -> Vec<AddonStream> {
    let source_key = stream_family_source_key(source_id);

    streams.retain_mut(|stream| {
        let http_url = stream.url.as_deref().and_then(parse_http_url);
        // Playable-source probe first — the placeholder test allocates lowered match texts.
        if !has_playable_stream_source_with_http(stream, http_url.is_some())
            || is_placeholder_no_stream(stream)
        {
            return false;
        }
        let delivery_kind = stream_delivery_kind(stream, http_url.is_some());

        // The prepared key doubles as the opaque `stream_key` used by selector picks,
        // saved-stream resume, and recovery exclusion.
        let Some(dedup_key) = prepared_stream_key(stream, source_id, http_url) else {
            return false;
        };

        stream.source_name = Some(source_name.to_string());
        stream.source_id = Some(source_id.to_string());
        stream.stream_family = source_key
            .as_deref()
            .map(|source| derive_stream_family_normalized(stream, source, delivery_kind));
        stream.stream_key = dedup_key;
        stream.presentation = build_stream_presentation(stream, delivery_kind);
        true
    });

    streams
}

pub(crate) fn canonicalize_header_identity(headers: &mut [(String, String)]) {
    for (name, _) in &mut *headers {
        name.make_ascii_lowercase();
    }
    headers.sort();
}

/// Prepared identity key: content identity + source + transport shape (direct URL, request
/// headers), hashed so `stream_key` stays opaque — URLs may carry signed credentials and
/// header values are secrets. Same addon + same transport dedupes; anything else does not.
fn prepared_stream_key(
    stream: &AddonStream,
    source_id: &str,
    http_url: Option<reqwest::Url>,
) -> Option<String> {
    let content_key = stream_content_hash_key(stream).or_else(|| {
        http_url
            .clone()
            .map(|parsed| stream_http_dedup_key(parsed, stream.file_idx))
    })?;
    let direct_url = http_url.as_ref().map(reqwest::Url::as_str);
    let mut headers = stream.request_headers();
    canonicalize_header_identity(&mut headers);
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, &(source_id, content_key, direct_url, headers)).ok()?;
    Some(format!("s:{:x}", hasher.finalize()))
}

/// Prepared selector-key prefix (`s:`); the digest is validated by `normalize_stream_key`.
pub(crate) fn has_prepared_stream_key_prefix(key: &str) -> bool {
    key.starts_with("s:")
}

/// Validate IPC identities without changing legacy resume-key matching.
pub(crate) fn normalize_stream_key(input: &str) -> Option<String> {
    if input.chars().nth(STREAM_KEY_MAX_CHARS).is_some() {
        return None;
    }
    let key = input.trim();
    is_persistable_stream_key(key).then(|| key.to_string())
}

/// Legacy `h:`/`uh:` dedup-key forms persisted before prepared keys existed.
/// Resume binds these by recomputing the dedup key; prepared keys match by equality.
pub(crate) fn is_legacy_content_key(key: &str) -> bool {
    key.starts_with("h:") || key.starts_with("uh:")
}

/// Every stream-key form that may persist as `last_stream_key`: opaque hash identities
/// only — the legacy `u:` form embedded the raw URL and stays excluded. Single owner so
/// producers and resume/probe consumers can't drift.
pub(crate) fn is_persistable_stream_key(key: &str) -> bool {
    if key.len() > STREAM_KEY_MAX_CHARS {
        return false;
    }
    if let Some(digest) = key.strip_prefix("s:") {
        return digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    let Some((kind, content)) = key.split_once(':') else {
        return false;
    };
    let Some((hash, index)) = content.rsplit_once(':') else {
        return false;
    };
    let valid_hash = match kind {
        "h" => !hash.is_empty() && hash.bytes().all(|byte| byte.is_ascii_alphanumeric()),
        "uh" => hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        _ => false,
    };
    valid_hash && index.parse::<u32>().is_ok()
}

/// Bounded per-source error aggregation shared by the fan-out merges: keep the first
/// few failures so every caller joins and caps identically.
const MAX_SUMMARIZED_ERRORS: usize = 3;

pub(crate) fn push_bounded_error(errors: &mut Vec<String>, error: impl Into<String>) {
    if errors.len() < MAX_SUMMARIZED_ERRORS {
        errors.push(error.into());
    }
}

pub(crate) fn merge_unique_streams(
    merged: &mut Vec<AddonStream>,
    seen: &mut std::collections::HashSet<String>,
    streams: impl IntoIterator<Item = AddonStream>,
) {
    for stream in streams {
        // `prepare_addon_streams` already keyed the stream; recompute nothing.
        let key = &stream.stream_key;
        if !key.is_empty() && seen.insert(key.clone()) {
            merged.push(stream);
        }
    }
}

pub(crate) fn stream_absolute_episode_targets(
    media_type: &str,
    id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    absolute_episode: Option<u32>,
) -> Option<[(u32, u32); 2]> {
    if !matches!(media_type, "anime" | "series") || !id.starts_with("tt") {
        return None;
    }
    let season = season?;
    let episode = episode?;
    let absolute_episode = absolute_episode.filter(|absolute| *absolute != episode)?;
    Some([(season, absolute_episode), (1, absolute_episode)])
}

pub(crate) fn build_stream_query_ids(
    media_type: &str,
    id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    absolute_episode: Option<u32>,
) -> Vec<String> {
    // Non-episodic addon catalog types address streams by title id like movies.
    if !matches!(media_type, "series" | "anime") {
        return vec![id.to_string()];
    }
    let (Some(s), Some(e)) = (season, episode) else {
        return vec![id.to_string()];
    };

    let mut ids = vec![format!("{}:{}:{}", id, s, e)];

    if id.starts_with("tt") {
        // Addons index long-running IMDB titles differently: absolute numbering under
        // the real or season-1 slot, season 0 for specials. Try known absolute targets
        // before falling back to season-1 per-season numbering so S21E5 (abs 1000) never
        // probes S1E5 ahead of S21E1000 / S1E1000.
        if let Some(targets) =
            stream_absolute_episode_targets(media_type, id, season, episode, absolute_episode)
        {
            for (target_season, target_episode) in targets {
                push_unique(&mut ids, format!("{id}:{target_season}:{target_episode}"));
            }
        }
        if media_type == "anime" && s != 1 {
            push_unique(&mut ids, format!("{}:1:{}", id, e));
        }
        if media_type == "anime" {
            push_unique(&mut ids, format!("{}:0:{}", id, e));
        }
    } else if media_type == "anime" {
        // Namespaced anime ids (kitsu:, …) index episodes flat — `{id}:{episode}` —
        // so the `{id}:{s}:{e}` probe above misses them. Retry bare-episode and
        // absolute-episode forms; the per-addon id-prefix gate still filters.
        push_unique(&mut ids, format!("{}:{}", id, e));
        if let Some(abs_ep) = absolute_episode.filter(|abs_ep| *abs_ep != e) {
            push_unique(&mut ids, format!("{}:{}", id, abs_ep));
        }
    }

    ids
}

pub(crate) fn build_addon_source_priority_map<'a>(
    addons: impl IntoIterator<Item = &'a AddonConfig, IntoIter: ExactSizeIterator>,
) -> HashMap<String, u32> {
    let addons = addons.into_iter();
    let total = u32::try_from(addons.len()).unwrap_or(u32::MAX);
    let mut priorities = HashMap::with_capacity(addons.len());

    for (idx, addon) in addons.enumerate() {
        // Instance ids are the ordering key — addons sharing a display name keep independent ranks.
        let Some(normalized) = normalize_source_id(&addon.id) else {
            continue;
        };
        let rank = u32::try_from(idx).unwrap_or(u32::MAX);
        priorities
            .entry(normalized.to_string())
            .or_insert(total.saturating_sub(rank));
    }

    priorities
}

/// Source-identity normalization: trim, drop empties, char-bound. The bound matters —
/// normalized values persist as snapshot keys, so an unbounded IPC `source_name`/
/// `stream_family` would land in `playback_state.json` verbatim.
const SOURCE_IDENTITY_MAX_CHARS: usize = 256;

/// Display-name key: id gate plus ASCII lowercase (display names match case-insensitively; ids don't).
pub(crate) fn normalize_source_key(value: &str) -> Option<String> {
    normalize_source_id(value).map(str::to_ascii_lowercase)
}

/// Stable addon-instance identity (`AddonConfig.id`). Unlike `normalize_source_key` this
/// is case-sensitive — ids are opaque exact strings, not display names. Trim + bound only.
pub(crate) fn normalize_source_id(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty() && trimmed.chars().nth(SOURCE_IDENTITY_MAX_CHARS).is_none())
        .then_some(trimmed)
}

/// Persisted source-health key suffix for an instance id — `id:` keeps the keyspace distinct from display names.
pub(crate) fn source_health_key(source_id: &str) -> String {
    format!("id:{source_id}")
}

/// Composite quality score over the stream's flag memo; sole owner of the quality
/// constants, shared with the presentation badge (`StreamMatchText::flags`).
pub(crate) fn stream_quality_score(flags: StreamFlags) -> i32 {
    let mut score = 0;

    score += stream_resolution_quality_points(flags.resolution);

    score += match flags.release {
        StreamReleaseKind::Remux => 35,
        StreamReleaseKind::BluRay => 30,
        StreamReleaseKind::WebDl => 25,
        StreamReleaseKind::WebRip => 20,
        StreamReleaseKind::Hdtv => 10,
        StreamReleaseKind::Other => 0,
    };

    if flags.dolby_vision {
        score += 55;
    } else if flags.hdr10_plus {
        score += 52;
    } else if flags.hdr {
        score += 50;
    }

    if flags.atmos || flags.truehd {
        score += 15;
    } else if flags.dts_hd {
        score += 13;
    } else if flags.dts || flags.eac3 {
        score += 10;
    } else if flags.surround {
        score += 8;
    }

    if flags.hevc {
        score += 5;
    }

    if flags.capture_release {
        score -= 250;
    }

    score
}

/// Oversize demotion thresholds: past the cap a stream ranks below at-limit peers in its
/// tier (4K gets the larger cap — remux sizes are inherent). Applied via `stream_resolution_priority`.
const OVERSIZE_LIMIT_BYTES: u64 = 15 * 1024 * 1024 * 1024;
const OVERSIZE_LIMIT_BYTES_UHD: u64 = 20 * 1024 * 1024 * 1024;

/// The resolution/delivery half of the coordinator's recommendation key. Not itself
/// ordered: `StreamRecommendationKey` is the sort key; `oversize` is a flag, not a rank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamResolutionPriority {
    pub viability: u8,
    pub quality: i32,
    pub language_bonus: u8,
    pub oversize: bool,
    pub seeders: u32,
    pub size_bytes: u64,
}

pub(crate) fn stream_resolution_priority(
    stream: &AddonStream,
    flags: StreamFlags,
) -> StreamResolutionPriority {
    let texts = stream.match_texts();
    let is_clip = [
        texts.filename.as_deref(),
        texts.title.as_deref(),
        texts.name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|text| {
        (text.contains("sample") || text.contains("trailer") || text.contains("teaser"))
            && STREAM_CLIP_REGEX.is_match(text)
    });
    let viability = match stream.presentation.delivery_kind {
        _ if is_clip => 0,
        StreamDeliveryKind::Cached => 4,
        StreamDeliveryKind::Http => 3,
        // A magnet-only stream (URL `xt`, no `content_hash` field) shares the `h:` dedup
        // identity with the field-carrying spelling, so it earns the same viability —
        // otherwise arrival order decides the rank input.
        StreamDeliveryKind::PeerToPeer
            if stream.content_hash.as_deref().is_some_and(non_blank)
                || stream.url.as_deref().and_then(magnet_xt_hash).is_some() =>
        {
            2
        }
        StreamDeliveryKind::PeerToPeer => 1,
    };

    let size_bytes = stream.size_bytes.unwrap_or(0);
    let has_audio_bonus = stream.presentation.multi_audio_label.is_some();
    let oversize_limit = if matches!(stream.presentation.resolution, StreamResolution::P2160) {
        OVERSIZE_LIMIT_BYTES_UHD
    } else {
        OVERSIZE_LIMIT_BYTES
    };

    StreamResolutionPriority {
        viability,
        quality: stream_quality_score(flags),
        language_bonus: u8::from(has_audio_bonus),
        oversize: size_bytes > oversize_limit,
        seeders: stream.seeders.unwrap_or(0),
        size_bytes,
    }
}
