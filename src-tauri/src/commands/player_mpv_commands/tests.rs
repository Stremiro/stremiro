use super::*;
use crate::commands::streaming_helpers::PLAYBACK_URL_MAX_BYTES;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn cancelled_native_waiter_does_not_run_or_release_running_operation() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let input =
        subtitles::SubtitleInput::create(b"1\n00:00:00,000 --> 00:00:01,000\nCue\n").unwrap();
    let input_path = input.path.clone();
    let running = tokio::spawn(run_mpv_op("running operation", move || {
        let _input = input;
        started_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        finished_tx.send(()).unwrap();
        Ok(())
    }));
    started_rx.await.unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(
        input_path.exists(),
        "a running native call still owns its input"
    );

    let called = Arc::new(AtomicBool::new(false));
    let cancelled_call = Arc::clone(&called);
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(20),
        run_mpv_op("cancelled waiter", move || {
            cancelled_call.store(true, Ordering::SeqCst);
            Ok(())
        })
    )
    .await
    .is_err());
    assert!(!called.load(Ordering::SeqCst));

    let obsolete_input =
        subtitles::SubtitleInput::create(b"1\n00:00:00,000 --> 00:00:01,000\nOld cue\n").unwrap();
    let obsolete_path = obsolete_input.path.clone();
    let request = subtitles::SESSION.begin();
    let obsolete_call = Arc::clone(&called);
    let obsolete = tokio::spawn(run_mpv_op("obsolete subtitle", move || {
        let _input = obsolete_input;
        request.ensure_current()?;
        obsolete_call.store(true, Ordering::SeqCst);
        Ok(())
    }));
    subtitles::SESSION.cancel();
    release_tx.send(()).unwrap();
    finished_rx.await.unwrap();
    assert!(obsolete.await.unwrap().is_err());
    assert!(!obsolete_path.exists());
    run_mpv_op("subsequent operation", || Ok(())).await.unwrap();
    assert!(!input_path.exists());
    assert!(!called.load(Ordering::SeqCst));
}

#[test]
fn video_margins_accept_only_finite_unit_ratios() {
    for value in [None, Some(0.0), Some(0.5), Some(1.0)] {
        assert!(validate_video_margins(&VideoMarginRatio {
            left: value,
            right: value,
            top: value,
            bottom: value,
        })
        .is_ok());
    }
    for value in [-0.01, 1.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for position in 0..4 {
            let mut sides = [None; 4];
            sides[position] = Some(value);
            assert!(validate_video_margins(&VideoMarginRatio {
                left: sides[0],
                right: sides[1],
                top: sides[2],
                bottom: sides[3],
            })
            .is_err());
        }
    }
}

#[test]
fn playback_position_probe_preserves_partial_results_and_frontend_shape() {
    use std::cell::RefCell;

    for (duration_secs, time_pos, buffered_ahead, near_completion, prefetch_due) in [
        (120.0, Some(json!(12.5)), Some(json!(30)), false, true),
        (120.0, None, Some(json!(0)), false, false),
        (120.0, Some(json!(0)), None, false, false),
        (
            120.0,
            Some(Value::Null),
            Some(json!("unavailable")),
            false,
            false,
        ),
        (120.0, Some(json!(89.9)), None, false, true),
        (120.0, Some(json!(90)), None, true, true),
        (240.0, Some(json!(119.9)), None, false, false),
        (240.0, Some(json!(120)), None, false, true),
        (240.0, Some(json!(240)), None, true, true),
        (240.0, Some(json!(-1)), None, false, false),
        (240.0, Some(json!(241)), None, true, false),
        (10000.0, Some(json!(9700)), None, true, false),
        (59.0, Some(json!(59)), None, false, true),
        (0.0, Some(json!(120)), None, false, false),
        (f64::NAN, Some(json!(120)), None, false, false),
        (f64::INFINITY, Some(json!(120)), None, false, false),
    ] {
        let calls = RefCell::new(Vec::new());
        let probe = read_playback_position(duration_secs, None, false, |name, format| {
            calls
                .borrow_mut()
                .push((name.to_string(), format.to_string()));
            match name {
                "time-pos" => time_pos.clone(),
                "demuxer-cache-duration" => buffered_ahead.clone(),
                _ => panic!("unexpected native property {name}"),
            }
        });
        assert_eq!(
            *calls.borrow(),
            [
                ("time-pos".into(), "double".into()),
                ("demuxer-cache-duration".into(), "double".into())
            ]
        );
        assert_eq!(
            serde_json::to_value(probe).unwrap(),
            json!({
                "timePos": time_pos.and_then(|value| value.as_f64()),
                "bufferedAhead": buffered_ahead.and_then(|value| value.as_f64()),
                "nearCompletion": near_completion,
                "nextEpisodePrefetchDue": prefetch_due,
                "seekFailureWindowSecs": null,
                "prematureEof": false,
                "eofReached": false,
            })
        );
    }
}

