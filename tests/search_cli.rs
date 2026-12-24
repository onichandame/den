//! Run with `cargo test --test search_cli -- --ignored` to exercise the real worker.
#![cfg(all(any(unix, windows), feature = "bekko"))]

use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const DEN: &str = env!("CARGO_BIN_EXE_den");

fn command(root: &Path, program: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(root);
    eprintln!("> {cmd:?}");
    cmd
}

fn capture(stream: impl io::Read + Send + 'static) -> mpsc::Receiver<io::Result<String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(io::read_to_string(stream));
    });
    rx
}

fn run(root: &Path, program: &str, args: &[&str]) -> String {
    // Drain both streams concurrently. Even a cold start may take minutes,
    // but after the CLI exits its caller must see EOF with the worker alive.
    let mut child = command(root, program, args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = capture(child.stdout.take().unwrap());
    let stderr = capture(child.stderr.take().unwrap());
    let status = child.wait().unwrap();
    let read = |name: &str, stream: mpsc::Receiver<io::Result<String>>| {
        stream
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|e| {
                panic!("{program} {args:?} exited ({status}) without {name} EOF: {e}")
            })
            .unwrap()
    };
    let stderr = read("stderr", stderr);
    assert!(status.success(), "{program} {args:?}: {status}\n{stderr}");
    read("stdout", stdout)
}

fn assert_stopped(root: &Path) {
    let status = command(root, DEN, &["status"]).output().unwrap();
    assert!(
        !status.status.success(),
        "unexpected running worker at {root:?}"
    );
}

// Clean up the test worker even if a CLI assertion fails.
struct Worker<'a>(&'a Path);

impl Drop for Worker<'_> {
    fn drop(&mut self) {
        let _ = command(self.0, DEN, &["daemon", "stop"]).output();
    }
}

#[test]
fn invalid_project_reference_reports_the_child_error() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    run(root, "git", &["init", "-q"]);
    fs::create_dir(root.join(".den")).unwrap();
    fs::write(root.join(".den/model.json"), "invalid").unwrap();
    let out = command(root, DEN, &["index"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("model"), "{stderr}");
    assert_stopped(root);
}

#[test]
#[ignore = "uses the pinned Bekko model and ONNX Runtime, downloading them if absent"]
fn search_formats_use_the_same_indexed_git_snapshot() {
    let dir = tempfile::Builder::new()
        .prefix("den 验收 ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let path = "docs/decisions.md";
    // Keep the bytes identical in Git and on disk, including on CRLF checkouts.
    let source = include_str!("../docs/decisions.md").replace("\r\n", "\n");
    let query = "The pre-commit integration must read the exact staged blob";
    run(root, "git", &["init", "-q"]);
    run(root, "git", &["config", "core.autocrlf", "false"]);
    let _worker = Worker(root);
    assert_stopped(root);
    fs::write(
        root.join(".gitattributes"),
        include_str!("../.gitattributes"),
    )
    .unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join(path), &source).unwrap();
    run(root, "git", &["add", ".gitattributes", path]);
    fs::write(root.join(path), "This edit has not been staged.").unwrap();

    let indexed = run(root, DEN, &["index", "--staged", "--json"]);
    let summary: serde_json::Value = serde_json::from_str(&indexed).unwrap();
    assert_eq!(summary["source"], "staged");
    assert_eq!(summary["files"], 1);
    assert_eq!(
        run(&root.join("docs"), DEN, &["daemon", "status"]).trim(),
        "ready"
    );
    let other = tempfile::tempdir().unwrap();
    run(other.path(), "git", &["init", "-q"]);
    assert_stopped(other.path());
    let dirty = run(root, DEN, &["search", query, "--json"]);
    fs::write(root.join(path), &source).unwrap();
    let text = run(root, DEN, &["search", query]);
    let compact = run(root, DEN, &["search", query, "--compact"]);
    let full = run(root, DEN, &["search", query, "--full"]);
    let debug = run(root, DEN, &["search", query, "--debug"]);
    let json = run(root, DEN, &["search", query, "--json"]);
    // Simulate a downstream reader exiting early without racing a real `head` process.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let closed = command(root, DEN, &["search", query, "--debug"])
        .stdout(Stdio::from(writer))
        .status()
        .unwrap();
    run(root, DEN, &["daemon", "stop"]);
    assert_stopped(root);

    check_restart(root, path, &source, query, &json);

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

fn check_restart(root: &Path, path: &str, source: &str, query: &str, json: &str) {
    // Kill our own foreground worker. The next client must recover from an
    // abandoned endpoint without requiring a manual cleanup or a new index.
    let mut child = command(root, DEN, &["daemon", "start", "--foreground"])
        .spawn()
        .unwrap();
    let mut probe = command(root, DEN, &["status"]);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("foreground worker exited early: {status}");
        }
        if probe.output().unwrap().status.success() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("foreground worker did not become ready");
        }
        thread::sleep(Duration::from_millis(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_stopped(root);

    // Race two cold clients. Both must retrieve the same persisted snapshot.
    thread::scope(|scope| {
        let search = || run(root, DEN, &["search", query, "--json"]);
        let concurrent = scope.spawn(search);
        assert_eq!(search(), json);
        assert_eq!(concurrent.join().unwrap(), json);
    });
    assert_eq!(run(root, DEN, &["status"]).trim(), "ready");
    let worktree = run(root, DEN, &["index", "--json"]);
    let summary: serde_json::Value = serde_json::from_str(&worktree).unwrap();
    assert_eq!(summary["source"], "worktree");
    assert_eq!(summary["unchanged"], 1);
    // An indexing error must reach the client without restarting the worker.
    fs::write(root.join(path), b"binary\0data").unwrap();
    let error = command(root, DEN, &["index"]).output().unwrap();
    assert!(!error.status.success());
    let stderr = String::from_utf8_lossy(&error.stderr);
    assert!(stderr.contains("binary content"), "{stderr}");
    fs::write(root.join(path), source).unwrap();
    assert_eq!(run(root, DEN, &["status"]).trim(), "ready");
    assert_eq!(run(root, DEN, &["search", query, "--json"]), json);
    run(root, DEN, &["daemon", "stop"]);
    assert_stopped(root);

    #[cfg(windows)]
    {
        run(root, DEN, &["daemon", "start"]);
        assert_eq!(run(root, DEN, &["status"]).trim(), "ready");
        run(root, DEN, &["daemon", "stop"]);
        assert_stopped(root);
    }
}
