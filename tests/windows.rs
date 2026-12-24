//! Native Windows checks, including the scope of the experimental CLI.
#![cfg(windows)]

use den::models::ModelStore;
use std::{fs, process::Command};

#[test]
fn unsupported_commands_fail_before_touching_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["install-hook"][..],
        &["index"],
        &["search", "test"],
        &["daemon", "start"],
        &["daemon", "stop"],
        &["daemon", "status"],
        &["status"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_den"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains("only model commands"), "{args:?}: {stderr}");
    }
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[cfg(feature = "bekko")]
#[test]
#[ignore = "downloads the native ONNX Runtime from GitHub Releases"]
fn windows_runtime_loads() {
    let dir = tempfile::tempdir().unwrap();
    let store = ModelStore::new(Some(dir.path())).unwrap();
    let other_arch = if cfg!(target_arch = "aarch64") {
        "x64"
    } else {
        "arm64"
    };
    let other = dir
        .path()
        .join(format!("runtime/onnxruntime-win-{other_arch}-1.22.0/lib"));
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("onnxruntime.dll"), b"wrong architecture").unwrap();
    assert!(store.runtime().is_err());
    let dll = store.ensure_runtime().unwrap().canonicalize().unwrap();
    assert_eq!(store.ensure_runtime().unwrap(), dll);
    assert!(ort::init_from(dll.to_str().unwrap()).commit().unwrap());
    assert!(!ort::info().is_empty());
}
