//! Allowlisted mpv commands, properties, and startup options for the player webview.

use super::config_store::{
    normalize_audio_delay, normalize_subtitle_delay, normalize_subtitle_pos,
    normalize_subtitle_scale, SubtitleColor, SubtitleEdge, SubtitleFont, PLAYER_SPEED_MAX,
    PLAYER_SPEED_MIN, PLAYER_VOLUME_MAX,
};
use super::history_helpers::is_near_completion_watch_progress;
use super::language::build_mpv_language_selection_options;
use super::player_track_commands::{mpv_property, property_flag};
use super::streaming_helpers::parse_playback_url;
use crate::providers::fetch_policy::same_origin_for_proxy_headers;
use crate::providers::lock_or_recover;
use reqwest::{header::HeaderMap, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{command, AppHandle, Manager, Window};
use tauri_plugin_libmpv::{Error as MpvError, MpvConfig, MpvExt, VideoMarginRatio};

mod media_proxy;
mod subtitles;

/// Properties writable via the property-batch command.
const MPV_SETTABLE_PROPERTIES: &[&str] = &[
    "pause",
    "volume",
    "mute",
    "speed",
    "sub-delay",
    "sub-pos",
    "sub-scale",
    "sub-visibility",
];

const MPV_ARG_MAX_CHARS: usize = 4096;

static MPV_OP_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MPV_MUTE_EPOCH: AtomicU64 = AtomicU64::new(0);
static MPV_WARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn ensure_mpv_shader_cache_dir(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_cache_dir()
        .ok()
        .map(|dir| dir.join("mpv-shaders"))
        .filter(|dir| std::fs::create_dir_all(dir).is_ok())
}

/// Loads the native DLL pair while stream lookup waits on network I/O.
pub(crate) fn warm_mpv_in_background(app: &AppHandle) {
    if MPV_WARMED.swap(true, Ordering::Relaxed) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if app.mpv().warm_libraries().is_err() {
            MPV_WARMED.store(false, Ordering::Relaxed);
        }
    });
}

fn next_mute_write_epoch() -> u64 {
    MPV_MUTE_EPOCH
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1)
}

fn mute_write_is_current(epoch: Option<u64>) -> bool {
    epoch.is_none_or(|epoch| MPV_MUTE_EPOCH.load(Ordering::SeqCst) == epoch)
}

fn is_unmute_value(value: &Value) -> bool {
    value.as_bool() == Some(false) || value.as_str() == Some("no")
}

struct ActiveStream {
    source: Url,
    proxy_url: Url,
    headers: HeaderMap,
}

/// Headers are committed with the active load, and forwarded only to same-origin subtitles.
static MPV_STREAM_HEADERS: Mutex<Option<ActiveStream>> = Mutex::new(None);

fn subtitle_headers(stream: &ActiveStream, path: &str, subtitle: &Url) -> HeaderMap {
    if same_origin_for_proxy_headers(&stream.source, subtitle)
        && Url::parse(path).is_ok_and(|path| path == stream.proxy_url)
    {
        stream.headers.clone()
    } else {
        HeaderMap::new()
    }
}

pub(crate) async fn run_mpv_op<T, F>(label: &'static str, operation: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + super::BLOCKING_OP_TIMEOUT;
    let permit = tokio::time::timeout_at(deadline, MPV_OP_GATE.lock())
        .await
        .map_err(|_| format!("mpv {label} timed out."))?;
    super::run_blocking_until(deadline, move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|error| match error {
        super::BlockingWorkerError::TimedOut => format!("mpv {label} timed out."),
        super::BlockingWorkerError::Join(error) => format!("mpv {label} failed: {error}"),
    })?
}

fn validate_video_margins(ratio: &VideoMarginRatio) -> Result<(), String> {
    if [ratio.left, ratio.right, ratio.top, ratio.bottom]
        .into_iter()
        .flatten()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
    {
        return Err("mpv video margins must be finite ratios between 0 and 1".to_string());
    }
    Ok(())
}

