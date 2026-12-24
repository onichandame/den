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

#[cfg(unix)]
#[test]
fn a_listening_socket_is_not_proof_of_a_running_worker() {
    use std::os::unix::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, "git", &["init", "-q"]);
    fs::create_dir(root.join(".den")).unwrap();
    let _silent = UnixListener::bind(root.join(".den/daemon.sock")).unwrap();
    // Leave the clients connected without reading a request or sending a reply.
    // Run them together so the test takes just one probe timeout.
    let mut probes = [
        &["status"][..],
        &["daemon", "status"],
        &["daemon", "start"],
        &["daemon", "start", "--foreground"],
    ]
    .map(|args| {
        command(root, DEN, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while probes.iter_mut().any(|p| p.try_wait().unwrap().is_none()) {
        if Instant::now() > deadline {
            for child in &mut probes {
                let _ = child.kill();
                let _ = child.wait();
            }
            panic!("daemon probe did not time out");
        }
        thread::sleep(Duration::from_millis(25));
    }
    for child in probes {
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("timed out"),
            "{out:?}"
        );
    }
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
#[ignore = "runs the Git hook with the pinned Bekko model and ONNX Runtime"]
fn git_hook_indexes_the_active_index_and_accepts_crlf_checkout() {
    let dir = tempfile::Builder::new()
        .prefix("den's 验收 ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let path = "docs/decisions.md";
    let query = "The pre-commit integration must read the exact staged blob";
    let source = include_str!("../docs/decisions.md").replace("\r\n", "\n");
    run(root, "git", &["init", "-q"]);
    run(root, "git", &["config", "core.hooksPath", ".git/hooks"]);
    run(root, "git", &["config", "core.autocrlf", "true"]);
    run(root, "git", &["config", "core.safecrlf", "false"]);
    let _worker = Worker(root);
    // Exercise quoting of the executable path as well as the repository path.
    let binary = root.join(format!("den test{}", std::env::consts::EXE_SUFFIX));
    if fs::hard_link(DEN, &binary).is_err() {
        fs::copy(DEN, &binary).unwrap();
    }
    run(root, binary.to_str().unwrap(), &["install-hook"]);
    fs::write(
        root.join(".gitattributes"),
        include_str!("../.gitattributes"),
    )
    .unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join(path), &source).unwrap();
    run(root, "git", &["add", ".gitattributes", path]);
    assert_eq!(run(root, "git", &["show", ":docs/decisions.md"]), source);
    fs::write(root.join(path), "Unstaged change\r\n").unwrap();
    let hook = ["hook", "run", "pre-commit"];
    run(root, "git", &hook);
    let search = || -> serde_json::Value {
        serde_json::from_str(&run(root, DEN, &["search", query, "--json"])).unwrap()
    };
    let dirty = search();
    assert_eq!(dirty["stale_paths"], serde_json::json!([path]));
    assert_eq!(dirty["results"], serde_json::json!([]));
    run(root, "git", &["checkout-index", "-f", "--", path]);
    let checkout = fs::read_to_string(root.join(path)).unwrap();
    assert_eq!(checkout, source.replace('\n', "\r\n"));
    let clean = search();
    assert_eq!(clean["stale_paths"], serde_json::json!([]));
    let file = &clean["results"][0];
    assert_eq!(file["path"], path);
    let hits = file["passages"].as_array().unwrap();
    assert!(hits
        .iter()
        .any(|p| p["text"].as_str().unwrap().contains(query)));
    for hit in hits {
        let start = hit["start_byte"].as_u64().unwrap() as usize;
        let end = hit["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(hit["text"], &source[start..end]);
        assert_eq!(hit["file_hash"], den::source::hash(source.as_bytes()));
        assert_eq!(
            hit["chunk_hash"],
            den::source::hash(&source.as_bytes()[start..end])
        );
    }
    let line = source.lines().position(|s| s.contains(query)).unwrap() + 1;
    let compact = run(root, DEN, &["search", query, "--compact"]);
    assert!(compact.contains(&format!("{path}:{line}")), "{compact}");
    #[cfg(windows)]
    assert_eq!(
        run(
            root,
            DEN,
            &["search", query, "--compact", "--path", r"docs\"]
        ),
        compact
    );

    // Partial commits can supply a temporary index to an already warm worker.
    // A bad blob in that index must block the hook and leave the old data intact.
    let alternate = ".git/alternate index";
    fs::copy(root.join(".git/index"), root.join(alternate)).unwrap();
    fs::write(root.join(path), b"binary\0data").unwrap();
    let with_index = |args: &[&str]| {
        command(root, "git", args)
            .env("GIT_INDEX_FILE", alternate)
            .output()
            .unwrap()
    };
    let added = with_index(&["add", path]);
    assert!(added.status.success(), "{added:?}");
    fs::write(root.join(path), &checkout).unwrap();
    let blocked = with_index(&hook);
    assert!(!blocked.status.success(), "{blocked:?}");
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("binary content"),
        "{blocked:?}"
    );
    assert_eq!(search(), clean);
    run(root, "git", &hook);
    assert_eq!(search(), clean);
    run(root, "git", &["update-index", "--force-remove", "--", path]);
    run(root, "git", &hook);
    assert_eq!(search()["results"], serde_json::json!([]));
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

    // The default start must release the caller's output pipes and leave
    // exactly one responsive background worker on every platform.
    run(root, DEN, &["daemon", "start"]);
    {
        // Another caller may connect and stall before sending a request.
        #[cfg(unix)]
        let _silent =
            std::os::unix::net::UnixStream::connect(root.join(".den/daemon.sock")).unwrap();
        assert_eq!(run(root, DEN, &["daemon", "status"]).trim(), "ready");
    }
    assert_status_json(root, "ready");
    check_busy_worker(root);
    assert_eq!(run(root, DEN, &["status"]).trim(), "ready");
    assert_eq!(run(root, DEN, &["search", query, "--json"]), json);
    run(root, DEN, &["daemon", "stop"]);
    assert_stopped(root);
}

fn assert_status_json(root: &Path, expected: &str) {
    let status: serde_json::Value =
        serde_json::from_str(&run(root, DEN, &["status", "--json"])).unwrap();
    assert_eq!(status, serde_json::json!({ "status": expected }));
}

fn check_busy_worker(root: &Path) {
    // Hold the writer lock until the status request completes. This keeps
    // indexing in flight even on fast machines without a large test corpus.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let pool = den::database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let lock = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let mut index = command(root, DEN, &["index", "--json"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let status = run(root, DEN, &["status"]);
            if status.trim() == "busy" {
                break;
            }
            assert!(index.try_wait().unwrap().is_none(), "index exited early");
            assert!(Instant::now() < deadline, "expected busy, got {status}");
            thread::sleep(Duration::from_millis(25));
        }
        run(root, DEN, &["daemon", "start"]);
        assert_eq!(run(root, DEN, &["daemon", "status"]).trim(), "busy");
        assert_status_json(root, "busy");
        lock.rollback().await.unwrap();
        assert!(index.wait().unwrap().success());
        pool.close().await;
    });
}