#[test]
fn failed_range_seek_is_not_natural_completion() {
    for (target, position, eof, window) in [
        (Some(10.0), 120.0, true, Some(27.0)),
        (Some(90.0), 120.0, true, Some(7.0)),
        (Some(120.0), 120.0, true, None),
        (Some(119.0), 120.0, true, None),
        (Some(117.0), 120.0, true, Some(0.25)),
        (Some(10.0), 10.0, false, None),
        (Some(10.0), 120.0, false, None),
        (None, 120.0, true, None),
    ] {
        let probe =
            read_playback_position(120.0, target, true, |name, format| match (name, format) {
                ("time-pos", "double") => Some(json!(position)),
                ("eof-reached", "flag") => Some(json!(eof)),
                ("seeking", "flag") => Some(json!(0)),
                ("core-idle", "flag") => Some(json!(eof)),
                _ => None,
            });
        assert_eq!(
            probe.seek_failure_window_secs, window,
            "target={target:?}, position={position}, eof={eof}"
        );
    }
}

#[test]
fn eof_verdicts_wait_for_seek_settlement() {
    for (check_eof, seeking, idle) in [
        (false, Some(false), true),
        (true, Some(true), true),
        (true, None, true),
        (true, Some(false), false),
    ] {
        let probe = read_playback_position(120.0, Some(10.0), check_eof, |name, _| match name {
            "time-pos" => Some(json!(120.0)),
            "eof-reached" => Some(json!(true)),
            "seeking" => seeking.map(Value::Bool),
            "core-idle" => Some(json!(idle)),
            _ => None,
        });
        assert_eq!(probe.seek_failure_window_secs, None);
        assert!(!probe.premature_eof);
        assert!(!probe.eof_reached);
        assert_eq!(probe.time_pos, None);
        assert!(!probe.near_completion);
        assert!(!probe.next_episode_prefetch_due);
    }
}

#[test]
fn premature_eof_is_a_stream_failure_instead_of_completion() {
    for (duration, position, eof, premature) in [
        (120.0, 3.0, true, true),
        (120.0, 3.0, false, false),
        (120.0, 117.9, true, true),
        (120.0, 118.0, true, false),
        (120.0, 120.0, true, false),
        (0.0, 3.0, true, false),
        (f64::NAN, 3.0, true, false),
    ] {
        let probe = read_playback_position(duration, None, true, |name, _| match name {
            "time-pos" => Some(json!(position)),
            "eof-reached" => Some(json!(eof)),
            "seeking" => Some(json!(false)),
            "core-idle" => Some(json!(eof)),
            _ => None,
        });
        assert_eq!(probe.premature_eof, premature, "{duration}/{position}");
        if premature {
            assert!(!probe.near_completion);
            assert!(!probe.next_episode_prefetch_due);
        }
    }
}

#[test]
fn mpv_config_applies_initial_playback_settings_and_passes_native_validation() {
    let shader_dir = std::path::Path::new("C:\\cache\\mpv-shaders");
    for (volume, paused) in [(0.0, false), (78.5, true)] {
        let config = build_player_mpv_config(
            volume,
            paused,
            paused,
            Some("en"),
            Some("off"),
            paused.then_some(shader_dir),
        );
        for (name, value) in [
            ("volume", json!(volume.to_string())),
            ("mute", json!(if paused { "yes" } else { "no" })),
            ("pause", json!(if paused { "yes" } else { "no" })),
        ] {
            assert_eq!(config.initial_options.get(name), Some(&value), "{name}");
        }
        assert_eq!(
            config.initial_options.get("gpu-shader-cache-dir"),
            paused.then(|| json!(shader_dir.to_str().unwrap())).as_ref()
        );
        // The wrapper can wedge on malformed initialization payloads.
        tauri_plugin_libmpv::validate_mpv_config(&config).unwrap();
    }
    let config = build_player_mpv_config(0.0, false, false, Some("en"), Some("off"), None);
    for (name, value) in [
        ("force-window", json!("yes")),
        ("input-builtin-drag-and-drop", json!("no")),
        ("load-scripts", json!("no")),
        ("resume-playback", json!("no")),
        ("save-position-on-quit", json!("no")),
        ("demuxer-max-bytes", json!("96MiB")),
        ("demuxer-max-back-bytes", json!("24MiB")),
        ("sid", json!("no")),
    ] {
        assert_eq!(config.initial_options.get(name), Some(&value), "{name}");
    }
    assert!(config.initial_options.contains_key("alang"));
    assert_eq!(config.observed_properties["duration"], "double");
    assert_eq!(
        config.observed_properties["current-tracks/audio/id"],
        "int64"
    );
    assert!(!config.observed_properties.contains_key("time-pos"));
    assert!(!config
        .observed_properties
        .contains_key("demuxer-cache-duration"));
}