#[command]
pub async fn player_mpv_destroy(app: AppHandle, window: Window) -> Result<(), String> {
    subtitles::SESSION.cancel();
    run_mpv_op("destroy", move || {
        subtitles::SESSION.cancel();
        media_proxy::clear_global_session();
        let result = app
            .mpv()
            .destroy(window.label())
            .map_err(|error| format!("mpv destroy failed: {error}"));
        *lock_or_recover(&MPV_STREAM_HEADERS) = None;
        if result.is_ok() {
            subtitles::SESSION.clear_tracks();
        }
        result
    })
    .await
}

#[command]
pub async fn player_mpv_set_video_margin_ratio(
    app: AppHandle,
    window: Window,
    ratio: VideoMarginRatio,
) -> Result<(), String> {
    validate_video_margins(&ratio)?;
    run_mpv_op("video margins", move || {
        app.mpv()
            .set_video_margin_ratio(ratio, window.label())
            .map_err(|error| format!("mpv video margins failed: {error}"))
    })
    .await
}

// The wrapper can hang on options the bundled mpv does not recognize.
fn build_player_mpv_config(
    initial_volume: f64,
    initial_muted: bool,
    start_paused: bool,
    preferred_audio_language: Option<&str>,
    preferred_subtitle_language: Option<&str>,
    shader_cache_dir: Option<&Path>,
) -> MpvConfig {
    let mut config = MpvConfig {
        initial_options: [
            ("vo", "gpu-next"),
            ("hwdec", "auto-safe"),
            ("gpu-api", "d3d11"),
            ("gpu-context", "d3d11"),
            ("force-window", "yes"),
            ("keep-open", "yes"),
            ("osc", "no"),
            ("osd-level", "0"),
            ("input-default-bindings", "no"),
            ("input-builtin-bindings", "no"),
            ("input-builtin-drag-and-drop", "no"),
            ("load-scripts", "no"),
            ("load-stats-overlay", "no"),
            ("load-console", "no"),
            ("load-commands", "no"),
            ("load-select", "no"),
            ("load-positioning", "no"),
            ("load-context-menu", "no"),
            ("load-auto-profiles", "no"),
            ("resume-playback", "no"),
            ("save-position-on-quit", "no"),
            ("ytdl", "no"),
            ("tls-verify", "yes"),
            ("msg-level", "all=warn"),
            ("cache", "auto"),
            ("demuxer-max-bytes", "96MiB"),
            ("demuxer-max-back-bytes", "24MiB"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), Value::String(value.to_string())))
        .collect(),
        // Per-frame position/cache events stay off; the lifecycle polls them.
        observed_properties: [
            ("pause", "flag"),
            ("duration", "double"),
            ("volume", "double"),
            ("mute", "flag"),
            ("eof-reached", "flag"),
            ("idle-active", "flag"),
            ("speed", "double"),
            ("core-idle", "flag"),
            ("paused-for-cache", "flag"),
            ("current-tracks/audio/id", "int64"),
            ("current-tracks/sub/id", "int64"),
        ]
        .into_iter()
        .map(|(name, format)| (name.to_string(), format.to_string()))
        .collect(),
    };
    config.initial_options.extend(
        mpv_start_properties(initial_volume, initial_muted, start_paused)
            .map(|(name, value)| (name.to_string(), value)),
    );
    // `config=no` disables mpv's default cache path, so shaders need an explicit one.
    if let Some(dir) = shader_cache_dir.and_then(Path::to_str) {
        config.initial_options.insert(
            "gpu-shader-cache-dir".to_string(),
            Value::String(dir.to_string()),
        );
    }
    config.initial_options.extend(
        build_mpv_language_selection_options(preferred_audio_language, preferred_subtitle_language)
            .into_iter()
            .map(|(key, value)| (key.to_string(), Value::String(value))),
    );
    config
}

