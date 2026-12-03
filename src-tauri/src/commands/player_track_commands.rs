//! mpv `track-list` reads batched behind one command — one IPC per burst instead of
//! ~150 invokes for a 20-track file. The staged wrapper crashes on a populated
//! `track-list` node, so fields are read individually.

use crate::operational_log::{field, log_warn};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{hash_map::Entry, HashMap};
use tauri::{command, AppHandle, Window};
use tauri_plugin_libmpv::MpvExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PlayerTrackType {
    // Audio/sub first so the pickers render in selection order; video last.
    Audio = 0,
    Sub = 1,
    Video = 2,
}

fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        let needle_bytes = needle.as_bytes();
        return needle_bytes.is_empty()
            || haystack
                .as_bytes()
                .windows(needle_bytes.len())
                .any(|window| window.eq_ignore_ascii_case(needle_bytes));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// One `track-list` row, already normalized: `selected` comes from
/// `current-tracks/{type}/id` (authoritative — the per-track flag is never read).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlayerTrack {
    id: i64,
    r#type: PlayerTrackType,
    display_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel_count: Option<i64>,
    selected: bool,
    default_track: bool,
    forced: bool,
    hearing_impaired: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    commentary: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    original: bool,
    external: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_filename: Option<String>,
}

/// Fresh `current-tracks/{type}/id` values the caller observed via property events —
/// passing them skips two property reads per refresh. All-or-nothing: a `None`
/// field means "no track of this type selected", NOT "not observed" — a caller with
/// only one side must omit the whole struct or the other type reports unselected.
#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct ObservedTrackIds {
    audio: Option<i64>,
    sub: Option<i64>,
}

pub(crate) fn mpv_property(
    app: &AppHandle,
    window_label: &str,
    name: impl Into<Vec<u8>> + AsRef<str>,
    format: &str,
) -> Option<serde_json::Value> {
    app.mpv().get_property(name, format, window_label).ok()
}

fn property_i64(value: Option<serde_json::Value>) -> Option<i64> {
    value.and_then(|value| value.as_i64())
}

pub(crate) fn property_flag(value: Option<serde_json::Value>) -> bool {
    // mpv flag responses arrive as bool or 0/1 depending on the wrapper.
    match value {
        Some(serde_json::Value::Bool(flag)) => flag,
        Some(serde_json::Value::Number(number)) => number.as_i64() == Some(1),
        _ => false,
    }
}

fn property_non_blank(value: Option<serde_json::Value>) -> Option<String> {
    let serde_json::Value::String(value) = value? else {
        return None;
    };
    super::normalize_non_empty(&value)
}

fn normalize_track_codec(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "eac3" => "EAC3",
        "ac3" => "AC3",
        "truehd" => "TrueHD",
        "dts" => "DTS",
        "aac" => "AAC",
        "opus" => "Opus",
        "flac" => "FLAC",
        "vorbis" => "Vorbis",
        "mp3" => "MP3",
        "mp2" => "MP2",
        "alac" => "ALAC",
        "pcm_s16le" | "pcm_s24le" | "pcm_s32le" | "pcm_f32le" | "pcm_bluray" => "PCM",
        "subrip" | "srt" => "SRT",
        "ass" | "ssa" => "ASS",
        "hdmv_pgs_subtitle" | "pgssub" => "PGS",
        "webvtt" | "vtt" => "VTT",
        "dvd_subtitle" | "vobsub" => "VobSub",
        "mov_text" => "TX3G",
        "srv3" => "SRV3",
        "dvb_subtitle" => "DVB",
        "hdmv_text_subtitle" => "Text",
        "eia_608" | "eia_708" => "CC",
        _ => return Some(trimmed.to_ascii_uppercase()),
    };
    Some(normalized.to_string())
}

/// Merge duplicate `type:id` rows: later strings win and flags OR together.
fn merge_track_variants(existing: &mut PlayerTrack, next: PlayerTrack) {
    existing.title = next.title.or_else(|| existing.title.take());
    existing.lang = next.lang.or_else(|| existing.lang.take());
    existing.codec = next.codec.or_else(|| existing.codec.take());
    existing.channel_count = next.channel_count.or(existing.channel_count);
    existing.selected |= next.selected;
    existing.default_track |= next.default_track;
    existing.forced |= next.forced;
    existing.hearing_impaired |= next.hearing_impaired;
    existing.commentary |= next.commentary;
    existing.original |= next.original;
    existing.external |= next.external;
    existing.external_filename = next
        .external_filename
        .or_else(|| existing.external_filename.take());
}

