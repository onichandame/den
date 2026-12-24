//! Run with `cargo test --test search_cli -- --ignored` to exercise the real worker.
#![cfg(all(unix, feature = "bekko"))]

use std::{
    fs,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Command, Stdio},
};

fn run(root: &Path, program: &str, args: &[&str]) -> String {
    // The automatically started worker inherits stderr and outlives the client.
    let out = Command::new(program)
        .args(args)
        .current_dir(root)
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}: {}", out.status);
    String::from_utf8(out.stdout).unwrap()
}

const DEN: &str = env!("CARGO_BIN_EXE_den");

#[test]
#[ignore = "uses the pinned Bekko model and ONNX Runtime, downloading them if absent"]
fn search_formats_use_the_same_indexed_git_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = "docs/decisions.md";
    let source = include_str!("../docs/decisions.md");
    let query = "The pre-commit integration must read the exact staged blob";
    run(root, "git", &["init", "-q"]);
    fs::write(
        root.join(".gitattributes"),
        include_str!("../.gitattributes"),
    )
    .unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join(path), source).unwrap();
    run(root, "git", &["add", ".gitattributes", path]);
    fs::write(root.join(path), "This edit has not been staged.").unwrap();

    run(root, DEN, &["index", "--staged"]);
    let dirty = run(root, DEN, &["search", query, "--json"]);
    fs::write(root.join(path), source).unwrap();
    let text = run(root, DEN, &["search", query]);
    let compact = run(root, DEN, &["search", query, "--compact"]);
    let full = run(root, DEN, &["search", query, "--full"]);
    let debug = run(root, DEN, &["search", query, "--debug"]);
    let json = run(root, DEN, &["search", query, "--json"]);
    // Simulate a downstream reader exiting early without racing a real `head` process.
    let (writer, reader) = UnixStream::pair().unwrap();
    drop(reader);
    let closed = Command::new(DEN)
        .args(["search", query, "--debug"])
        .current_dir(root)
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .status()
        .unwrap();
    run(root, DEN, &["daemon", "stop"]);

    assert!(closed.success(), "closed output stream: {closed}");
    let dirty: serde_json::Value = serde_json::from_str(&dirty).unwrap();
    assert_eq!(dirty["stale_paths"], serde_json::json!([path]));
    assert_eq!(dirty["results"], serde_json::json!([]));
    let response: serde_json::Value = serde_json::from_str(&json).unwrap();
    let file = &response["results"][0];
    assert_eq!(file["path"], path);
    let hits = file["passages"].as_array().unwrap();
    assert!(hits
        .iter()
        .any(|hit| hit["text"].as_str().unwrap().contains(query)));
    for output in [&text, &compact, &full, &debug, &json] {
        assert!(!output.contains('\x1b'), "terminal escape on a pipe");
    }
    // Complete modes must ask the worker for original ranges, not four-line previews.
    for hit in hits {
        let start = hit["start_byte"].as_u64().unwrap() as usize;
        let end = hit["end_byte"].as_u64().unwrap() as usize;
        let original = &source[start..end];
        assert_eq!(hit["text"], original);
        assert!(
            full.contains(original),
            "missing full passage {start}..{end}"
        );
        assert!(
            debug.contains(original),
            "missing debug passage {start}..{end}"
        );
        for key in ["file_hash", "chunk_hash"] {
            let hash = hit[key].as_str().unwrap();
            assert!(debug.contains(hash));
            assert!(!full.contains(hash));
        }
    }
    let line = source.lines().position(|s| s.contains(query)).unwrap() + 1;
    assert_eq!(compact.lines().count(), 1, "{compact}");
    assert!(compact.contains("den Decisions"));
    assert!(compact.contains(&format!("{path}:{line}")), "{compact}");
    assert!(!compact.contains("exact staged blob"));
    assert!(text.contains(&format!("{path}:{line}\n")), "{text}");
    assert!(text.contains("exact staged blob"), "{text}");
    assert!(!text.contains("distance="));
}