#[test]
fn mpv_command_allowlist_admits_only_player_verbs() {
    for command in [
        json!({"kind": "seek", "seconds": 0}),
        json!({"kind": "togglePause"}),
        json!({"kind": "stop"}),
        json!({"kind": "load", "url": "https://example.com/x"}),
    ] {
        assert!(serde_json::from_value::<PlayerMpvCommand>(command).is_ok());
    }

    for verb in [
        "run",
        "subprocess",
        "screenshot",
        "screenshot-to-file",
        "write-watch-later-config",
        "load-script",
        "sub-add",
        "set",
    ] {
        assert!(
            serde_json::from_value::<PlayerMpvCommand>(json!({"kind": verb})).is_err(),
            "{verb} allowed"
        );
    }
    for command in [
        json!({"kind": "load", "url": "https://example.com/file", "headers": 42}),
        json!({"kind": "load", "url": "https://example.com/file", "mode": "append"}),
        json!({"kind": "seek", "seconds": "0"}),
        json!({"kind": "togglePause", "property": "volume"}),
    ] {
        assert!(serde_json::from_value::<PlayerMpvCommand>(command).is_err());
    }
}

#[test]
fn mpv_command_targets_are_gated() {
    for target in [
        "file:///C:/x.lua",
        "magnet:?xt=urn:btih:x",
        "example.com/video",
        "https://",
        "http://?video",
        "https://bad host/video",
        "https://example.com:invalid/video",
        "http://[::1/video",
        "https://user:pass@cdn.example/video",
        "https://8.8.8.8/video",
        "https://134744072/video",
        "https://[2606:4700:4700::1111]/video",
    ] {
        assert!(validate_stream_load(target, "").is_err(), "{target}");
    }
    for target in [
        "https://example.com/video",
        "http://127.0.0.1:11470/video",
        "http://localhost:11470/video",
        "http://[::1]:11470/video",
        "http://8.8.8.8/video",
    ] {
        assert!(validate_stream_load(target, "").is_ok(), "{target}");
    }
    // Direct IPC must enforce the same subtitle policy as addon ingestion.
    for target in [
        "https://",
        "https://user:pass@cdn.example/sub.srt",
        "http://127.0.0.1/sub.srt",
        "http://2130706433/sub.srt",
        "http://192.168.1.1/sub.srt",
        "http://169.254.169.254/sub.srt",
        "http://[::1]/sub.srt",
    ] {
        assert!(
            subtitles::validate_url(target, "Subtitle", None).is_err(),
            "{target}"
        );
    }
    assert!(
        subtitles::validate_url("https://cdn.example/sub.srt?token=x", "Subtitle", None).is_ok()
    );
    // Addon admission allows 2,048 characters; multibyte paths exceed the mpv argument byte cap.
    let unicode = format!("https://subs.example/{}.srt", "漢".repeat(1_400));
    assert!(unicode.len() > MPV_ARG_MAX_CHARS);
    assert!(subtitles::validate_url(&unicode, "Subtitle", None).is_ok());
    assert!(subtitles::validate_url(
        "https://cdn.example/s.srt",
        &"t".repeat(MPV_ARG_MAX_CHARS + 1),
        None
    )
    .is_err());
    for property in ["aid", "sid", "sub"] {
        assert!(validate_mpv_properties(&[(property.to_string(), json!(1))]).is_err());
    }
}

