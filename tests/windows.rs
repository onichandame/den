//! Native Windows checks, including the scope of the experimental CLI.
#![cfg(windows)]

#[cfg(feature = "bekko")]
use den::models::ModelStore;
use std::{fs, process::Command};

#[test]
fn installed_hook_uses_shell_compatible_executable_path() {
    let dir = tempfile::Builder::new()
        .prefix("den's 测试 ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let binary = root.join("den test.exe");
    fs::copy(env!("CARGO_BIN_EXE_den"), &binary).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "core.hooksPath", ".git/hooks"],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }
    let status = Command::new(&binary)
        .current_dir(root)
        .arg("install-hook")
        .status()
        .unwrap();
    assert!(status.success());
    let script = fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap();
    assert!(script.starts_with("#!/bin/sh\n"));
    assert!(!script.contains('\r'));
    assert!(!script.contains("//?/"));
    assert!(script.contains(r"den'\''s 测试 "));
    assert!(script.contains("/den test.exe' index --staged"));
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
