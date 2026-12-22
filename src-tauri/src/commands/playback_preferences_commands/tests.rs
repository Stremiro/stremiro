use super::{
    infer_selected_playback_language_preference, PlaybackLanguagePreferenceKind,
    SavedPlaybackLanguagePreference,
};
use crate::commands::language::TrackLanguageCandidate;
use crate::commands::PlaybackLanguagePreferences;

#[tokio::test]
async fn language_selection_accepts_a_full_native_track_list_but_no_more() {
    let limit = crate::commands::player_track_commands::MAX_TRACK_LIST_COUNT as usize;
    let mut tracks = vec![
        TrackLanguageCandidate {
            id: 0,
            lang: Some("fr".into()),
            title: None,
            default_track: false,
            forced: false,
            hearing_impaired: false,
        };
        limit
    ];
    tracks[limit - 1].id = 42;
    tracks[limit - 1].lang = Some("en".into());
    let select =
        |tracks| super::resolve_preferred_track_selection(tracks, Some("en".into()), None, None);
    assert_eq!(
        select(tracks.clone()).await.unwrap().matched_track_id,
        Some(42)
    );
    tracks.push(tracks[0].clone());
    assert!(select(tracks).await.is_err());
}

#[test]
fn reads_legacy_language_values_with_surrounding_whitespace() {
    let fixture = crate::test_helpers::test_store();
    let store = &fixture.store;
    store.set(
        super::PREFERRED_AUDIO_LANGUAGE_STORE_KEY,
        serde_json::json!(format!("{:>80}", "eng")),
    );
    store.set(
        super::PREFERRED_SUBTITLE_LANGUAGE_STORE_KEY,
        serde_json::json!(" Off "),
    );
    let preferences = super::read_playback_language_preferences_from_store(store);
    assert_eq!(preferences.preferred_audio_language.as_deref(), Some("en"));
    assert_eq!(
        preferences.preferred_subtitle_language.as_deref(),
        Some("off")
    );
}

#[test]
fn saved_playback_language_preference_omits_scopeless_effective() {
    let value = serde_json::to_value(&SavedPlaybackLanguagePreference {
        preferences: PlaybackLanguagePreferences {
            preferred_audio_language: Some("en".to_string()),
            preferred_subtitle_language: Some("off".to_string()),
        },
        effective: None,
    })
    .unwrap();

    // The scopeless save must not emit an `effective` key — the frontend
    // only writes the effective cache when the field is present.
    assert_eq!(value["preferences"]["preferredAudioLanguage"], "en");
    assert_eq!(value["preferences"]["preferredSubtitleLanguage"], "off");
    assert!(value.get("effective").is_none());
}

#[test]
fn infer_selected_playback_language_preference_keeps_subtitles_off() {
    assert_eq!(
        infer_selected_playback_language_preference(
            PlaybackLanguagePreferenceKind::Sub,
            None,
            true,
        )
        .as_deref(),
        Some("off")
    );
}

#[test]
fn infer_selected_playback_language_preference_reads_track_metadata() {
    let track = TrackLanguageCandidate {
        id: 1,
        lang: Some("eng".to_string()),
        title: Some("English Commentary".to_string()),
        default_track: false,
        forced: false,
        hearing_impaired: false,
    };

    assert_eq!(
        infer_selected_playback_language_preference(
            PlaybackLanguagePreferenceKind::Audio,
            Some(&track),
            false,
        )
        .as_deref(),
        Some("en")
    );
}