#[test]
fn mpv_stream_load_bounds_url_size() {
    let prefix = "https://example.com/";
    let mut target = format!(
        "{prefix}{}",
        "x".repeat(PLAYBACK_URL_MAX_BYTES - prefix.len())
    );
    assert!(validate_stream_load(&target, "").is_ok());
    target.push('x');
    assert!(validate_stream_load(&target, "").is_err());
}

#[test]
fn loadfile_accepts_percent_encoded_ingress_urls() {
    let prefix = "https://example.com/";
    let fragment = "#file=Episode%201.mkv&hint=%2f%2F+opaque";
    for character in ["漢", "\u{10000}"] {
        let raw = format!(
            "{prefix}{}{fragment}",
            character.repeat(2_048 - prefix.len() - fragment.len())
        );
        assert_eq!(raw.chars().count(), 2_048);
        let canonical = reqwest::Url::parse(&raw).unwrap().to_string();
        assert!(canonical.len() > MPV_ARG_MAX_CHARS);
        assert!(canonical.len() <= PLAYBACK_URL_MAX_BYTES);
        for target in [raw, canonical] {
            assert!(validate_stream_load(&target, "").is_ok());
        }
    }
}

#[test]
fn loadfile_rejects_urls_whose_canonical_encoding_exceeds_the_playback_bound() {
    let raw = format!(
        "https://example.com/{}",
        "\u{10000}".repeat(PLAYBACK_URL_MAX_BYTES / 12 + 1)
    );
    assert!(raw.len() <= PLAYBACK_URL_MAX_BYTES);
    let canonical = reqwest::Url::parse(&raw).unwrap().to_string();
    assert!(canonical.len() > PLAYBACK_URL_MAX_BYTES);
    for target in [raw, canonical] {
        assert!(validate_stream_load(&target, "").is_err());
    }
}

#[test]
fn property_batches_validate_every_entry_and_bound_native_work() {
    let properties: Vec<(String, Value)> = serde_json::from_value(json!([
        ["sub-delay", 0.2],
        ["sub-pos", 90],
        ["sub-scale", 1.1],
        ["sub-visibility", false],
        ["sub-visibility", true]
    ]))
    .unwrap();
    assert!(validate_mpv_properties(&properties).is_ok());
    assert!(validate_mpv_properties(&[]).is_ok());
    for invalid in [
        ("script", json!("evil.lua")),
        ("volume", json!({"nested": 80})),
        ("sub-delay", Value::Null),
        ("aid", json!("x".repeat(MPV_ARG_MAX_CHARS + 1))),
    ] {
        let mut batch = properties.clone();
        batch.push((invalid.0.to_string(), invalid.1));
        assert!(validate_mpv_properties(&batch).is_err());
    }
    assert!(validate_mpv_properties(&vec![
        ("volume".to_string(), json!(80));
        MPV_SETTABLE_PROPERTIES.len() + 1
    ])
    .is_err());
}

#[test]
fn subtitle_property_values_use_persisted_normalization_and_survive_native_failure() {
    for (delay, pos, scale, expected) in [
        (-0.15, 120.0, 0.0, [-0.2, 100.0, 1.0]),
        (-8.0, -5.0, -1.0, [-5.0, 0.0, 1.0]),
        (8.0, 42.5, 0.275, [5.0, 42.5, 0.3]),
        (0.0, 100.0, 4.0, [0.0, 100.0, 3.0]),
    ] {
        let mut properties = vec![
            ("sub-delay".to_string(), json!(delay)),
            ("sub-pos".to_string(), json!(pos)),
            ("sub-scale".to_string(), json!(scale.to_string())),
            ("pause".to_string(), json!(false)),
        ];
        validate_mpv_properties(&properties).unwrap();
        let subtitle_properties = normalize_mpv_subtitle_properties(&mut properties);
        assert_eq!(
            subtitle_properties,
            ["sub-delay", "sub-pos", "sub-scale"]
                .into_iter()
                .zip(expected)
                .map(|(name, value)| (name.to_string(), json!(value)))
                .collect::<Vec<_>>()
        );
        let mut calls = Vec::new();
        let message = apply_mpv_properties(&properties, None, |name, value| {
            calls.push((name.to_string(), value.clone()));
            Err("mpv unavailable".to_string())
        })
        .unwrap_err();
        assert_eq!(calls, properties);
        assert_eq!(
            serde_json::to_value(MpvSetError {
                message,
                subtitle_properties: subtitle_properties.clone(),
            })
            .unwrap(),
            json!({
                "message": "mpv unavailable",
                "subtitleProperties": subtitle_properties,
            })
        );
    }
}

