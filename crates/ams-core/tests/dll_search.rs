//! A library planted in the current folder or on PATH must never be loaded
//! for the inference runtime.
//!
//! Builds tiny libraries with rustc: a "probe" (standing in for
//! onnxruntime.dll) that imports a "dependency" by name, and copies of the
//! dependency planted in the current folder and in a PATH folder. Each case
//! uses its own pair of names, because a library that is loaded once is
//! reused by name for the rest of the process. Its own test file: it changes
//! the process's current folder and PATH.
#![cfg(windows)]

use ams_core::integrity;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GetModuleFileNameW(module: isize, buf: *mut u16, size: u32) -> u32;
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn rustc(source: &str, out: &Path) {
    let src = out.with_extension("rs");
    std::fs::write(&src, source).unwrap();
    let status = Command::new("rustc")
        .args(["--crate-type", "cdylib", "--edition", "2021", "-C", "opt-level=0", "-C", "debuginfo=0", "-o"])
        .arg(out)
        .arg(&src)
        .status()
        .expect("rustc");
    assert!(status.success(), "building {}", out.display());
}

/// The probe library `probe_<case>.dll`, importing `dep_<case>.dll`.
fn probe(case: &str, dir: &Path) -> PathBuf {
    let out = dir.join(format!("probe_{case}.dll"));
    rustc(
        &format!("#[link(name = \"dep_{case}\", kind = \"raw-dylib\")] extern \"C\" {{ fn dep_{case}() -> u32; }}\n#[no_mangle] pub extern \"C\" fn probe_{case}() -> u32 {{ unsafe {{ dep_{case}() }} }}\n"),
        &out,
    );
    out
}

fn dependency(case: &str, dir: &Path) -> PathBuf {
    let out = dir.join(format!("dep_{case}.dll"));
    rustc(&format!("#[no_mangle] pub extern \"C\" fn dep_{case}() -> u32 {{ 7 }}\n"), &out);
    out
}

/// Where the loaded `dep_<case>.dll` came from.
fn loaded_from(case: &str) -> Option<PathBuf> {
    let name = wide(std::ffi::OsStr::new(&format!("dep_{case}.dll")));
    // SAFETY: NUL-terminated name; the buffer is as long as the size given.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module == 0 {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
}

fn plain_load(path: &Path) -> bool {
    let name = wide(path.as_os_str());
    // SAFETY: NUL-terminated path; what the ONNX Runtime binding does.
    unsafe { LoadLibraryExW(name.as_ptr(), 0, 0) != 0 }
}

#[test]
fn planted_libraries_in_the_current_folder_and_on_path_are_never_loaded() {
    let base = std::env::var_os("TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let temp = tempfile::tempdir_in(base).unwrap();
    let (build, lib, cwd, on_path) = (temp.path().join("build"), temp.path().join("lib"), temp.path().join("cwd"), temp.path().join("pathdir"));
    for d in [&build, &lib, &cwd, &on_path] {
        std::fs::create_dir_all(d).unwrap();
    }
    let cases = ["ctl", "plain", "safe"];
    for case in cases {
        let built_probe = probe(case, &build);
        std::fs::copy(&built_probe, lib.join(built_probe.file_name().unwrap())).unwrap();
        let built_dep = dependency(case, &build);
        // Planted: in the current folder and on PATH, never next to the probe.
        std::fs::copy(&built_dep, cwd.join(built_dep.file_name().unwrap())).unwrap();
        std::fs::copy(&built_dep, on_path.join(built_dep.file_name().unwrap())).unwrap();
    }
    std::env::set_current_dir(&cwd).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut joined = on_path.clone().into_os_string();
    joined.push(";");
    joined.push(&path);
    std::env::set_var("PATH", &joined);
    let same = |a: &Path, b: &Path| std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap();

    // Without any protection, Windows takes the dependency from the current
    // folder: the planting works.
    assert!(plain_load(&lib.join("probe_ctl.dll")));
    let from = loaded_from("ctl").expect("loaded");
    assert!(same(&from, &cwd.join("dep_ctl.dll")), "control case came from {}", from.display());

    // What main() does first: the current folder no longer counts.
    assert!(integrity::harden_library_search());
    assert!(plain_load(&lib.join("probe_plain.dll")));
    let from = loaded_from("plain").expect("loaded");
    assert!(same(&from, &on_path.join("dep_plain.dll")), "after hardening a plain load still uses PATH: {}", from.display());

    // How the runtime is loaded: only its own folder and System32. With the
    // dependency only in the planted places, loading fails (126) …
    assert_eq!(integrity::load_library(&lib.join("probe_safe.dll")), Err(126));
    assert!(loaded_from("safe").is_none(), "neither planted copy was loaded");
    // … and with the genuine copy next to it, that one is used, also while
    // the library is pinned against being swapped.
    std::fs::copy(build.join("dep_safe.dll"), lib.join("dep_safe.dll")).unwrap();
    let pinned = integrity::pin(&lib.join("probe_safe.dll")).unwrap();
    assert!(integrity::load_library(&lib.join("probe_safe.dll")).is_ok());
    drop(pinned);
    let from = loaded_from("safe").expect("loaded");
    assert!(same(&from, &lib.join("dep_safe.dll")), "came from {}", from.display());
    std::env::set_var("PATH", path);
}
