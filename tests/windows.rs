//! Native Windows ONNX Runtime checks.
#![cfg(all(windows, feature = "bekko"))]

use den::models::ModelStore;
use std::fs;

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