#[test]
fn failed_volume_does_not_unmute_but_other_properties_still_apply() {
    for muted in [false, true] {
        let properties = [
            ("volume".to_string(), json!(20)),
            ("mute".to_string(), json!(muted)),
            ("sub-delay".to_string(), json!(0)),
        ];
        let mut calls = Vec::new();
        assert!(apply_mpv_properties(&properties, None, |name, _| {
            calls.push(name.to_string());
            if name == "volume" {
                Err("volume failed".to_string())
            } else {
                Ok(())
            }
        })
        .is_err());
        let expected = if muted {
            vec!["volume", "mute", "sub-delay"]
        } else {
            vec!["volume", "sub-delay"]
        };
        assert_eq!(calls, expected, "muted={muted}");
    }
}

#[test]
fn newer_mute_intent_revokes_pending_unmute_but_never_suppresses_muting() {
    for muted in [false, true] {
        let epoch = next_mute_write_epoch();
        let properties = [
            ("volume".to_string(), json!(20)),
            ("mute".to_string(), json!(muted)),
        ];
        let mut calls = Vec::new();
        apply_mpv_properties(&properties, Some(epoch), |name, _| {
            calls.push(name.to_string());
            if name == "volume" {
                next_mute_write_epoch();
            }
            Ok(())
        })
        .unwrap();
        let expected = if muted {
            vec!["volume", "mute"]
        } else {
            vec!["volume"]
        };
        assert_eq!(calls, expected, "muted={muted}");
    }
}

#[test]
fn audio_presets_clamp_delay_and_restrict_filters() {
    assert!(mpv_audio_properties(None, None).is_empty());
    for (delay, expected) in [(-9.0, -5.0), (0.26, 0.3), (9.0, 5.0), (f64::NAN, 0.0)] {
        assert_eq!(
            mpv_audio_properties(Some(delay), None),
            [("audio-delay", json!(expected))]
        );
    }
    for (enabled, filter) in [
        (true, "lavfi=[dynaudnorm=f=250:g=15:p=0.9:m=4]"),
        (false, ""),
    ] {
        assert_eq!(
            mpv_audio_properties(None, Some(enabled)),
            [("af", json!(filter))]
        );
    }
    assert!(
        validate_mpv_properties(&[("af".to_string(), json!("lavfi=[amovie=secret]"))]).is_err()
    );
}

