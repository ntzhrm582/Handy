//! Puts the local model's libraries where the installer takes them from.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let folder = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("transcribe-libs");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();

    // The library and its loadable backends, from transcribe-cpp's own build.
    let mut found = 0;
    for name in [
        "DEP_TRANSCRIBE_CPP_RUNTIME_DIR",
        "DEP_TRANSCRIBE_CPP_MODULE_DIR",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        if let Some(source) = env::var_os(name) {
            println!("cargo:rerun-if-changed={}", Path::new(&source).display());
            found += copy_dlls(Path::new(&source), &folder, &[""]);
        }
    }
    assert!(found > 0, "transcribe-cpp built no libraries to ship");

    // The Visual C++ runtime they need, for computers without it. The release
    // workflow sets this.
    println!("cargo:rerun-if-env-changed=HANDY_VC_REDIST_DIRS");
    if let Some(sources) = env::var_os("HANDY_VC_REDIST_DIRS") {
        for source in env::split_paths(&sources) {
            copy_dlls(&source, &folder, &["msvcp140", "vcruntime140", "vcomp140"]);
        }
        for name in ["msvcp140.dll", "vcruntime140.dll", "vcomp140.dll"] {
            assert!(folder.join(name).exists(), "{name} is missing");
        }
    }

    tauri_build::build()
}

fn copy_dlls(source: &Path, folder: &Path, prefixes: &[&str]) -> usize {
    let mut copied = 0;
    for entry in fs::read_dir(source).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.ends_with(".dll") && prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            fs::copy(entry.path(), folder.join(&name)).unwrap();
            copied += 1;
        }
    }
    copied
}
