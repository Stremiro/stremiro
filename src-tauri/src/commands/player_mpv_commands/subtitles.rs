//! Download outside the mpv gate; only bounded, self-contained subtitle files enter native code.
//! The native call owns its local input through completion; epochs reject obsolete selections.

use crate::providers::fetch_policy::{build_media_http_client, follow_media_redirects};
use crate::providers::lock_or_recover;
use reqwest::{header::HeaderMap, Client, Url};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SUBTITLE_BYTES: usize = 8 * 1024 * 1024;
const CANCELLED: &str = "Subtitle selection was cancelled.";

pub(super) static SESSION: LazyLock<SubtitleSession> = LazyLock::new(SubtitleSession::new);
static CLIENT: LazyLock<reqwest::Result<Client>> =
    LazyLock::new(|| build_media_http_client(DOWNLOAD_TIMEOUT));

pub(super) struct SubtitleSession {
    epoch: watch::Sender<u64>,
    original_urls: Mutex<HashMap<String, String>>,
}

impl SubtitleSession {
    fn new() -> Self {
        Self {
            epoch: watch::channel(0).0,
            original_urls: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn cancel(&self) {
        self.epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    pub(super) fn begin(&self) -> SubtitleRequest {
        let cancelled = self.epoch.subscribe();
        let mut epoch = 0;
        self.epoch.send_modify(|current| {
            *current = current.wrapping_add(1);
            epoch = *current;
        });
        SubtitleRequest { epoch, cancelled }
    }

    pub(super) fn clear_tracks(&self) {
        lock_or_recover(&self.original_urls).clear();
    }

    pub(super) fn register(&self, url: String, input: &SubtitleInput) -> String {
        let path = input.path.to_string_lossy().into_owned();
        lock_or_recover(&self.original_urls).insert(path.clone(), url);
        path
    }

    pub(super) fn original_url(&self, path: String) -> String {
        lock_or_recover(&self.original_urls)
            .get(&path)
            .cloned()
            .unwrap_or(path)
    }

    pub(super) fn discard(&self, path: &str) {
        lock_or_recover(&self.original_urls).remove(path);
    }
}

pub(super) struct SubtitleRequest {
    epoch: u64,
    cancelled: watch::Receiver<u64>,
}

impl SubtitleRequest {
    pub(super) fn ensure_current(&self) -> Result<(), String> {
        if *self.cancelled.borrow() == self.epoch {
            Ok(())
        } else {
            Err(CANCELLED.to_string())
        }
    }

    pub(super) async fn download(
        &mut self,
        url: Url,
        headers: HeaderMap,
    ) -> Result<Vec<u8>, String> {
        let client = CLIENT
            .as_ref()
            .map_err(|_| "Could not initialize the subtitle HTTP client.".to_string())?;
        self.download_with(client, url, headers, DOWNLOAD_TIMEOUT)
            .await
    }

    async fn download_with(
        &mut self,
        client: &Client,
        url: Url,
        headers: HeaderMap,
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        if *self.cancelled.borrow_and_update() != self.epoch {
            return Err(CANCELLED.to_string());
        }
        tokio::select! {
            biased;
            _ = self.cancelled.changed() => Err(CANCELLED.to_string()),
            result = tokio::time::timeout(timeout, fetch(client, url, headers)) => {
                result.map_err(|_| "Subtitle download timed out.".to_string())?
            }
        }
    }
}

pub(super) fn validate_url(url: &str, title: &str, lang: Option<&str>) -> Result<Url, String> {
    // The URL is downloaded here, never handed to mpv, so it gets the playback URL budget.
    if url.len() > crate::commands::streaming_helpers::PLAYBACK_URL_MAX_BYTES
        || url.contains('\0')
        || [Some(title), lang]
            .into_iter()
            .flatten()
            .any(|value| value.len() > super::MPV_ARG_MAX_CHARS || value.contains('\0'))
    {
        return Err("Subtitle request contains an unsupported value.".to_string());
    }
    crate::providers::addon_resource::parse_fetchable_http_url(url)
        .ok_or_else(|| "Subtitle URL is blocked by fetch policy.".to_string())
}

pub(super) fn request_headers(fields: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut field = String::new();
    let mut escaped = false;
    let mut admitted = 0usize;
    for character in fields.chars().chain(std::iter::once(',')) {
        if escaped {
            field.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == ',' {
            if admitted < crate::providers::addons::MAX_PROXY_REQUEST_HEADERS {
                if let Some((raw_name, raw_value)) = field.split_once(':') {
                    let trimmed_name = raw_name.trim();
                    if !crate::providers::addons::is_transport_owned_header(trimmed_name) {
                        if let (Ok(name), Ok(value)) = (
                            reqwest::header::HeaderName::from_bytes(trimmed_name.as_bytes()),
                            reqwest::header::HeaderValue::from_str(raw_value.trim()),
                        ) {
                            headers.append(name, value);
                            admitted += 1;
                        }
                    }
                }
            }
            field.clear();
        } else {
            field.push(character);
        }
    }
    headers
}

async fn fetch(client: &Client, initial: Url, headers: HeaderMap) -> Result<Vec<u8>, String> {
    let response = client
        .get(initial.clone())
        .headers(headers.clone())
        .send()
        .await
        .map_err(|error| format!("Subtitle download failed: {}", error.without_url()))?;
    let (_, response) = follow_media_redirects(&initial, response, &headers, |url| client.get(url))
        .await
        .map_err(|error| format!("Subtitle download failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Subtitle download returned HTTP {}.",
            response.status()
        ));
    }
    crate::providers::read_bounded_body(response, MAX_SUBTITLE_BYTES, |_| {
        "Subtitle exceeds the 8 MiB limit.".to_string()
    })
    .await
    .map_err(crate::providers::BoundedBodyError::into_message)
}

pub(super) struct SubtitleInput {
    pub(super) path: PathBuf,
}

impl SubtitleInput {
    pub(super) fn create(bytes: &[u8]) -> Result<Self, String> {
        if bytes.is_empty() || bytes.len() > MAX_SUBTITLE_BYTES {
            return Err("The response is not a supported text subtitle.".to_string());
        }
        let extension = text_subtitle_extension(bytes)
            .ok_or_else(|| "The response is not a supported text subtitle.".to_string())?;
        let path = std::env::temp_dir().join(format!(
            "stremiro-subtitle-{}.{extension}",
            uuid::Uuid::new_v4()
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| "Could not stage the subtitle.".to_string())?;
        let input = Self { path };
        let written = file.write_all(bytes);
        drop(file);
        written.map_err(|_| "Could not write the subtitle.".to_string())?;
        Ok(input)
    }
}

impl Drop for SubtitleInput {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn contains_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn is_srv3_subtitle(text: &str) -> bool {
    let root = text
        .strip_prefix("<?xml")
        .filter(|declaration| declaration.starts_with(char::is_whitespace))
        .and_then(|declaration| declaration.split_once("?>"))
        .map_or(text, |(_, root)| root.trim_ascii_start());
    let Some((name, value)) = root
        .strip_prefix("<timedtext")
        .and_then(|attributes| attributes.split_once('>'))
        .and_then(|(attributes, _)| attributes.split_once('='))
    else {
        return false;
    };
    let value = value.trim_ascii_start();
    name.starts_with(char::is_whitespace)
        && name.trim_ascii() == "format"
        && value
            .strip_prefix("\"3\"")
            .or_else(|| value.strip_prefix("'3'"))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

fn text_subtitle_extension(bytes: &[u8]) -> Option<&'static str> {
    let prefix = &bytes[..bytes.len().min(64 * 1024)];
    let text = if prefix.starts_with(&[0xff, 0xfe]) || prefix.starts_with(&[0xfe, 0xff]) {
        let little_endian = prefix[0] == 0xff;
        let units = prefix[2..].as_chunks::<2>().0.iter().map(|pair| {
            if little_endian {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        });
        Cow::Owned(
            char::decode_utf16(units)
                .map(|result| result.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect(),
        )
    } else {
        String::from_utf8_lossy(prefix)
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let first = text.lines().next().unwrap_or_default().trim();
    let header = first.to_ascii_lowercase();
    let ttml_header = header.starts_with("<tt") || header.starts_with("<?xml");
    if ttml_header || header.starts_with("<timedtext") {
        if is_srv3_subtitle(text) {
            // subrandr reads UTF-8, and a .srv3 extension bypasses its short content probe.
            let xml = std::str::from_utf8(bytes).ok()?;
            return (!xml.contains("<!DOCTYPE") && !xml.contains("<!ENTITY")).then_some("srv3");
        }
        let bytes = text.as_bytes();
        if contains_ascii_ignore_case(bytes, b"<!doctype")
            || contains_ascii_ignore_case(bytes, b"<!entity")
        {
            return None;
        }
        return (ttml_header && contains_ascii_ignore_case(bytes, b"<tt")).then_some("srt");
    }
    let is_ass_header = |line: &str| {
        matches!(
            line,
            "[script info]" | "[v4 styles]" | "[v4+ styles]" | "[events]"
        )
    };
    let comment_prefixed_ass = first.starts_with(';')
        && text
            .lines()
            .take(16)
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with(';'))
            .is_some_and(|line| is_ass_header(&line.to_ascii_lowercase()));
    (header == "webvtt"
        || header.starts_with("webvtt ")
        || header.starts_with("webvtt\t")
        || is_ass_header(&header)
        || comment_prefixed_ass
        || matches!(header.as_str(), "[information]" | "[subtitle]")
        || header.starts_with("<sami")
        || first.starts_with('{') && first.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
        || first.starts_with('[') && first.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
        || first.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && text.lines().take(3).any(|line| line.contains("-->")))
    .then_some("srt")
}

#[cfg(test)]
mod tests;