#[test]
fn subtitle_presets_keep_stored_tokens_and_native_values() {
    let stock = mpv_subtitle_appearance_properties(
        SubtitleFont::Default,
        SubtitleColor::White,
        SubtitleEdge::Outline,
        false,
        false,
    );
    assert_eq!(
        stock,
        [
            ("sub-ass-override", json!("scale")),
            ("sub-font", json!("sans-serif")),
            ("sub-color", json!("#FFFFFFFF")),
            ("sub-bold", json!("no")),
            ("sub-italic", json!("no")),
            ("sub-border-style", json!("outline-and-shadow")),
            ("sub-outline-size", json!(1.65)),
            ("sub-shadow-offset", json!(0.0)),
            ("sub-back-color", json!("#AF000000")),
        ]
    );
    assert!(stock
        .iter()
        .all(|(name, _)| !MPV_SETTABLE_PROPERTIES.contains(name)));
    for (font, stored, family) in [
        (SubtitleFont::Modern, "modern", "Segoe UI Variable Text"),
        (
            SubtitleFont::Grotesk,
            "grotesk",
            "Segoe UI Variable Display",
        ),
        (SubtitleFont::Humanist, "humanist", "Corbel"),
        (SubtitleFont::Classic, "classic", "Trebuchet MS"),
        (SubtitleFont::Screen, "screen", "Franklin Gothic Medium"),
        (SubtitleFont::Serif, "serif", "Cambria"),
        (SubtitleFont::Book, "book", "Palatino Linotype"),
        (SubtitleFont::Rounded, "rounded", "Candara"),
        (SubtitleFont::Mono, "mono", "Cascadia Mono"),
    ] {
        assert_eq!(serde_json::to_value(font).unwrap(), json!(stored));
        let properties = mpv_subtitle_appearance_properties(
            font,
            SubtitleColor::White,
            SubtitleEdge::Outline,
            false,
            false,
        );
        assert_eq!(properties[1], ("sub-font", json!(family)));
    }
    // Retired tokens alias onto a surviving face instead of resetting to Default.
    for (retired, expected) in [
        ("verdana", SubtitleFont::Humanist),
        ("tahoma", SubtitleFont::Classic),
        ("trebuchet", SubtitleFont::Classic),
        ("palatino", SubtitleFont::Book),
        ("casual", SubtitleFont::Rounded),
        ("not-a-font", SubtitleFont::Default),
    ] {
        assert_eq!(
            serde_json::from_value::<SubtitleFont>(json!(retired)).unwrap(),
            expected
        );
    }
    for (color, stored, hex) in [
        (SubtitleColor::Ivory, "ivory", "#FFFFF4D6"),
        (SubtitleColor::Lavender, "lavender", "#FFE3D5FF"),
        (SubtitleColor::Mint, "mint", "#FFC4F0D9"),
        (SubtitleColor::Amber, "amber", "#FFFFD89B"),
        (SubtitleColor::Yellow, "yellow", "#FFFFE000"),
        (SubtitleColor::Red, "red", "#FFFF5147"),
        (SubtitleColor::Pink, "pink", "#FFFF7AC6"),
    ] {
        assert_eq!(serde_json::to_value(color).unwrap(), json!(stored));
        let properties = mpv_subtitle_appearance_properties(
            SubtitleFont::Default,
            color,
            SubtitleEdge::Outline,
            false,
            false,
        );
        assert_eq!(properties[2], ("sub-color", json!(hex)));
    }
    for (edge, border, outline, shadow, back) in [
        (
            SubtitleEdge::None,
            "outline-and-shadow",
            0.0,
            0.0,
            "#AF000000",
        ),
        (
            SubtitleEdge::Thick,
            "outline-and-shadow",
            3.0,
            0.0,
            "#AF000000",
        ),
        (
            SubtitleEdge::Shadow,
            "outline-and-shadow",
            0.6,
            2.5,
            "#E6000000",
        ),
        (SubtitleEdge::Box, "background-box", 0.0, 4.0, "#B3000000"),
    ] {
        let props = mpv_subtitle_appearance_properties(
            SubtitleFont::Default,
            SubtitleColor::White,
            edge,
            true,
            true,
        );
        assert_eq!(&props[..3], &stock[..3]);
        assert_eq!(
            &props[3..],
            &[
                ("sub-bold", json!("yes")),
                ("sub-italic", json!("yes")),
                ("sub-border-style", json!(border)),
                ("sub-outline-size", json!(outline)),
                ("sub-shadow-offset", json!(shadow)),
                ("sub-back-color", json!(back)),
            ]
        );
    }
}

#[test]
fn property_batch_preserves_order_and_continues_after_native_failure() {
    let properties = vec![
        ("sub-delay".to_string(), json!(0.2)),
        ("sub-pos".to_string(), json!(90)),
        ("sub-scale".to_string(), json!(1.1)),
    ];
    for fail in [false, true] {
        let mut calls = Vec::new();
        let result = apply_mpv_properties(&properties, None, |name, value| {
            calls.push((name.to_string(), value.clone()));
            if fail && name != "sub-scale" {
                Err(name.to_string())
            } else {
                Ok(())
            }
        });
        assert_eq!(calls, properties);
        assert_eq!(
            result,
            if fail {
                Err("sub-delay".to_string())
            } else {
                Ok(())
            }
        );
    }
}

