use super::*;
use crate::test_helpers::test_addon;

fn installed() -> Vec<AddonConfig> {
    resolve_addon_configs(Some(
        ["a", "b", "c"]
            .into_iter()
            .map(|id| AddonConfig {
                url: format!("https://addon.example/{id}"),
                ..test_addon(id, id)
            })
            .collect(),
    ))
}

#[test]
fn addon_share_links_read_installed_ids_and_flag_config() {
    let fixture = crate::test_helpers::test_store();
    save_addon_configs_to_store(
        &fixture.store,
        &[
            AddonConfig {
                url: "https://addon.example/config?token=private".to_string(),
                enabled: false,
                ..test_addon("private", "Private addon")
            },
            AddonConfig {
                url: "https://public.example".to_string(),
                ..test_addon("public", "Public addon")
            },
            AddonConfig {
                url: "http://127.0.0.1:7000".to_string(),
                ..test_addon("local", "Local addon")
            },
        ],
    );

    let share = |id| load_addon_share_link(&fixture.store, id).unwrap();
    assert_eq!(
        share("private"),
        AddonShareLink {
            link: "stremiro://addon.example/config/manifest.json?token=private".to_string(),
            includes_config: true,
        }
    );
    assert_eq!(
        share("public"),
        AddonShareLink {
            link: "stremiro://public.example/manifest.json".to_string(),
            includes_config: false,
        }
    );
    assert_eq!(share("local").link, "http://127.0.0.1:7000");
    assert_eq!(
        load_addon_share_link(&fixture.store, "missing").unwrap_err(),
        "Addon not found."
    );
}

#[test]
fn configure_url_requires_a_configurable_installed_addon() {
    let fixture = crate::test_helpers::test_store();
    let snapshot = |configurable| {
        Some(crate::providers::addon_manifest::AddonManifest {
            configurable,
            ..crate::test_helpers::cinemeta_manifest()
        })
    };
    save_addon_configs_to_store(
        &fixture.store,
        &[
            AddonConfig {
                url: "https://addon.example/abc?key=1".to_string(),
                capabilities: snapshot(true),
                ..test_addon("configurable", "Configurable")
            },
            AddonConfig {
                url: "https://addon.example/plain".to_string(),
                capabilities: snapshot(false),
                ..test_addon("plain", "Plain")
            },
            AddonConfig {
                url: "https://addon.example/unclassified".to_string(),
                ..test_addon("unclassified", "Unclassified")
            },
        ],
    );

    for (id, expected) in [
        (
            "configurable",
            Ok("https://addon.example/abc/configure?key=1"),
        ),
        ("plain", Err("This addon has no configuration page.")),
        ("unclassified", Err("This addon has no configuration page.")),
        ("missing", Err("Addon not found.")),
    ] {
        assert_eq!(
            load_addon_configure_url(&fixture.store, id).as_deref(),
            expected.map_err(str::to_string).as_deref(),
            "{id}"
        );
    }
}

#[test]
fn addon_add_rejects_normalized_duplicates_and_invalid_install_urls() {
    for url in [
        "stremiro://addon.example/a/manifest.json/",
        "https://addon.example/configure",
        "ftp://addon.example",
        "",
    ] {
        assert!(apply_addon_configs_op(
            &mut installed(),
            AddonConfigsOp::Add { url: url.into() },
            "new"
        )
        .is_err());
    }
}

