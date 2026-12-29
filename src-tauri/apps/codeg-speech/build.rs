//! Where the engine comes as libraries beside the program (Linux, Windows
//! x64): tell the program to look for them in its own directory, and gather
//! them into `<target dir>/<profile>/codeg-speech-libs` for packaging.

use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // `transcribe-cpp` names its libraries only when it is not linked into
    // the program itself.
    let Some(runtime) = library_dir("DEP_TRANSCRIBE_CPP_RUNTIME_DIR") else {
        return;
    };
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }

    // OUT_DIR is `<profile>/build/<package>…/out`.
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let profile = out
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .expect("OUT_DIR is inside a build directory");
    let gathered = profile.join("codeg-speech-libs");
    let _ = fs::remove_dir_all(&gathered);
    fs::create_dir_all(&gathered).expect("create the libraries' directory");
    copy_libraries(&runtime, &gathered);
    if let Some(modules) = library_dir("DEP_TRANSCRIBE_CPP_MODULE_DIR") {
        copy_libraries(&modules, &gathered);
    }
}

fn library_dir(variable: &str) -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed={variable}");
    env::var_os(variable).map(PathBuf::from)
}

fn copy_libraries(from: &Path, to: &Path) {
    let entries = fs::read_dir(from).expect("read the engine's library directory");
    let paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    let mut copied = 0;
    for path in &paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // A versioned Linux library is there under three names, and loaded by
        // the middle one: `libx.so` → `libx.so.1` → `libx.so.1.2.3`.
        let wanted = if name.contains(".so.") {
            path.is_symlink() || !paths.iter().any(|link| leads_to(link, path))
        } else {
            name.ends_with(".dll") || (name.ends_with(".so") && !path.is_symlink())
        };
        if wanted {
            fs::copy(path, to.join(name)).expect("copy an engine library");
            copied += 1;
        }
    }
    assert!(copied > 0, "no engine libraries in {}", from.display());
}

fn leads_to(link: &Path, file: &Path) -> bool {
    link.is_symlink() && fs::canonicalize(link).ok() == fs::canonicalize(file).ok()
}
