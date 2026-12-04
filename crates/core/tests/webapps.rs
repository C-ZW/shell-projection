use shell_projection_core::webapps::{WebAppStore, web_url};
#[test]
fn accepts_web_addresses_and_rejects_privileged_schemes() {
    assert_eq!(
        web_url(" example.com/app ").unwrap().as_str(),
        "https://example.com/app"
    );
    assert_eq!(
        web_url("http://127.0.0.1:8080/").unwrap().port(),
        Some(8080)
    );
    for url in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,hello",
        "tauri://localhost",
        "https://user:secret@example.com",
        "http://tauri.localhost",
        "http://ipc.localhost",
        "http://htmlapp.localhost",
        "https://htmlapp.localhost:8443/x",
        "http://HTMLAPP.localhost./",
        "http://tauri.localhost./",
        "https://example.com\n/inject",
        "https:\\example.com",
    ] {
        assert!(web_url(url).is_err(), "accepted {url}");
    }
}
#[test]
fn catalog_persists_updates_and_removal_independent_of_targets() {
    let dir = tempfile::tempdir().unwrap();
    let store = WebAppStore::new(dir.path());
    let original = store.save(None, "", "example.com").unwrap();
    assert_eq!(original.name, "example.com");
    assert!(
        store
            .save(None, "Duplicate", "https://example.com/")
            .is_err()
    );
    let changed = store
        .save(Some(&original.id), "我的應用", "https://example.com/app")
        .unwrap();
    assert_eq!(changed.id, original.id);
    let reopened = WebAppStore::new(dir.path());
    assert_eq!(reopened.read().unwrap()[0].name, "我的應用");
    assert!(
        reopened
            .save(Some("missing"), "test", "https://test.example")
            .is_err()
    );
    reopened.remove(&original.id).unwrap();
    assert!(store.read().unwrap().is_empty());
    assert!(!dir.path().join("connections.json").exists());
}
#[test]
fn corrupt_catalog_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("web-apps.json");
    std::fs::write(&path, "corrupt").unwrap();
    assert!(
        WebAppStore::new(dir.path())
            .save(None, "test", "example.com")
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "corrupt");
}