#[tokio::test]
async fn new_install_requires_usable_resources_but_background_classification_does_not() {
    for (manifest, usable) in [
        (r#"{"name":"Empty","resources":["stream"]}"#, false),
        (
            r#"{"name":"Empty","resources":["catalog"],"types":["movie"]}"#,
            false,
        ),
        (crate::test_helpers::cinemeta_manifest_json(), true),
        (
            r#"{"name":"Streams","resources":["stream"],"types":["movie","series"]}"#,
            true,
        ),
        (
            r#"{"name":"OpenSubtitles","resources":["subtitles"],"types":["movie","series"]}"#,
            true,
        ),
    ] {
        let server = crate::test_helpers::TestHttpServer::new(vec![(200, manifest, None); 2]);
        let addon = AddonConfig {
            url: server.url.clone(),
            ..test_addon("candidate", "Candidate")
        };
        let client = CLASSIFY_CLIENT.as_ref().unwrap();
        let result = fetch_addon_manifest_snapshot(client, &addon.url, true).await;
        if usable {
            assert!(result.is_ok(), "{manifest}: {result:?}");
        } else {
            assert_eq!(
                result.unwrap_err(),
                "This addon provides no supported catalogs, metadata, streams, or subtitles."
            );
        }
        assert!(fetch_addon_manifest_snapshot(client, &addon.url, false)
            .await
            .is_ok());
        assert_eq!(server.finish(), vec!["/manifest.json"; 2]);
    }
}

#[test]
fn addon_remove_and_toggle_target_ids_and_preserve_pinned_defaults() {
    let current = installed();
    let pinned_id = current[0].id.clone();
    let mut latest = current.clone();
    for id in [pinned_id.clone(), "b".into()] {
        assert!(apply_addon_configs_op(
            &mut latest,
            AddonConfigsOp::SetEnabled { id, enabled: false },
            "",
        )
        .unwrap());
    }
    assert!(!latest[0].enabled);
    assert!(
        !latest
            .iter()
            .find(|config| config.id == "b")
            .unwrap()
            .enabled
    );
    assert!(
        !apply_addon_configs_op(&mut latest, AddonConfigsOp::Remove { id: pinned_id }, "").unwrap()
    );
    assert_eq!(latest.len(), current.len());
    assert!(
        apply_addon_configs_op(&mut latest, AddonConfigsOp::Remove { id: "b".into() }, "").unwrap()
    );
    assert!(!latest.iter().any(|config| config.id == "b"));
    assert!(!latest[0].enabled);
}

#[test]
fn addon_reorder_keeps_pinned_first_and_appends_missing_ids() {
    let current = installed();
    let mut expected: Vec<_> = current.iter().map(|config| config.id.clone()).collect();
    expected[2..].rotate_right(1);
    let mut reordered = current.clone();
    assert!(apply_addon_configs_op(
        &mut reordered,
        AddonConfigsOp::Reorder {
            ids: vec![
                "unknown".into(),
                current[0].id.clone(),
                "c".into(),
                "c".into(),
            ],
        },
        "",
    )
    .unwrap());
    assert_eq!(
        reordered
            .iter()
            .map(|config| config.id.clone())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(&reordered[..2], &current[..2]);
}

#[test]
fn addon_add_on_latest_preserves_concurrent_toggle_and_remove() {
    let mut latest = installed();
    assert!(apply_addon_configs_op(
        &mut latest,
        AddonConfigsOp::SetEnabled {
            id: "a".into(),
            enabled: false,
        },
        "",
    )
    .unwrap());
    assert!(
        apply_addon_configs_op(&mut latest, AddonConfigsOp::Remove { id: "b".into() }, "").unwrap()
    );
    let mut updated = latest.clone();
    assert!(apply_addon_configs_op(
        &mut updated,
        AddonConfigsOp::Add {
            url: "stremiro://new.example/manifest.json/".into(),
        },
        "new",
    )
    .unwrap());
    assert_eq!(&updated[..latest.len()], latest.as_slice());
    let added = updated.last().unwrap();
    assert_eq!(
        (&*added.id, &*added.url, &*added.name),
        ("new", "https://new.example", "new.example")
    );
    assert!(added.enabled);
    assert!(added.capabilities.is_none());
}

#[test]
fn addon_mutation_noops_preserve_the_latest_snapshot() {
    let current = installed();
    for op in [
        AddonConfigsOp::Remove {
            id: "missing".into(),
        },
        AddonConfigsOp::SetEnabled {
            id: "a".into(),
            enabled: true,
        },
        AddonConfigsOp::SetEnabled {
            id: "missing".into(),
            enabled: false,
        },
        AddonConfigsOp::Reorder {
            ids: vec!["unknown".into()],
        },
    ] {
        let mut updated = current.clone();
        assert!(!apply_addon_configs_op(&mut updated, op, "").unwrap());
        assert_eq!(updated, current);
    }
    let op: AddonConfigsOp =
        serde_json::from_str(r#"{"kind":"setEnabled","id":"a","enabled":false}"#).unwrap();
    assert!(matches!(
        op,
        AddonConfigsOp::SetEnabled { enabled: false, .. }
    ));
}

#[test]
fn addon_mutation_invalidates_after_failed_save_and_retries_unchanged_data() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = crate::test_helpers::test_store();
    let latest = installed();
    save_addon_configs_to_store(&fixture.store, &latest);
    fixture.store.save().unwrap();
    let mut updated = latest.clone();
    let changed = apply_addon_configs_op(
        &mut updated,
        AddonConfigsOp::SetEnabled {
            id: "a".into(),
            enabled: false,
        },
        "",
    )
    .unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&fixture.path)
        .unwrap();
    let invalidations = std::cell::Cell::new(0);
    let invalidate = || invalidations.set(invalidations.get() + 1);

    let error = persist_addon_configs(&fixture.store, &updated, changed, invalidate).unwrap_err();
    assert_eq!(load_addon_configs(&fixture.store), updated);
    assert_eq!(invalidations.get(), 1);
    assert_eq!(
        persist_addon_configs(&fixture.store, &updated, false, invalidate).unwrap_err(),
        error
    );
    assert_eq!(invalidations.get(), 1);

    drop(held);
    persist_addon_configs(&fixture.store, &updated, false, invalidate).unwrap();
    assert_eq!(invalidations.get(), 1);
    assert_eq!(fixture.store.save_count(), 2);
    let reopened = super::super::DurableStoreRegistry::default()
        .open_path(fixture.path.clone())
        .unwrap();
    assert_eq!(load_addon_configs(&reopened), updated);

    let changed = apply_addon_configs_op(
        &mut updated,
        AddonConfigsOp::SetEnabled {
            id: "a".into(),
            enabled: true,
        },
        "",
    )
    .unwrap();
    assert_eq!(updated, latest);
    persist_addon_configs(&fixture.store, &updated, changed, invalidate).unwrap();
    assert_eq!(invalidations.get(), 2);
}

#[test]
fn refreshed_capabilities_merge_only_changed_matching_instances() {
    let old = crate::test_helpers::classified_cinemeta_addon();
    let mut fetched = old.clone();
    fetched.capabilities.as_mut().unwrap().resources[0].id_prefixes = vec!["kitsu:".into()];
    let mut latest = vec![
        test_addon("other", "Other"),
        AddonConfig {
            enabled: false,
            name: "v3-cinemeta.strem.io".into(),
            ..old.clone()
        },
    ];
    let mut expected = latest.clone();
    expected[1].capabilities = fetched.capabilities.clone();
    assert!(merge_classified_capabilities(&mut latest, vec![fetched.clone()], false).0);
    assert_eq!(latest, expected);
    assert!(!merge_classified_capabilities(&mut latest, vec![fetched.clone()], false).0);
    for unmatched in [
        Vec::new(),
        vec![AddonConfig {
            id: "reinstalled".into(),
            ..old.clone()
        }],
        vec![AddonConfig {
            url: "https://changed.example".into(),
            ..old
        }],
    ] {
        let mut latest = unmatched.clone();
        assert!(!merge_classified_capabilities(&mut latest, vec![fetched.clone()], false).0);
        assert_eq!(latest, unmatched);
    }
}

#[test]
fn capability_merge_distinguishes_display_only_manifest_changes() {
    let old = AddonConfig {
        capabilities: Some(crate::test_helpers::cinemeta_manifest()),
        ..test_addon("cinemeta", "Cinemeta")
    };
    let mut cosmetic = old.clone();
    let snapshot = cosmetic.capabilities.as_mut().unwrap();
    snapshot.version = Some("9.9.9".into());
    snapshot.logo = Some("https://cdn.example/logo.png".into());
    snapshot.description = Some("New copy".into());
    let mut latest = vec![old.clone()];
    assert_eq!(
        merge_classified_capabilities(&mut latest, vec![cosmetic], false),
        (true, false)
    );
    let mut routed = old;
    routed.capabilities.as_mut().unwrap().catalogs.clear();
    assert_eq!(
        merge_classified_capabilities(&mut latest, vec![routed], false),
        (true, true)
    );
}

#[tokio::test]
async fn startup_refresh_retains_fallbacks_and_skips_disabled_or_already_refreshed_addons() {
    let valid = r#"{"name":"Updated","resources":["meta","subtitles"],"types":["movie"],"idPrefixes":["kitsu:"],"catalogs":[{"type":"movie","id":"new"}],"behaviorHints":{"configurationRequired":true}}"#;
    for (status, body, refresh_classified) in [
        (200, valid, true),
        (200, "{}", true),
        (200, "invalid", true),
        (503, "{}", true),
        (200, valid, false),
    ] {
        let server = crate::test_helpers::TestHttpServer::new(vec![(status, body, None)]);
        let addon = AddonConfig {
            url: server.url.clone(),
            ..crate::test_helpers::classified_cinemeta_addon()
        };
        for (candidate, refresh) in [
            (addon.clone(), false),
            (
                AddonConfig {
                    capabilities: None,
                    ..addon.clone()
                },
                true,
            ),
            (
                AddonConfig {
                    enabled: false,
                    ..addon.clone()
                },
                true,
            ),
        ] {
            assert!(
                refresh_installed_addon_capabilities(vec![candidate], refresh)
                    .await
                    .is_empty()
            );
        }
        let mut candidate = addon.clone();
        if !refresh_classified {
            candidate.capabilities = None;
        }
        let fetched =
            refresh_installed_addon_capabilities(vec![candidate], refresh_classified).await;
        // The skipped candidates sent nothing; the refreshed one sent exactly one request.
        assert_eq!(server.finish(), ["/manifest.json"]);
        let mut latest = vec![addon.clone()];
        let success = status == 200 && body == valid;
        assert_eq!(
            merge_classified_capabilities(&mut latest, fetched, false).0,
            success
        );
        let expected = if success {
            AddonConfig {
                capabilities: Some(
                    crate::providers::addon_manifest::parse_addon_manifest(valid.as_bytes())
                        .unwrap(),
                ),
                ..addon
            }
        } else {
            addon
        };
        assert_eq!(latest, vec![expected]);
    }
    let offline = AddonConfig {
        url: "http://127.0.0.1:0".into(),
        ..crate::test_helpers::classified_cinemeta_addon()
    };
    let fetched = refresh_installed_addon_capabilities(vec![offline.clone()], true).await;
    let mut latest = vec![offline.clone()];
    assert!(!merge_classified_capabilities(&mut latest, fetched, false).0);
    assert_eq!(latest, vec![offline]);
}

#[tokio::test]
async fn unreachable_addon_links_fail_installation_without_exposing_credentials() {
    let error = fetch_addon_manifest_snapshot(
        CLASSIFY_CLIENT.as_ref().unwrap(),
        "http://127.0.0.1:0/config?token=private-value",
        true,
    )
    .await
    .unwrap_err();
    assert!(error.contains("Failed to reach addon"));
    assert!(!error.contains("private-value"));
}

#[test]
fn addon_link_replacement_preserves_identity_position_and_enabled_state() {
    let mut addons = resolve_addon_configs(Some(vec![
        AddonConfig {
            url: "https://original.example".into(),
            enabled: false,
            capabilities: Some(crate::test_helpers::cinemeta_manifest()),
            ..test_addon("original", "Original")
        },
        AddonConfig {
            url: "https://other.example".into(),
            ..test_addon("other", "Other")
        },
    ]));
    let before = addons.clone();
    let replace = |id: &str, url: &str| AddonConfigsOp::ReplaceUrl {
        id: id.into(),
        url: url.into(),
    };
    let pinned_id = &before[0].id;
    let other = before.last().unwrap();
    for action in [
        replace(pinned_id, "https://new.example/manifest.json"),
        replace("original", &other.url),
        replace("original", "https://new.example/configure"),
    ] {
        assert!(apply_addon_configs_op(&mut addons, action, "").is_err());
        assert_eq!(addons, before);
    }
    let original = addons.iter().find(|addon| addon.id == "original").unwrap();
    assert!(
        inspect_addon_url_against(&original.url, &addons, Some("original"))
            .duplicate_of
            .is_none()
    );
    assert!(!apply_addon_configs_op(
        &mut addons,
        replace("original", "https://original.example/manifest.json"),
        "",
    )
    .unwrap());
    assert_eq!(addons, before);

    assert!(apply_addon_configs_op(
        &mut addons,
        replace(
            "original",
            "https://new.example/path/manifest.json?key=config"
        ),
        "",
    )
    .unwrap());
    assert!(addons
        .iter()
        .map(|addon| &addon.id)
        .eq(before.iter().map(|addon| &addon.id)));
    let updated = addons.iter().find(|addon| addon.id == "original").unwrap();
    assert_eq!(updated.url, "https://new.example/path?key=config");
    assert!(!updated.enabled);
    assert!(updated.needs_classification());
}

#[test]
fn addon_url_inspection_matches_the_save_normalizer() {
    let installed = [AddonConfig {
        url: "https://addon.example/abc".to_string(),
        ..test_addon("addon-1", "Addon Source")
    }];

    assert_eq!(
        inspect_addon_url_against("   ", &installed, None),
        AddonUrlInspection::default()
    );
    assert!(
        inspect_addon_url_against("ftp://addon.example", &installed, None)
            .error
            .is_some()
    );

    let duplicate = inspect_addon_url_against(
        "stremiro://addon.example/abc/manifest.json/",
        &installed,
        None,
    );
    assert_eq!(
        duplicate.display_url.as_deref(),
        Some("https://addon.example/•••")
    );
    assert_eq!(
        duplicate.normalized_url.as_deref(),
        Some("https://addon.example/abc")
    );
    assert_eq!(duplicate.duplicate_of.as_deref(), Some("Addon Source"));
    assert!(!duplicate.configure_page);
    let value = serde_json::to_value(&duplicate).unwrap();
    assert_eq!(value["displayUrl"], "https://addon.example/•••");
    assert!(value.get("valid").is_none());
    assert!(value.get("normalizedUrl").is_none());

    let private = inspect_addon_url_against(
        "stremiro://addon.example/AbCdEfGhIjKlMnOpQrStUvWxYz012345/manifest.json?token=sekrit",
        &installed,
        None,
    );
    assert_eq!(
        private.display_url.as_deref(),
        Some("https://addon.example/•••?•••")
    );
    let serialized = serde_json::to_string(&private).unwrap();
    assert!(!serialized.contains("AbCdEfGhIjKlMnOpQrStUvWxYz012345"));
    assert!(!serialized.contains("sekrit"));
    assert!(!serialized.contains("normalizedUrl"));

    let private = inspect_addon_url_against(
        "https://addon.example/stream/setup/demo-secret.json?demo-key=value",
        &installed,
        None,
    );
    assert_eq!(
        private.display_url.as_deref(),
        Some("https://addon.example/•••/•••/•••?•••")
    );

    let configure = inspect_addon_url_against("https://addon.example/Configure/", &installed, None);
    assert!(configure.display_url.is_none());
    assert!(configure.configure_page);
    assert_eq!(configure.duplicate_of, None);

    let too_long = format!(
        "https://addon.example/{}",
        "a".repeat(MAX_ADDON_URL_INPUT_CHARS)
    );
    assert!(inspect_addon_url_against(&too_long, &installed, None)
        .error
        .is_some());
}
