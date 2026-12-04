use serde_json::json;
use shell_projection_core::html_apps::{APP_IDENTIFIER, Store, platform_directory};
use std::ffi::OsString;

#[test]
fn the_data_directory_follows_the_platform_the_way_tauri_does() {
    let os = |v: &str| Some(OsString::from(v));
    let home = os("/home/u");
    let id = APP_IDENTIFIER;
    // macOS ignores XDG_DATA_HOME.
    let mac = format!("/home/u/Library/Application Support/{id}");
    assert_eq!(
        platform_directory(true, os("/xdg"), home.clone()),
        Some(mac.clone().into())
    );
    assert_eq!(
        platform_directory(true, None, home.clone()),
        Some(mac.into())
    );
    // Elsewhere an absolute XDG_DATA_HOME wins; empty, relative or unset
    // falls back to ~/.local/share.
    assert_eq!(
        platform_directory(false, os("/xdg"), home.clone()),
        Some(format!("/xdg/{id}").into())
    );
    for xdg in [None, os(""), os("relative/dir")] {
        assert_eq!(
            platform_directory(false, xdg, home.clone()),
            Some(format!("/home/u/.local/share/{id}").into())
        );
    }
    // XDG_DATA_HOME alone is enough; with no base at all there is no answer.
    assert_eq!(
        platform_directory(false, os("/xdg"), None),
        Some(format!("/xdg/{id}").into())
    );
    assert_eq!(platform_directory(false, None, None), None);
    assert_eq!(platform_directory(true, os("/xdg"), os("")), None);
    // A relative HOME would name a different folder (and lock file) for every
    // launch directory: no answer, with or without a relative XDG_DATA_HOME.
    for mac in [true, false] {
        assert_eq!(platform_directory(mac, None, os("relative/home")), None);
        assert_eq!(
            platform_directory(mac, os("also/relative"), os("./h")),
            None
        );
    }
}

#[test]
fn html_catalog_is_shared_revisioned_and_does_not_persist_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().into());
    assert!(store.list().unwrap().is_empty());
    let definition = json!({"name":"Dashboard","html":"<h1>Hi</h1>","targets":{"far":"Remote"}});
    let saved = store.dispatch("app_install", json!({"definition":definition,"bindings":{"far":{"type":"ssh","host":"board","username":"root","password":"secret-value","passphrase":"secret-phrase","port":22}}})).unwrap();
    let reader = Store(directory.path().into());
    assert_eq!(reader.list().unwrap().len(), 1);
    let raw = std::fs::read_to_string(directory.path().join("html-apps.json")).unwrap();
    assert!(!raw.contains("secret-"));
    assert!(!raw.contains("generation"));
    let updated = reader.dispatch("app_update", json!({"id":saved["id"],"revision":1,"definition":definition,"bindings":saved["bindings"]})).unwrap();
    assert_eq!(updated["revision"], 2);
    assert!(
        store
            .dispatch(
                "app_update",
                json!({"id":saved["id"],"revision":1,"definition":definition})
            )
            .unwrap_err()
            .starts_with("CONFLICT:")
    );
    assert!(
        store
            .dispatch("app_remove", json!({"id":saved["id"],"revision":1}))
            .is_err()
    );
    store
        .dispatch("app_remove", json!({"id":saved["id"],"revision":2}))
        .unwrap();
    assert!(reader.list().unwrap().is_empty());
    std::fs::write(directory.path().join("html-apps.json"), "broken").unwrap();
    assert!(
        store
            .dispatch("app_install", json!({"definition":definition}))
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("html-apps.json")).unwrap(),
        "broken"
    );
}

#[test]
fn unbound_apps_have_no_default_machine_and_bad_aliases_are_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().into());
    let definition =
        json!({"name":"Unbound","html":"<h1>Waiting</h1>","targets":{"device":"Device"}});
    let saved = store
        .dispatch("app_install", json!({"definition":definition}))
        .unwrap();
    assert_eq!(saved["bindings"], json!({}));
    assert!(
        store
            .dispatch(
                "app_install",
                json!({"definition":definition,"bindings":{"wrong":{"type":"local"}}})
            )
            .is_err()
    );
    assert!(
        store
            .dispatch(
                "app_validate",
                json!({"definition":{"name":"bad","html":"","targets":{"bad alias":"Device"}}})
            )
            .is_err()
    );
}
