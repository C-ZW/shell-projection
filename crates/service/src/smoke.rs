//! UI test support shared by the front ends (debug builds only): the scenario
//! bundle a test page evaluates, and the progress log. The scenario files stay
//! in `src-tauri/src/smoke*.js`.
use std::path::Path;

/// The scenario bundle for the test root: shared helpers plus the one scenario
/// the root's marker files select. The front end evaluates its own progress
/// prelude separately first, so a scenario that fails to parse is still reported.
pub fn scenario_script(root: &Path) -> String {
    format!(
        "window.__smokeRoot = {}; window.__smokeWebUrl = {}; window.__smokeI18nIsolationProbe = {};\n{}\n{}\n{}\n{}\nwindow.__smokeLoaded = true;",
        serde_json::to_string(&root.to_string_lossy()).unwrap(),
        serde_json::to_string(
            &std::fs::read_to_string(root.join("web-url.txt")).unwrap_or_default()
        )
        .unwrap(),
        root.join("i18n-isolation-probe").exists(),
        include_str!("../../../src-tauri/src/smoke_html.js"),
        include_str!("../../../src-tauri/src/smoke_history.js"),
        include_str!("../../../src-tauri/src/smoke_console_log.js"),
        if root.join("i18n-mode").exists() {
            include_str!("../../../src-tauri/src/smoke_i18n.js")
        } else if root.join("html-agent.json").exists() {
            include_str!("../../../src-tauri/src/smoke_html_agent.js")
        } else if root.join("serial-desktop.json").exists() {
            include_str!("../../../src-tauri/src/smoke_serial_desktop.js")
        } else if root.join("devices.json").exists() {
            include_str!("../../../src-tauri/src/smoke_devices.js")
        } else if root.join("web-scenario").exists() {
            include_str!("../../../src-tauri/src/smoke_web.js")
        } else if root.join("restore-phase").exists() {
            include_str!("../../../src-tauri/src/smoke_restore.js")
        } else {
            include_str!("../../../src-tauri/src/smoke.js")
        }
    )
}

/// Appends one line to `<root>/progress.log`.
pub fn log(root: &Path, line: &str) {
    use std::io::Write;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("progress.log"))
    {
        let line: String = line.chars().take(2000).collect();
        // One write per line keeps concurrent appends from interleaving.
        let _ = file.write_all(format!("{millis} {}\n", line.replace('\n', " | ")).as_bytes());
    }
}
