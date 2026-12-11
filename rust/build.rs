//! Generate the embedded webroot table for `src/webserver.rs`.
//! Walks `rust/webroot/` and emits an `asset_for(path)` function whose arms
//! `include_bytes!` each file, so the landing page ships inside the binary.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, base, out);
        } else if path.is_file() {
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let url = format!(
                "/{}",
                rel.to_string_lossy().replace('\\', "/")
            );
            out.insert(url, path);
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let webroot = manifest_dir.join("webroot");
    println!("cargo:rerun-if-changed={}", webroot.display());

    let mut assets = BTreeMap::new();
    walk(&webroot, &webroot, &mut assets);

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut code = String::from(
        "pub fn asset_for(path: &str) -> Option<&'static [u8]> {\n    Some(match path {\n",
    );
    for (url, abs) in &assets {
        code.push_str(&format!(
            "        {:?} => include_bytes!({:?}),\n",
            url,
            abs.to_string_lossy().replace('\\', "/")
        ));
        println!("cargo:rerun-if-changed={}", abs.display());
    }
    code.push_str("        _ => return None,\n    })\n}\n");
    std::fs::write(out_dir.join("webroot.rs"), code).expect("write webroot.rs");
}