#[test]
fn encoded_addon_headers_are_admitted_only_with_an_active_stream_load() {
    use crate::providers::addons::BehaviorHints;

    let hints = BehaviorHints {
        proxy_headers: Some(json!({"request": {
            "Authorization": "a".repeat(3000),
            "Cookie": "b".repeat(2000),
        }})),
        ..Default::default()
    };
    let fields = hints
        .proxy_request_headers()
        .into_iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(fields.len() > MPV_ARG_MAX_CHARS);
    let url = "https://cdn.example/video.mkv?token=x";
    for value in [fields.as_str(), ""] {
        assert!(validate_stream_load(url, value).is_ok());
        assert!(
            validate_mpv_properties(&[("http-header-fields".to_string(), json!(value))]).is_err()
        );
    }
    for value in [
        "x".repeat(2 * crate::providers::addons::MAX_PROXY_HEADERS_BYTES + 1),
        "Authorization: invalid\r\n".to_string(),
        "Cookie: invalid\0".to_string(),
    ] {
        assert!(validate_stream_load(url, &value).is_err());
    }

    let proxy_url = Url::parse("http://127.0.0.1:45123/s/token/0/stream.mkv").unwrap();
    let stream = ActiveStream {
        source: validate_stream_load(url, &fields).unwrap(),
        proxy_url: proxy_url.clone(),
        headers: subtitles::request_headers(&fields),
    };
    let same_origin = Url::parse("HTTPS://CDN.example:443/sub.srt").unwrap();
    assert!(subtitle_headers(&stream, url, &same_origin).is_empty());
    assert_eq!(
        subtitle_headers(&stream, proxy_url.as_str(), &same_origin),
        stream.headers
    );
    assert!(subtitle_headers(&stream, "https://cdn.example/older.mkv", &same_origin).is_empty());
    assert!(subtitle_headers(
        &stream,
        "http://127.0.0.1:45123/s/other/0/stream.mkv",
        &same_origin
    )
    .is_empty());
    for target in [
        "http://cdn.example/sub.srt",
        "https://subs.example/sub.srt",
        "https://cdn.example:8443/sub.srt",
    ] {
        assert!(
            subtitle_headers(&stream, proxy_url.as_str(), &Url::parse(target).unwrap()).is_empty()
        );
    }
    // Transport-owned headers are stripped even if passed directly over IPC.
    let parsed = subtitles::request_headers(
        "Host: evil.example,Proxy-Authorization: secret,Range: bytes=0-1,Authorization: Bearer ok",
    );
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed.get("authorization").unwrap(), "Bearer ok");
}

#[test]
fn reused_mpv_reset_properties_restore_stock_defaults_and_language_preferences() {
    let reset = build_reused_mpv_reset_properties(72.5, true, false, Some("ja"), Some("en"));
    let map: std::collections::HashMap<_, _> = reset.into_iter().collect();
    assert_eq!(map.get("volume"), Some(&json!("72.5")));
    assert_eq!(map.get("mute"), Some(&json!("yes")));
    assert_eq!(map.get("pause"), Some(&json!("no")));
    assert_eq!(map.get("speed"), Some(&json!(1.0)));
    assert_eq!(map.get("sub-delay"), Some(&json!(0.0)));
    assert_eq!(map.get("sub-pos"), Some(&json!(100.0)));
    assert_eq!(map.get("sub-scale"), Some(&json!(1.0)));
    assert_eq!(map.get("sub-visibility"), Some(&json!("yes")));
    assert_eq!(map.get("audio-delay"), Some(&json!(0.0)));
    assert_eq!(map.get("af"), Some(&json!("")));
    assert_eq!(map.get("aid"), Some(&json!("auto")));
    assert_eq!(map.get("sid"), Some(&json!("auto")));
    assert_eq!(map.get("subs-fallback"), Some(&json!("no")));
    assert!(map
        .get("alang")
        .and_then(Value::as_str)
        .is_some_and(|v| v.contains("ja")));
    assert!(map
        .get("slang")
        .and_then(Value::as_str)
        .is_some_and(|v| v.contains("en")));

    let off = build_reused_mpv_reset_properties(f64::NAN, false, true, None, Some("off"));
    let off_map: std::collections::HashMap<_, _> = off.into_iter().collect();
    assert_eq!(off_map.get("volume"), Some(&json!("100")));
    assert_eq!(off_map.get("sid"), Some(&json!("no")));
    assert_eq!(off_map.get("alang"), Some(&json!("")));
    assert_eq!(off_map.get("slang"), Some(&json!("")));
    assert_eq!(off_map.get("subs-fallback"), Some(&json!("default")));
}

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
    for (idle, active) in [(Some(true), false), (Some(false), true), (None, false)] {
        let result = classify_playback_active(|name| match name {
            "pause" => Ok(json!(0)),
            "idle-active" => idle
                .map(Value::Bool)
                .ok_or_else(|| MpvError::InstanceNotFound("main".into())),
            _ => unreachable!(),
        });
        assert_eq!(result, Ok(active));
    }
    assert!(
        classify_playback_active(|_| Err(MpvError::InvalidConfig("transient".into()))).is_err(),
        "unexpected mpv errors must bubble up so is_playback_active fails safe"
    );
}
