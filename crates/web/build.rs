//! Embeds the built UI (`dist-web`, from `npm run build:frontend`) and the web
//! transport (`src/renderer/transport-web.js`) into the binary.
//!
//! `index.html` gets `<script src="transport-web.js"></script>` inserted before
//! its one `<script src="bridge.js"></script>`; the build fails if that anchor
//! does not occur exactly once while `dist-web/index.html` exists. Without
//! `dist-web/index.html` (the lint gate runs with an empty `dist-web`) the table
//! is empty and the server answers 503 for the UI.
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const ANCHOR: &str = r#"<script src="bridge.js"></script>"#;
const INSERTED: &str =
    r#"<script src="transport-web.js"></script><script src="bridge.js"></script>"#;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../..");
    let dist = root.join("dist-web");
    let transport = root.join("src/renderer/transport-web.js");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed={}", transport.display());

    let mut files = Vec::new();
    let index = dist.join("index.html");
    if index.is_file() {
        collect(&dist, &dist, &mut files);
        files.sort();
    }
    let mut table = String::from("pub static ASSETS: &[(&str, &[u8])] = &[\n");
    for relative in &files {
        let source = dist.join(relative);
        let embedded = if relative == "index.html" {
            let html = fs::read_to_string(&source).expect("read dist-web/index.html");
            let count = html.matches(ANCHOR).count();
            if count != 1 {
                panic!(
                    "dist-web/index.html must contain {ANCHOR} exactly once (found {count}); \
                     the web transport is inserted before it"
                );
            }
            let target = out.join("index.html");
            fs::write(&target, html.replacen(ANCHOR, INSERTED, 1)).expect("write index.html");
            target
        } else {
            source
        };
        writeln!(
            table,
            "    ({:?}, include_bytes!({:?})),",
            format!("/{relative}"),
            canonical(&embedded)
        )
        .unwrap();
    }
    if !files.is_empty() {
        writeln!(
            table,
            "    (\"/transport-web.js\", include_bytes!({:?})),",
            canonical(&transport)
        )
        .unwrap();
    }
    table.push_str("];\n");
    fs::write(out.join("assets.rs"), table).expect("write assets.rs");
}

fn canonical(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .to_string_lossy()
        .into_owned()
}

/// Every regular file under `dir`, as `/`-separated paths relative to `base`.
/// `transport-web.js` is never taken from `dist-web` (the frontend build skips it).
fn collect(base: &Path, dir: &Path, files: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("read dist-web") {
        let path = entry.expect("read dist-web").path();
        // Hidden files (.DS_Store and the like) are not part of the UI.
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| name.starts_with('.'))
        {
            continue;
        }
        if path.is_dir() {
            collect(base, &path, files);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(base)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_str().expect("UTF-8 file name in dist-web"))
                .collect::<Vec<_>>()
                .join("/");
            if relative != "transport-web.js" {
                files.push(relative);
            }
        }
    }
}