fn mpv_start_properties(
    initial_volume: f64,
    initial_muted: bool,
    start_paused: bool,
) -> [(&'static str, Value); 3] {
    let initial_volume = if initial_volume.is_finite() {
        initial_volume.clamp(0.0, 100.0)
    } else {
        100.0
    };
    [
        ("volume", Value::from(initial_volume.to_string())),
        (
            "mute",
            Value::from(if initial_muted { "yes" } else { "no" }),
        ),
        (
            "pause",
            Value::from(if start_paused { "yes" } else { "no" }),
        ),
    ]
}

fn build_reused_mpv_reset_properties(
    initial_volume: f64,
    initial_muted: bool,
    start_paused: bool,
    preferred_audio_language: Option<&str>,
    preferred_subtitle_language: Option<&str>,
) -> Vec<(String, Value)> {
    let mut language_options =
        build_mpv_language_selection_options(preferred_audio_language, preferred_subtitle_language);
    mpv_start_properties(initial_volume, initial_muted, start_paused)
        .into_iter()
        .chain([
            ("speed", Value::from(1.0)),
            ("sub-delay", Value::from(0.0)),
            ("sub-pos", Value::from(100.0)),
            ("sub-scale", Value::from(1.0)),
            ("sub-visibility", Value::from("yes")),
            ("audio-delay", Value::from(0.0)),
            ("af", Value::from("")),
            ("track-auto-selection", Value::from("yes")),
            ("aid", Value::from("auto")),
            ("alang", Value::from("")),
            ("sid", Value::from("auto")),
            ("slang", Value::from("")),
            ("subs-fallback", Value::from("default")),
        ])
        .map(|(name, value)| {
            (
                name.to_string(),
                language_options.remove(name).map_or(value, Value::String),
            )
        })
        .collect()
}

fn is_scalar_arg(value: &Value) -> bool {
    match value {
        Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => text.len() <= MPV_ARG_MAX_CHARS,
        _ => false,
    }
}

fn is_mpv_property_value(name: &str, value: &Value) -> bool {
    if matches!(name, "volume" | "speed") {
        let number = match value {
            Value::Number(number) => number.as_f64(),
            Value::String(text) if text.len() <= MPV_ARG_MAX_CHARS => text.parse::<f64>().ok(),
            _ => None,
        };
        return number.is_some_and(|number| {
            number.is_finite()
                && if name == "volume" {
                    (0.0..=f64::from(PLAYER_VOLUME_MAX)).contains(&number)
                } else {
                    (PLAYER_SPEED_MIN..=PLAYER_SPEED_MAX).contains(&number)
                }
        });
    }
    is_scalar_arg(value)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum PlayerMpvCommand {
    TogglePause {},
    Stop {},
    Seek {
        seconds: f64,
    },
    Load {
        url: String,
        headers: Option<String>,
    },
}

fn validate_stream_load(url: &str, headers: &str) -> Result<Url, String> {
    // mpv escaping can double the bounded addon header blob's byte length.
    if headers.len() > 2 * crate::providers::addons::MAX_PROXY_HEADERS_BYTES
        || headers.contains(['\r', '\n', '\0'])
    {
        return Err("mpv received unsupported stream headers".to_string());
    }
    parse_playback_url(url).ok_or_else(|| "mpv requires an http(s) stream URL".to_string())
}

#[command]
pub(crate) async fn player_mpv_command(
    app: AppHandle,
    window: Window,
    command: PlayerMpvCommand,
) -> Result<(), String> {
    let (name, args) = match command {
        PlayerMpvCommand::TogglePause {} => ("cycle", vec![Value::from("pause")]),
        PlayerMpvCommand::Stop {} => {
            subtitles::SESSION.cancel();
            return run_mpv_op("stop", move || {
                subtitles::SESSION.cancel();
                media_proxy::clear_global_session();
                *lock_or_recover(&MPV_STREAM_HEADERS) = None;
                subtitles::SESSION.clear_tracks();
                match app.mpv().command("stop", &[], window.label()) {
                    Ok(()) | Err(MpvError::InstanceNotFound(_)) => Ok(()),
                    Err(error) => Err(format!("mpv command 'stop' failed: {error}")),
                }
            })
            .await;
        }
        PlayerMpvCommand::Seek { seconds } if seconds.is_finite() && seconds >= 0.0 => {
            ("seek", vec![Value::from(seconds), Value::from("absolute")])
        }
        PlayerMpvCommand::Seek { .. } => return Err("Invalid mpv seek position".to_string()),
        PlayerMpvCommand::Load { url, headers } => {
            let headers = headers.unwrap_or_default();
            let source = validate_stream_load(&url, &headers)?;
            let proxy = media_proxy::global_proxy().await?;
            proxy.reject_self_target(&source)?;
            subtitles::SESSION.cancel();
            return run_mpv_op("loadfile", move || {
                // Fence subtitle requests issued while this load waited for the gate.
                subtitles::SESSION.cancel();
                *lock_or_recover(&MPV_STREAM_HEADERS) = None;
                proxy.clear_session();
                let label = window.label();
                // Keep addon headers in the Rust loopback proxy; mpv never holds credentials.
                set_native_mpv_property(&app, label, "http-header-fields", &Value::from(""))?;
                let request_headers = subtitles::request_headers(&headers);
                let proxy_url = proxy.open_session(source.clone(), request_headers.clone());
                let load_result = app
                    .mpv()
                    .command(
                        "loadfile",
                        &[Value::from(proxy_url.as_str()), Value::from("replace")],
                        label,
                    )
                    .map_err(|error| format!("mpv command 'loadfile' failed: {error}"));
                if let Err(error) = load_result {
                    proxy.clear_session();
                    return Err(error);
                }
                subtitles::SESSION.clear_tracks();
                *lock_or_recover(&MPV_STREAM_HEADERS) = Some(ActiveStream {
                    source,
                    proxy_url,
                    headers: request_headers,
                });
                Ok(())
            })
            .await;
        }
    };
    run_mpv_op("command", move || {
        app.mpv()
            .command(name, &args, window.label())
            .map_err(|error| format!("mpv command '{name}' failed: {error}"))
    })
    .await
}

pub(super) fn subtitle_original_url(path: String) -> String {
    subtitles::SESSION.original_url(path)
}

pub(super) fn cancel_subtitle_selection() {
    subtitles::SESSION.cancel();
}

#[command]
pub async fn player_mpv_add_subtitle(
    app: AppHandle,
    window: Window,
    url: String,
    title: String,
    lang: Option<String>,
) -> Result<Vec<super::player_track_commands::PlayerTrack>, String> {
    let parsed = subtitles::validate_url(&url, &title, lang.as_deref())?;
    let mut request = subtitles::SESSION.begin();
    let context_app = app.clone();
    let label = window.label().to_string();
    let context_label = label.clone();
    let subtitle_url = parsed.clone();
    let (path, headers) = run_mpv_op("subtitle context", move || {
        let path = mpv_property(&context_app, &context_label, "path", "string")
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|path| !path.is_empty())
            .ok_or_else(|| "No active playback for subtitle selection.".to_string())?;
        let headers = lock_or_recover(&MPV_STREAM_HEADERS)
            .as_ref()
            .map(|stream| subtitle_headers(stream, &path, &subtitle_url))
            .unwrap_or_default();
        Ok((path, headers))
    })
    .await?;
    let bytes = request.download(parsed, headers).await?;
    let input =
        tauri::async_runtime::spawn_blocking(move || subtitles::SubtitleInput::create(&bytes))
            .await
            .map_err(|_| "Could not stage the subtitle.".to_string())??;
    run_mpv_op("subtitle add", move || {
        request.ensure_current()?;
        let mpv = app.mpv();
        if !mpv_property(&app, &label, "path", "string")
            .is_some_and(|current| current.as_str() == Some(path.as_str()))
        {
            return Err("Playback changed during subtitle download.".to_string());
        }
        let local_path = subtitles::SESSION.register(url.clone(), &input);
        let mut args = vec![
            Value::from(local_path.clone()),
            Value::from("select"),
            Value::from(title),
        ];
        if let Some(lang) = lang
            .as_deref()
            .map(str::trim)
            .filter(|lang| !lang.is_empty())
        {
            args.push(Value::from(lang));
        }
        if mpv.command("sub-add", &args, &label).is_err() {
            subtitles::SESSION.discard(&local_path);
            return Err("The player could not load the subtitle.".to_string());
        }
        request.ensure_current()?;
        super::player_track_commands::read_added_subtitle(&app, &label, &url)
    })
    .await
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvSetError {
    message: String,
    subtitle_properties: Vec<(String, Value)>,
}

fn normalize_mpv_subtitle_property(name: &str, value: &mut Value) -> bool {
    let normalize = match name {
        "sub-delay" => normalize_subtitle_delay,
        "sub-pos" => normalize_subtitle_pos,
        "sub-scale" => normalize_subtitle_scale,
        _ => return false,
    };
    let number = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()));
    *value = Value::from(normalize(number));
    true
}

