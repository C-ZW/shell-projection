use serde_json::json;
use shell_projection_core::{
    app_state::*,
    custom_apps::*,
    store::{ConnectionStore, profile_id},
};
use std::collections::BTreeMap;
fn app() -> SavedApp {
    let mut definition =
        parse_definition(include_bytes!("../../../examples/custom-apps/log.json")).unwrap();
    definition.inputs.push(
        serde_json::from_value(json!({"id":"password","label":"Password","kind":"password"}))
            .unwrap(),
    );
    definition.inputs.push(
        serde_json::from_value(
            json!({"id":"temporary","label":"Temporary","kind":"text","remember":false}),
        )
        .unwrap(),
    );
    SavedApp {
        id: "2f1be063-99e6-43bd-bce1-5ff17ae0baf6".into(),
        revision: 1,
        definition,
    }
}
#[test]
fn connection_identity_survives_restart_and_distinguishes_ports_and_users() {
    let root = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(root.path());
    let a = json!({"type":"ssh","host":"HOST.example","port":22,"username":"root","label":"Device","password":"never-save"});
    let first = store.save_profile(&a).unwrap();
    let updated=store.save_profile(&json!({"type":"ssh","host":"host.example","port":"22","username":"root","label":"Renamed","auth":"key","keyPath":"/new/key"})).unwrap();
    assert_eq!(first["id"], updated["id"]);
    let other=store.save_profile(&json!({"type":"ssh","host":"host.example","port":2222,"username":"root","label":"Device"})).unwrap();
    assert_ne!(first["id"], other["id"]);
    assert_ne!(
        profile_id(&a).unwrap(),
        profile_id(&json!({"type":"ssh","host":"HOST.example","username":"admin"})).unwrap()
    );
    let saved = ConnectionStore::new(root.path()).read().unwrap();
    assert_eq!(saved.profiles.len(), 2);
    assert!(
        !std::fs::read_to_string(root.path().join("connections.json"))
            .unwrap()
            .contains("never-save")
    );
}
#[test]
fn legacy_connection_settings_get_stable_ids_without_losing_host_pins() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("connections.json"),
        serde_json::to_vec(
            &json!({"profiles":[{"type":"local","label":"Mac"}],"hosts":{"server":"fingerprint"}}),
        )
        .unwrap(),
    )
    .unwrap();
    let store = ConnectionStore::new(root.path());
    let first = store.read().unwrap();
    let second = store.read().unwrap();
    assert_eq!(first.profiles[0]["id"], second.profiles[0]["id"]);
    assert_eq!(second.hosts["server"], "fingerprint");
    assert!(
        std::fs::read_to_string(root.path().join("connections.json"))
            .unwrap()
            .contains("profile-")
    );
}
#[test]
fn user_state_round_trips_without_secrets_or_output() {
    let root = tempfile::tempdir().unwrap();
    let app = app();
    let store = AppStateStore::new(root.path());
    let prefs = Preferences {
        bindings: BTreeMap::from([("device".into(), "local".into())]),
        parameters: BTreeMap::from([
            ("path".into(), "/tmp/user.log".into()),
            ("lines".into(), "17".into()),
            ("password".into(), "must-not-persist".into()),
            ("temporary".into(), "ephemeral-value".into()),
        ]),
        auto_refresh: true,
        refresh_seconds: 11,
    };
    store.save(&app, prefs).unwrap();
    let (loaded, changed) = AppStateStore::new(root.path()).load(&app).unwrap();
    assert!(!changed);
    assert_eq!(loaded.parameters["path"], "/tmp/user.log");
    assert_eq!(loaded.refresh_seconds, 11);
    assert!(loaded.auto_refresh);
    let raw = std::fs::read_to_string(root.path().join("app-state.json")).unwrap();
    assert!(!raw.contains("must-not-persist"));
    assert!(!raw.contains("ephemeral-value"));
    assert!(!raw.contains("stdout"));
    assert!(!raw.contains("generation"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(root.path().join("app-state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
#[test]
fn changed_schema_drops_removed_changed_and_sensitive_fields_and_pauses_auto() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app();
    let store = AppStateStore::new(root.path());
    store
        .save(
            &app,
            Preferences {
                parameters: BTreeMap::from([
                    ("path".into(), "previous-path".into()),
                    ("lines".into(), "100".into()),
                ]),
                auto_refresh: true,
                refresh_seconds: 5,
                ..Default::default()
            },
        )
        .unwrap();
    app.revision += 1;
    app.definition.inputs[0].sensitive = true;
    app.definition.inputs[1].kind = InputKind::Text;
    let (loaded, changed) = store.load(&app).unwrap();
    assert!(changed);
    assert!(loaded.parameters.is_empty());
    assert!(!loaded.auto_refresh);
    assert!(
        !std::fs::read_to_string(root.path().join("app-state.json"))
            .unwrap()
            .contains("previous-path")
    );
}
#[test]
fn moving_current_connection_never_retargets_a_saved_binding() {
    let a = profile_id(&json!({"type":"ssh","host":"a","username":"root"})).unwrap();
    let b = profile_id(&json!({"type":"ssh","host":"b","username":"root"})).unwrap();
    assert!(require_profile(&a, &a).is_ok());
    assert!(require_profile(&a, &b).is_err());
    assert!(require_profile("connected", &a).is_err());
    let root = tempfile::tempdir().unwrap();
    let store = AppStateStore::new(root.path());
    assert!(
        store
            .save(
                &app(),
                Preferences {
                    bindings: BTreeMap::from([("device".into(), "connected".into())]),
                    refresh_seconds: 5,
                    ..Default::default()
                }
            )
            .is_err()
    );
}
#[test]
fn corrupt_preferences_are_not_overwritten_and_reset_removes_only_one_app() {
    let root = tempfile::tempdir().unwrap();
    let store = AppStateStore::new(root.path());
    let app = app();
    store
        .save(
            &app,
            Preferences {
                refresh_seconds: 5,
                ..Default::default()
            },
        )
        .unwrap();
    store.remove(&app.id).unwrap();
    assert!(store.load(&app).unwrap().0.bindings.is_empty());
    std::fs::write(root.path().join("app-state.json"), "corrupt").unwrap();
    assert!(
        store
            .save(
                &app,
                Preferences {
                    refresh_seconds: 5,
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("app-state.json")).unwrap(),
        "corrupt"
    );
}