fn read_track_list(
    app: &AppHandle,
    window_label: &str,
    observed_ids: Option<ObservedTrackIds>,
) -> Result<Vec<PlayerTrack>, String> {
    let count = app
        .mpv()
        .get_property("track-list/count", "int64", window_label)
        .map_err(|error| format!("mpv track-count read failed: {error}"))?;
    let Some(count) = count.as_i64().filter(|count| *count > 0) else {
        return Ok(Vec::new());
    };

    let selected = observed_ids.unwrap_or_else(|| ObservedTrackIds {
        audio: property_i64(mpv_property(
            app,
            window_label,
            "current-tracks/audio/id",
            "int64",
        )),
        sub: property_i64(mpv_property(
            app,
            window_label,
            "current-tracks/sub/id",
            "int64",
        )),
    });

    // `count` is mpv's own track count — duplicates only merge, never exceed it.
    // Clamp both the reservation and scan loop so a bogus count can't stall `MPV_OP_GATE`.
    const MAX_TRACK_LIST_COUNT: i64 = 1_024;
    if count > MAX_TRACK_LIST_COUNT {
        log_warn(
            "player-tracks",
            "read-track-list",
            "truncated",
            &[
                field("reported", count),
                field("limit", MAX_TRACK_LIST_COUNT),
            ],
        );
    }
    let bounded_count = count.min(MAX_TRACK_LIST_COUNT);
    let capacity = bounded_count as usize;
    let mut tracks: Vec<PlayerTrack> = Vec::with_capacity(capacity);
    let mut index_by_key: HashMap<(u8, i64), usize> = HashMap::with_capacity(capacity);

    for index in 0..bounded_count {
        let read = |name: &str, format: &str| {
            mpv_property(
                app,
                window_label,
                format!("track-list/{index}/{name}"),
                format,
            )
        };
        let Some(id) = property_i64(read("id", "int64")) else {
            continue;
        };
        let track_type_value = read("type", "string");
        let track_type = match track_type_value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
        {
            Some("audio") => PlayerTrackType::Audio,
            Some("sub") => PlayerTrackType::Sub,
            Some("video") => PlayerTrackType::Video,
            _ => continue,
        };
        let external = property_flag(read("external", "flag"));

        let mut track = PlayerTrack {
            id,
            r#type: track_type,
            display_label: String::new(),
            lang: None,
            title: None,
            codec: None,
            channel_count: None,
            selected: false,
            default_track: false,
            forced: false,
            hearing_impaired: false,
            commentary: false,
            original: false,
            external,
            external_filename: None,
        };
        if track_type != PlayerTrackType::Video {
            track.selected = match track_type {
                PlayerTrackType::Audio => selected.audio,
                PlayerTrackType::Sub => selected.sub,
                PlayerTrackType::Video => None,
            } == Some(id);
            track.lang = property_non_blank(read("lang", "string"));
            track.title = property_non_blank(read("title", "string"));
            track.codec = property_non_blank(read("codec", "string"))
                .and_then(|value| normalize_track_codec(&value));
            if track_type == PlayerTrackType::Audio {
                track.channel_count =
                    property_i64(read("demux-channel-count", "int64")).filter(|count| *count > 0);
            }
            track.default_track = property_flag(read("default", "flag"));
            track.forced = property_flag(read("forced", "flag"));
            track.hearing_impaired = property_flag(read("hearing-impaired", "flag"));
            track.commentary = property_flag(read("commentary", "flag"));
            track.original = property_flag(read("original", "flag"));
            if external {
                track.external_filename = property_non_blank(read("external-filename", "string"))
                    .map(super::player_mpv_commands::subtitle_original_url);
            }
        }

        match index_by_key.entry((track_type as u8, id)) {
            Entry::Occupied(existing) => merge_track_variants(&mut tracks[*existing.get()], track),
            Entry::Vacant(entry) => {
                entry.insert(tracks.len());
                tracks.push(track);
            }
        }
    }

    tracks.sort_unstable_by_key(|track| (track.r#type as u8, track.id));
    for track in &mut tracks {
        // Both come from `property_non_blank`, so they are never empty.
        let lang = track.lang.as_deref().map(str::to_uppercase);
        let title = track.title.as_deref();
        let mut label = match (title, lang) {
            (Some(title), Some(lang)) if !contains_case_insensitive(title, &lang) => {
                format!("{lang} · {title}")
            }
            (Some(title), _) => title.to_string(),
            (None, Some(lang)) => lang,
            (None, None) => format!("Track {}", track.id),
        };
        if track.forced {
            label.push_str(" · Forced");
        }
        if track.hearing_impaired {
            label.push_str(" · SDH");
        }
        if track.commentary && !contains_case_insensitive(&label, "commentary") {
            label.push_str(" · Commentary");
        }
        track.display_label = label;
    }
    if tracks.len() > 1 {
        let mut label_counts: HashMap<(u8, &str), usize> = HashMap::with_capacity(tracks.len());
        for track in &tracks {
            *label_counts
                .entry((track.r#type as u8, track.display_label.as_str()))
                .or_insert(0) += 1;
        }
        let duplicates: Vec<usize> = tracks
            .iter()
            .enumerate()
            .filter_map(|(idx, track)| {
                (label_counts[&(track.r#type as u8, track.display_label.as_str())] > 1)
                    .then_some(idx)
            })
            .collect();
        drop(label_counts);
        for idx in duplicates {
            use std::fmt::Write as _;

            let id = tracks[idx].id;
            let _ = write!(tracks[idx].display_label, " #{id}");
        }
    }
    Ok(tracks)
}

#[command]
pub async fn read_player_track_list(
    app: AppHandle,
    window: Window,
    observed_ids: Option<ObservedTrackIds>,
) -> Result<Vec<PlayerTrack>, String> {
    super::player_mpv_commands::run_mpv_op("track-list read", move || {
        read_track_list(&app, window.label(), observed_ids)
    })
    .await
}

fn track_change_command(kind: &str, target: &Value) -> Result<(&'static str, Vec<Value>), String> {
    let property = match kind {
        "audio" => "aid",
        "sub" => "sid",
        _ => return Err("Unsupported track type.".to_string()),
    };
    match target {
        Value::String(action) if action == "cycle" => Ok((
            "cycle",
            vec![Value::from(if kind == "sub" { "sub" } else { property })],
        )),
        Value::String(action) if action == "no" && kind == "sub" => {
            Ok(("set", vec![Value::from(property), target.clone()]))
        }
        Value::Number(id) if id.as_i64().is_some_and(|id| id > 0) => {
            Ok(("set", vec![Value::from(property), target.clone()]))
        }
        _ => Err("Unsupported track selection.".to_string()),
    }
}

fn track_selection_matches(tracks: &[PlayerTrack], kind: &str, target: &Value) -> bool {
    let kind = if kind == "audio" {
        PlayerTrackType::Audio
    } else {
        PlayerTrackType::Sub
    };
    let selected = tracks
        .iter()
        .find(|track| track.r#type == kind && track.selected);
    match target {
        Value::String(action) if action == "cycle" => true,
        Value::String(action) if action == "no" => selected.is_none(),
        _ => selected.is_some_and(|track| Some(track.id) == target.as_i64()),
    }
}

#[command]
pub async fn player_mpv_change_track(
    app: AppHandle,
    window: Window,
    kind: String,
    target: Value,
) -> Result<Vec<PlayerTrack>, String> {
    let (command, args) = track_change_command(&kind, &target)?;
    if kind == "sub" {
        super::player_mpv_commands::cancel_subtitle_selection();
    }
    super::player_mpv_commands::run_mpv_op("track change", move || {
        app.mpv()
            .command(command, &args, window.label())
            .map_err(|_| "The player could not switch track.".to_string())?;
        let tracks = read_track_list(&app, window.label(), None)?;
        if !track_selection_matches(&tracks, &kind, &target) {
            return Err("The player did not select the requested track.".to_string());
        }
        Ok(tracks)
    })
    .await
}

pub(super) fn read_added_subtitle(
    app: &AppHandle,
    label: &str,
    url: &str,
) -> Result<Vec<PlayerTrack>, String> {
    let tracks = read_track_list(app, label, None)?;
    if tracks.iter().any(|track| {
        track.r#type == PlayerTrackType::Sub
            && track.selected
            && track.external_filename.as_deref() == Some(url)
    }) {
        Ok(tracks)
    } else {
        Err("The player did not select the downloaded subtitle.".to_string())
    }
}

#[cfg(test)]
mod tests;