fn normalize_mpv_subtitle_properties(properties: &mut [(String, Value)]) -> Vec<(String, Value)> {
    let mut normalized = Vec::new();
    for (name, value) in properties {
        if normalize_mpv_subtitle_property(name, value) {
            normalized.push((name.clone(), value.clone()));
        }
    }
    normalized
}

fn validate_mpv_properties(properties: &[(String, Value)]) -> Result<(), String> {
    if properties.len() > MPV_SETTABLE_PROPERTIES.len() {
        return Err("mpv property batch is too large".to_string());
    }
    for (name, value) in properties {
        if !MPV_SETTABLE_PROPERTIES.contains(&name.as_str()) {
            return Err(format!("mpv property '{name}' is not writable"));
        }
        if !is_mpv_property_value(name, value) {
            return Err(format!(
                "mpv property '{name}' received an unsupported value"
            ));
        }
    }
    Ok(())
}

fn apply_mpv_properties(
    properties: &[(String, Value)],
    mute_epoch: Option<u64>,
    mut set_property: impl FnMut(&str, &Value) -> Result<(), String>,
) -> Result<(), String> {
    let mut first_error = None;
    let mut volume_failed = false;
    for (name, value) in properties {
        // Failed volume or a newer mute must not expose an obsolete, possibly louder volume.
        if name == "mute"
            && is_unmute_value(value)
            && (volume_failed || !mute_write_is_current(mute_epoch))
        {
            continue;
        }
        let result = set_property(name, value);
        volume_failed |= name == "volume" && result.is_err();
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn set_native_mpv_property(
    app: &AppHandle,
    window_label: &str,
    name: &str,
    value: &Value,
) -> Result<(), String> {
    app.mpv()
        .set_property(name, value, window_label)
        .or_else(|_| {
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            app.mpv().command(
                "set",
                &[Value::String(name.to_string()), Value::String(text)],
                window_label,
            )
        })
        .map_err(|error| format!("mpv set '{name}' failed: {error}"))
}

fn mpv_audio_properties(
    audio_delay: Option<f64>,
    night_mode: Option<bool>,
) -> Vec<(String, Value)> {
    let mut properties = Vec::with_capacity(2);
    if let Some(delay) = audio_delay {
        properties.push((
            "audio-delay".to_string(),
            Value::from(normalize_audio_delay(Some(delay))),
        ));
    }
    if let Some(enabled) = night_mode {
        // The filter graph is a fixed app preset.
        let filter = if enabled {
            "lavfi=[dynaudnorm=f=250:g=15:p=0.9:m=4]"
        } else {
            ""
        };
        properties.push(("af".to_string(), Value::from(filter)));
    }
    properties
}

fn set_native_property_batch(
    app: &AppHandle,
    window_label: &str,
    properties: &[(String, Value)],
) -> Result<(), String> {
    apply_mpv_properties(properties, None, |name, value| {
        set_native_mpv_property(app, window_label, name, value)
    })
}

#[command]
pub async fn player_mpv_set_audio_settings(
    app: AppHandle,
    window: Window,
    audio_delay: Option<f64>,
    night_mode: Option<bool>,
) -> Result<(), String> {
    let properties = mpv_audio_properties(audio_delay, night_mode);
    run_mpv_op("audio settings", move || {
        set_native_property_batch(&app, window.label(), &properties)
    })
    .await
}

fn mpv_subtitle_appearance_properties(
    font: SubtitleFont,
    color: SubtitleColor,
    edge: SubtitleEdge,
    bold: bool,
    italic: bool,
) -> Vec<(String, Value)> {
    let font = match font {
        SubtitleFont::Default => "sans-serif",
        SubtitleFont::Modern => "Segoe UI Variable Text",
        SubtitleFont::Grotesk => "Segoe UI Variable Display",
        SubtitleFont::Humanist => "Corbel",
        SubtitleFont::Classic => "Trebuchet MS",
        SubtitleFont::Screen => "Franklin Gothic Medium",
        SubtitleFont::Serif => "Cambria",
        SubtitleFont::Book => "Palatino Linotype",
        SubtitleFont::Rounded => "Candara",
        SubtitleFont::Mono => "Cascadia Mono",
    };
    let color = match color {
        SubtitleColor::White => "#FFFFFFFF",
        SubtitleColor::Ivory => "#FFFFF4D6",
        SubtitleColor::Lavender => "#FFE3D5FF",
        SubtitleColor::Mint => "#FFC4F0D9",
        SubtitleColor::Amber => "#FFFFD89B",
        SubtitleColor::Gray => "#FFD4D4D4",
        SubtitleColor::Yellow => "#FFFFE000",
        SubtitleColor::Cyan => "#FF00E5FF",
        SubtitleColor::Green => "#FF66FF66",
        SubtitleColor::Red => "#FFFF5147",
        SubtitleColor::Orange => "#FFFFA14D",
        SubtitleColor::Blue => "#FF57A8FF",
        SubtitleColor::Pink => "#FFFF7AC6",
    };
    // In mpv 0.42, `sub-back-color` is both the shadow and the
    // background-box color, and `sub-shadow-offset` doubles as the box margin.
    // Outline restores the stock `config=no` values.
    let (border_style, outline_size, shadow_offset, back_color) = match edge {
        SubtitleEdge::Outline => ("outline-and-shadow", 1.65, 0.0, "#AF000000"),
        SubtitleEdge::None => ("outline-and-shadow", 0.0, 0.0, "#AF000000"),
        SubtitleEdge::Thick => ("outline-and-shadow", 3.0, 0.0, "#AF000000"),
        SubtitleEdge::Shadow => ("outline-and-shadow", 0.6, 2.5, "#E6000000"),
        SubtitleEdge::Box => ("background-box", 0.0, 4.0, "#B3000000"),
    };
    let yes_no = |enabled: bool| if enabled { "yes" } else { "no" };
    // `scale` keeps ASS styling while plain-text subtitles take these values.
    [
        ("sub-ass-override", Value::from("scale")),
        ("sub-font", Value::from(font)),
        ("sub-color", Value::from(color)),
        ("sub-bold", Value::from(yes_no(bold))),
        ("sub-italic", Value::from(yes_no(italic))),
        ("sub-border-style", Value::from(border_style)),
        ("sub-outline-size", Value::from(outline_size)),
        ("sub-shadow-offset", Value::from(shadow_offset)),
        ("sub-back-color", Value::from(back_color)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect()
}

#[command]
pub async fn player_mpv_set_subtitle_appearance(
    app: AppHandle,
    window: Window,
    font: SubtitleFont,
    color: SubtitleColor,
    edge: SubtitleEdge,
    bold: bool,
    italic: bool,
) -> Result<(), String> {
    let properties = mpv_subtitle_appearance_properties(font, color, edge, bold, italic);
    run_mpv_op("subtitle appearance", move || {
        set_native_property_batch(&app, window.label(), &properties)
    })
    .await
}

#[command]
pub async fn player_mpv_set_properties(
    app: AppHandle,
    window: Window,
    mut properties: Vec<(String, Value)>,
) -> Result<Vec<(String, Value)>, MpvSetError> {
    validate_mpv_properties(&properties).map_err(|message| MpvSetError {
        message,
        subtitle_properties: Vec::new(),
    })?;
    let subtitle_properties = normalize_mpv_subtitle_properties(&mut properties);
    let mute_epoch = properties
        .iter()
        .any(|(name, _)| name == "mute")
        .then(next_mute_write_epoch);
    let result = run_mpv_op("set", move || {
        apply_mpv_properties(&properties, mute_epoch, |name, value| {
            set_native_mpv_property(&app, window.label(), name, value)
        })
    })
    .await;
    match result {
        Ok(()) => Ok(subtitle_properties),
        Err(message) => Err(MpvSetError {
            message,
            subtitle_properties,
        }),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackPositionProbe {
    time_pos: Option<f64>,
    buffered_ahead: Option<f64>,
    near_completion: bool,
    next_episode_prefetch_due: bool,
    seek_failure_window_secs: Option<f64>,
    premature_eof: bool,
    eof_reached: bool,
}

fn read_playback_position(
    duration_secs: f64,
    seek_target_secs: Option<f64>,
    check_eof: bool,
    get_property: impl Fn(&str, &str) -> Option<Value>,
) -> PlaybackPositionProbe {
    let mut time_pos = get_property("time-pos", "double").and_then(|value| value.as_f64());
    // Property reads can straddle a seek; only a settled, idle core can confirm terminal EOF.
    let native_eof = (check_eof || seek_target_secs.is_some())
        && property_flag(get_property("eof-reached", "flag"));
    let eof_reached = native_eof
        && check_eof
        && !property_flag(get_property("seeking", "flag"))
        && property_flag(get_property("core-idle", "flag"));
    if native_eof && !eof_reached {
        time_pos = None;
    }
    let premature_eof = eof_reached
        && duration_secs.is_finite()
        && duration_secs > 0.0
        && time_pos.is_some_and(|position| {
            position.is_finite() && position >= 0.0 && position < duration_secs - 2.0
        });
    // A failed HTTP range seek can report EOF at duration even when the requested target was mid-file.
    let seek_failure_window_secs = seek_target_secs
        .filter(|target| {
            eof_reached
                && duration_secs.is_finite()
                && target.is_finite()
                && *target >= 0.0
                && *target < duration_secs - 2.0
                && time_pos.is_some_and(|position| position >= duration_secs - 2.0)
        })
        .map(|target| (duration_secs - target - 2.0) / PLAYER_SPEED_MAX);
    PlaybackPositionProbe {
        eof_reached,
        premature_eof,
        seek_failure_window_secs,
        time_pos,
        buffered_ahead: get_property("demuxer-cache-duration", "double")
            .and_then(|value| value.as_f64()),
        near_completion: !premature_eof
            && time_pos
                .is_some_and(|position| is_near_completion_watch_progress(position, duration_secs)),
        next_episode_prefetch_due: !premature_eof
            && duration_secs.is_finite()
            && duration_secs > 0.0
            && time_pos.is_some_and(|position| {
                position.is_finite()
                    && position > 0.0
                    && position <= duration_secs
                    && duration_secs - position <= 120.0
            }),
    }
}

#[command]
pub async fn player_mpv_get_playback_position(
    app: AppHandle,
    window: Window,
    duration_secs: f64,
    seek_target_secs: Option<f64>,
    check_eof: Option<bool>,
) -> Result<PlaybackPositionProbe, String> {
    // One IPC per poll; synchronous native reads stay off the async executor.
    // A timeout releases IPC; an already-running native call cannot be stopped.
    run_mpv_op("position probe", move || {
        Ok(read_playback_position(
            duration_secs,
            seek_target_secs,
            check_eof.unwrap_or(false),
            |name, format| mpv_property(&app, window.label(), name, format),
        ))
    })
    .await
}

fn classify_playback_active(
    mut read_flag: impl FnMut(&str) -> Result<Value, MpvError>,
) -> Result<bool, String> {
    let paused = match read_flag("pause") {
        Ok(paused) => paused,
        Err(MpvError::InstanceNotFound(_)) => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    if property_flag(Some(paused)) {
        return Ok(false);
    }
    match read_flag("idle-active") {
        Ok(idle) => Ok(!property_flag(Some(idle))),
        Err(MpvError::InstanceNotFound(_)) => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) async fn is_playback_active(app: AppHandle) -> bool {
    if !app.mpv().may_have_instance("main") {
        return false;
    }
    run_mpv_op("activity probe", move || {
        classify_playback_active(|name| app.mpv().get_property(name, "flag", "main"))
    })
    .await
    .unwrap_or_else(|error| {
        crate::operational_log::log_warn(
            "player",
            "activity-probe",
            "failed",
            &[crate::operational_log::field("error", error)],
        );
        true
    })
}

/// Returns whether initialization reused an existing core.
#[command]
pub async fn player_mpv_init(
    app: AppHandle,
    window: Window,
    initial_volume: f64,
    initial_muted: bool,
    start_paused: bool,
    preferred_audio_language: Option<String>,
    preferred_subtitle_language: Option<String>,
) -> Result<bool, String> {
    subtitles::SESSION.cancel();
    let init = run_mpv_op("init", move || {
        subtitles::SESSION.cancel();
        media_proxy::clear_global_session();
        *lock_or_recover(&MPV_STREAM_HEADERS) = None;
        subtitles::SESSION.clear_tracks();
        let label = window.label();
        if app.mpv().may_have_instance(label) {
            let reset_properties = build_reused_mpv_reset_properties(
                initial_volume,
                initial_muted,
                start_paused,
                preferred_audio_language.as_deref(),
                preferred_subtitle_language.as_deref(),
            );
            if app.mpv().command("stop", &[], label).is_ok()
                && set_native_property_batch(&app, label, &reset_properties).is_ok()
            {
                return Ok(true);
            }
            app.mpv()
                .destroy(label)
                .map_err(|error| format!("mpv reset recovery destroy failed: {error}"))?;
        }
        let shader_cache_dir = ensure_mpv_shader_cache_dir(&app);
        let mpv_config = build_player_mpv_config(
            initial_volume,
            initial_muted,
            start_paused,
            preferred_audio_language.as_deref(),
            preferred_subtitle_language.as_deref(),
            shader_cache_dir.as_deref(),
        );
        app.mpv()
            .init(mpv_config, label)
            .map_err(|error| format!("mpv init failed: {error}"))?;
        Ok(false)
    });
    // Open the loopback listener during native setup. Load can retry if binding failed here.
    let (initialized, _) = tokio::join!(init, media_proxy::global_proxy());
    initialized
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn numeric_property_ranges_apply_to_batches() {
    for (name, valid, invalid) in [
        ("volume", [0.0, 75.5, 100.0], [-0.01, 100.01]),
        ("speed", [0.25, 1.0, 4.0], [0.24, 4.01]),
    ] {
        for number in valid {
            for value in [Value::from(number), Value::String(number.to_string())] {
                assert!(validate_mpv_properties(&[(name.to_string(), value)]).is_ok());
            }
        }
        let invalid_values = invalid
            .into_iter()
            .flat_map(|number| [Value::from(number), Value::String(number.to_string())])
            .chain(["NaN", "inf", "-inf", "1e999", "yes", ""].map(Value::from))
            .chain([Value::Bool(true), Value::Null]);
        for value in invalid_values {
            assert!(validate_mpv_properties(&[(name.to_string(), value)]).is_err());
        }
    }
}

#[cfg(test)]
#[test]
fn classify_playback_active_distinguishes_missing_instance_idle_paused_and_errors() {
    assert_eq!(
        classify_playback_active(|_| Err(MpvError::InstanceNotFound("main".into()))),
        Ok(false)
    );
    assert_eq!(
        classify_playback_active(|name| match name {
            "pause" => Ok(Value::Bool(true)),
            _ => unreachable!("idle-active should not be queried while paused"),
        }),
        Ok(false)
    );
    assert_eq!(
        classify_playback_active(|name| match name {
            "pause" => Ok(Value::Bool(false)),
            "idle-active" => Ok(Value::Bool(true)),
            _ => unreachable!(),
        }),
        Ok(false)
    );
    assert_eq!(
        classify_playback_active(|name| match name {
            "pause" => Ok(Value::Bool(false)),
            "idle-active" => Ok(Value::Bool(false)),
            _ => unreachable!(),
        }),
        Ok(true)
    );
    assert_eq!(
        classify_playback_active(|name| match name {
            "pause" => Ok(Value::Bool(false)),
            "idle-active" => Err(MpvError::InstanceNotFound("main".into())),
            _ => unreachable!(),
        }),
        Ok(false)
    );
    assert!(
        classify_playback_active(|_| Err(MpvError::InvalidConfig("transient".into()))).is_err(),
        "unexpected mpv errors must bubble up so is_playback_active fails safe"
    );
}
