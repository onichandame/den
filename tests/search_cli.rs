//! Run with `cargo test --test search_cli -- --ignored --test-threads=1` to exercise the real worker.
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
fn missing_project_pin_does_not_bootstrap_a_store_or_change_the_pin() {
    use den::models::{ModelRef, BEKKO};

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    run(root, "git", &["init", "-q"]);
    let pin = ModelRef::new(BEKKO.into(), "a".repeat(40)).unwrap();
    pin.write(root).unwrap();
    for args in [
        ["search", "query", "--data-dir", "empty"].as_slice(),
        &["daemon", "start", "--data-dir", "empty"],
    ] {
        let out = command(root, DEN, args).output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success());
        assert!(
            error.contains(&format!("den model fetch --revision {}", pin.revision)),
            "{error}"
        );
        assert!(!root.join("empty").exists());
        assert_eq!(ModelRef::read(root).unwrap().as_ref(), Some(&pin));
        assert_stopped(root);
    }
}

#[test]
fn invalid_project_reference_reports_the_child_error() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    run(root, "git", &["init", "-q"]);
    fs::create_dir(root.join(".den")).unwrap();
    fs::write(root.join(".den/model.json"), "invalid").unwrap();
    let out = command(root, DEN, &["search", "test"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("model"), "{stderr}");
    assert_stopped(root);
}

#[test]
fn removed_commands_cannot_change_git_hooks_or_initialize_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, "git", &["init", "-q"]);
    let hook = root.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "custom hook").unwrap();
    for args in [
        &["index"][..],
        &["index", "--staged"],
        &["install-hook", "--force"],
    ] {
        let out = command(root, DEN, args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("unrecognized subcommand"));
    }
    assert_eq!(fs::read_to_string(hook).unwrap(), "custom hook");
    assert!(!root.join(".den").exists());
}

#[test]
#[ignore = "uses the pinned Bekko model and ONNX Runtime"]
fn search_follows_working_files_without_changing_staged_blobs() {
    let dir = tempfile::Builder::new()
        .prefix("den's 验收 ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let _worker = Worker(root);
    let path = "docs/draft.md";
    let draft = root.join(path);
    run(root, "git", &["init", "-q"]);
    run(root, "git", &["config", "core.autocrlf", "true"]);
    run(root, "git", &["config", "core.safecrlf", "false"]);
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join(".gitattributes"), "docs/*.md den-knowledge\n").unwrap();
    fs::write(root.join(".gitignore"), "docs/ignored.md\n").unwrap();
    fs::write(root.join("docs/ignored.md"), "ignored").unwrap();
    let original = "# Timeout\r\n\r\nConnection timeout is 20 seconds.\r\n";
    fs::write(&draft, original).unwrap();
    run(root, DEN, &["daemon", "start"]);
    assert_status_json(root, "ready");
    assert_eq!(generation(root), None);
    let search = || -> serde_json::Value {
        serde_json::from_str(&run(root, DEN, &["search", "Connection timeout", "--json"])).unwrap()
    };
    let check = |source: &str| {
        let answer = search();
        assert_eq!(answer["stale_paths"], serde_json::json!([]));
        assert_eq!(answer["results"].as_array().unwrap().len(), 1, "{answer}");
        let file = &answer["results"][0];
        assert_eq!(file["path"], path);
        let p = &file["passages"][0];
        let start = p["start_byte"].as_u64().unwrap() as usize;
        let end = p["end_byte"].as_u64().unwrap() as usize;
        assert_eq!(p["file_hash"], den::source::hash(source.as_bytes()));
        assert_eq!(p["text"], &source[start..end]);
        assert!(p["text"]
            .as_str()
            .unwrap()
            .contains(source.lines().last().unwrap()));
    };
    check(original);
    let initial = generation(root).unwrap();
    check(original);
    assert_eq!(generation(root), Some(initial));
    assert!(run(root, "git", &["ls-files"]).is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ignore = root.join(".gitignore");
        let original_mode = ignore.metadata().unwrap().permissions();
        fs::set_permissions(&ignore, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&ignore).is_err() {
            let out = command(root, DEN, &["search", "timeout", "--json"])
                .output()
                .unwrap();
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains(".gitignore"));
            assert!(out.stdout.is_empty());
        }
        fs::set_permissions(&ignore, original_mode).unwrap();
        check(original);
        assert_eq!(generation(root), Some(initial));

        // The worker must notice edits to the target even if the link never changes.
        fs::rename(&draft, root.join("source.txt")).unwrap();
        std::os::unix::fs::symlink("../source.txt", &draft).unwrap();
        check(original);
        let edited = original.replace("20", "25");
        fs::write(root.join("source.txt"), &edited).unwrap();
        check(&edited);
        fs::remove_file(&draft).unwrap();
        fs::write(&draft, original).unwrap();
        check(original);
    }
    let before_edit = generation(root).unwrap();
    run(root, "git", &["add", ".gitattributes", path]);
    let modified = original.replace("20", "30");
    let file_time = draft.metadata().unwrap().modified().unwrap();
    fs::write(&draft, &modified).unwrap();
    fs::File::options()
        .write(true)
        .open(&draft)
        .unwrap()
        .set_modified(file_time)
        .unwrap();
    fs::write(root.join(".gitignore"), "docs/*.md\n").unwrap();
    check(&modified);
    assert_eq!(generation(root), Some(before_edit + 1));
    assert_eq!(
        run(root, "git", &["show", ":docs/draft.md"]),
        original.replace("\r\n", "\n")
    );
    #[cfg(windows)]
    assert_eq!(
        run(
            root,
            DEN,
            &[
                "search",
                "Connection timeout",
                "--compact",
                "--path",
                r"docs\"
            ]
        ),
        run(
            root,
            DEN,
            &[
                "search",
                "Connection timeout",
                "--compact",
                "--path",
                "docs/"
            ]
        )
    );
    fs::write(root.join(".gitattributes"), "docs/*.md -den-knowledge\n").unwrap();
    assert_eq!(search()["results"], serde_json::json!([]));
    fs::write(root.join(".gitattributes"), "docs/*.md den-knowledge\n").unwrap();
    check(&modified);
    fs::remove_file(&draft).unwrap();
    assert_eq!(search()["results"], serde_json::json!([]));
}

fn inspect_index<T>(root: &Path, read: impl AsyncFnOnce(&sqlx::SqlitePool) -> T) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let pool = den::database::open(&root.join(".den/index.sqlite"))
                .await
                .unwrap();
            let result = read(&pool).await;
            pool.close().await;
            result
        })
}

fn generation(root: &Path) -> Option<i64> {
    inspect_index(root, async |pool| {
        sqlx::query_scalar("SELECT generation FROM index_config")
            .fetch_optional(pool)
            .await
            .unwrap()
    })
}

fn stored_vectors(root: &Path) -> Vec<(String, i64, Vec<u8>)> {
    inspect_index(root, async |pool| {
        sqlx::query_as(
            "SELECT f.path, c.start_byte, v.embedding FROM files f
             JOIN chunks c ON c.file_id=f.id JOIN chunk_vectors v ON v.chunk_id=c.id
             ORDER BY f.path, c.start_byte",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    })
}

#[test]
#[ignore = "compares serial and parallel indexing with the pinned Bekko model"]
fn parallel_refresh_preserves_results_and_reuses_the_active_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, "git", &["init", "-q"]);
    let _worker = Worker(root);
    let rules = root.join(".gitattributes");
    let include = "*.md den-knowledge\n";
    fs::write(&rules, include).unwrap();
    for i in 0..48 {
        fs::write(
            root.join(format!("guide-{i:02}.md")),
            format!(
                "# 连接超时排查 {i:02}\n\n配置项 TEST_{i:02} 默认等待 {} 毫秒。{}\n",
                i + 100,
                "检查网络连接并重试。".repeat(i % 12)
            ),
        )
        .unwrap();
    }
    fs::copy(root.join("guide-00.md"), root.join("duplicate.md")).unwrap();
    let search = |threads| {
        run(
            root,
            DEN,
            &[
                "search",
                "连接超时",
                "--json",
                "-n",
                "64",
                "--threads",
                threads,
            ],
        )
    };
    let serial = search("1");
    let serial_vectors = stored_vectors(root);
    assert_eq!(serial_vectors.len(), 49);
    let response: serde_json::Value = serde_json::from_str(&serial).unwrap();
    assert_eq!(response["results"].as_array().unwrap().len(), 49);
    let initial = generation(root);
    assert_eq!(search("4"), serial);
    assert_eq!(generation(root), initial);

    // Drop every active vector so the next request must encode the same corpus again.
    fs::write(&rules, "").unwrap();
    let empty: serde_json::Value = serde_json::from_str(&search("4")).unwrap();
    assert_eq!(empty["results"], serde_json::json!([]));
    fs::write(&rules, include).unwrap();
    assert_eq!(search("8"), serial);
    assert_eq!(stored_vectors(root), serial_vectors);

    let built = generation(root);
    fs::write(root.join("bad.md"), b"binary\0data").unwrap();
    let failed = command(root, DEN, &["search", "test", "--threads", "4"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(generation(root), built);
    fs::remove_file(root.join("bad.md")).unwrap();
    assert_eq!(search("1"), serial);
    assert_eq!(generation(root), built);
}

#[test]
#[ignore = "runs concurrent inference on the pinned CPU model"]
fn shared_session_matches_serial_inference() -> anyhow::Result<()> {
    use den::models::{select_reference, ModelStore};

    let store = ModelStore::new(None)?;
    let files = store.ensure(&select_reference(&store, None, None)?)?;
    let runtime = store.ensure_runtime()?.canonicalize()?;
    ort::init_from(runtime.to_str().unwrap()).commit()?;
    let model = den::embedding::Bekko::load(&files.model, &files.tokenizer, 1, 128, 384)?;
    let texts = [
        "BTC_ENABLED".to_owned(),
        "Basin 能连上但读文件超时怎么排查？".to_owned(),
        "Check the connection timeout. ".repeat(8),
        "多个工作区各自使用独立的索引。".repeat(40),
    ];
    let embed = |text: &str| {
        let result = model.embed(text).unwrap();
        let bits: Vec<_> = result.vector.into_iter().map(f32::to_bits).collect();
        (result.tokens, result.truncated, bits)
    };
    let expected = texts.each_ref().map(|text| embed(text));
    assert!(expected.last().unwrap().1);
    // Chunk sizing has its own budget, even on a model capped at 128 tokens.
    let source = texts.last().unwrap();
    let chunks = model.chunker(240, 0)?.split("long.txt", source)?;
    assert!(chunks.len() > 1);
    assert_eq!(chunks.last().unwrap().end_byte, source.len());
    assert!(model.embed(&source[..chunks[0].end_byte])?.truncated);
    assert_eq!(embed(source), *expected.last().unwrap());
    let start = std::sync::Barrier::new(texts.len());
    thread::scope(|scope| {
        for offset in 0..texts.len() {
            let (texts, expected, start) = (&texts, &expected, &start);
            scope.spawn(move || {
                start.wait();
                for i in 0..texts.len() {
                    let index = (offset + i) % texts.len();
                    assert_eq!(embed(&texts[index]), expected[index]);
                }
            });
        }
    });
    Ok(())
}

fn commit_fixture(root: &Path) {
    run(
        root,
        "git",
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=.git/hooks",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "fixture",
        ],
    );
}

#[test]
#[ignore = "uses the pinned Bekko model and ONNX Runtime"]
fn warm_worker_detects_replaced_ancestor_with_old_documents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _worker = Worker(root);
    run(root, "git", &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "docs/**/*.md den-knowledge\n").unwrap();
    for (folder, body) in [("docs", "Timeout 20"), ("next", "Timeout 30")] {
        let parent = root.join(folder).join("deep");
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("guide.md"), body).unwrap();
    }
    let check = |body: &str| {
        let json = run(root, DEN, &["search", "timeout", "--json"]);
        let answer: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(answer["stale_paths"], serde_json::json!([]));
        let hit = &answer["results"][0]["passages"][0];
        assert_eq!(hit["path"], "docs/deep/guide.md");
        assert_eq!(hit["text"], body);
        assert_eq!(hit["file_hash"], den::source::hash(body.as_bytes()));
    };
    check("Timeout 20");
    check("Timeout 20");
    for (incoming, outgoing, body, version) in [
        ("next", "prev", "Timeout 30", 2),
        ("prev", "next", "Timeout 20", 3),
    ] {
        fs::rename(root.join("docs"), root.join(outgoing)).unwrap();
        fs::rename(root.join(incoming), root.join("docs")).unwrap();
        check(body);
        check(body);
        assert_eq!(generation(root), Some(version));
    }
}

#[test]
#[ignore = "uses the pinned Bekko model and ONNX Runtime"]
fn running_worker_reconciles_clean_branch_switches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, "git", &["init", "-q", "-b", "main"]);
    run(root, "git", &["config", "core.autocrlf", "false"]);
    fs::write(root.join(".gitignore"), "/.den/\n").unwrap();
    let rules = root.join(".gitattributes");
    fs::write(&rules, "*.md den-knowledge\n").unwrap();
    fs::write(root.join("guide.md"), "Timeout 20").unwrap();
    fs::write(root.join("old.md"), "Client settings").unwrap();
    fs::write(root.join("private.md"), "Network details").unwrap();
    run(root, "git", &["add", "."]);
    commit_fixture(root);
    run(root, "git", &["switch", "-qc", "feature"]);
    fs::write(&rules, "*.md den-knowledge\nprivate.md -den-knowledge\n").unwrap();
    fs::write(root.join("guide.md"), "Timeout 30").unwrap();
    fs::rename(root.join("old.md"), root.join("new.md")).unwrap();
    fs::write(root.join("extra.md"), "Server settings").unwrap();
    run(root, "git", &["add", "-A"]);
    commit_fixture(root);

    let hook = root.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "custom hook").unwrap();
    let _worker = Worker(root);
    run(root, DEN, &["daemon", "start"]);
    for (branch, version, expected) in [
        ("main", 1, ["guide.md", "old.md", "private.md"]),
        ("feature", 2, ["extra.md", "guide.md", "new.md"]),
        ("main", 3, ["guide.md", "old.md", "private.md"]),
    ] {
        run(root, "git", &["switch", "-q", branch]);
        assert!(run(root, "git", &["status", "--porcelain"]).is_empty());
        assert_status_json(root, "ready");
        let staged = run(root, "git", &["ls-files", "--stage"]);
        let json = run(root, DEN, &["search", "timeout", "--json"]);
        let answer: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(answer["stale_paths"], serde_json::json!([]));
        let mut paths = Vec::new();
        for result in answer["results"].as_array().unwrap() {
            let path = result["path"].as_str().unwrap();
            let source = fs::read_to_string(root.join(path)).unwrap();
            let hit = &result["passages"][0];
            assert_eq!(hit["text"], source);
            assert_eq!(hit["file_hash"], den::source::hash(source.as_bytes()));
            paths.push(path);
        }
        paths.sort_unstable();
        assert_eq!(paths, expected);
        assert_eq!(run(root, DEN, &["search", "timeout", "--json"]), json);
        assert_eq!(generation(root), Some(version));
        assert_eq!(run(root, "git", &["ls-files", "--stage"]), staged);
        assert_eq!(fs::read_to_string(&hook).unwrap(), "custom hook");
    }
}

#[test]
#[ignore = "uses the pinned Bekko model and ONNX Runtime"]
fn linked_worktrees_keep_separate_workers_and_knowledge() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main");
    let feature = dir.path().join("feature");
    run(dir.path(), "git", &["init", "-q", "main"]);
    fs::write(main.join(".gitattributes"), "guide.md den-knowledge\n").unwrap();
    fs::write(main.join("guide.md"), "Primary workspace").unwrap();
    run(&main, "git", &["add", ".gitattributes", "guide.md"]);
    commit_fixture(&main);
    run(
        &main,
        "git",
        &["worktree", "add", "--detach", "../feature", "HEAD"],
    );
    fs::write(feature.join("guide.md"), "Secondary workspace").unwrap();
    let _main_worker = Worker(&main);
    let _feature_worker = Worker(&feature);
    let query = |root: &Path| run(root, DEN, &["search", "workspace", "--full"]);
    assert!(query(&main).contains("Primary workspace"));
    assert_stopped(&feature);
    assert!(query(&feature).contains("Secondary workspace"));
    assert_eq!(generation(&main), Some(1));
    assert_eq!(generation(&feature), Some(1));
    run(&feature, DEN, &["daemon", "stop"]);
    assert_status_json(&main, "ready");
    assert!(query(&main).contains("Primary workspace"));
}

#[test]
#[ignore = "requires the pinned Bekko model and ONNX Runtime"]
fn search_formats_use_the_same_worktree_content() {
    let dir = tempfile::Builder::new()
        .prefix("den 验收 ")
        .tempdir()
        .unwrap();
    let root = dir.path();
    let path = "docs/decisions.md";
    let source = include_str!("../docs/decisions.md").replace("\r\n", "\n");
    // Include D-018's worktree scope to distinguish it from the refresh
    // timing described in D-019. Keep the exact saved line break.
    let query = "Each Git worktree has its own worker and one\nactive index. Search refreshes this index from saved files before retrieval.";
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
    let staged = source.replace(query, "Staged text for the document verification test.");
    assert_ne!(staged, source);
    fs::write(root.join(path), &staged).unwrap();
    run(root, "git", &["add", ".gitattributes", path]);
    fs::write(root.join(path), &source).unwrap();
    let text = run(root, DEN, &["search", query]);
    assert_eq!(
        run(&root.join("docs"), DEN, &["daemon", "status"]).trim(),
        "ready"
    );
    let other = tempfile::tempdir().unwrap();
    run(other.path(), "git", &["init", "-q"]);
    assert_stopped(other.path());
    let compact = run(root, DEN, &["search", query, "--compact"]);
    let full = run(root, DEN, &["search", query, "--full"]);
    let debug = run(root, DEN, &["search", query, "--debug"]);
    let json = run(root, DEN, &["search", query, "--json"]);
    assert_eq!(run(root, "git", &["show", ":docs/decisions.md"]), staged);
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
    // The preview starts at the first body line of the matching section.
    let line = source
        .lines()
        .position(|s| s.starts_with("**Accepted for 0.3.0.**"))
        .unwrap()
        + 1;
    assert_eq!(compact.lines().count(), 1, "{compact}");
    assert!(compact.contains("den Decisions"));
    assert!(compact.contains(&format!("{path}:{line}")), "{compact}");
    assert!(!compact.contains("Search refreshes this index"));
    assert!(text.contains(&format!("{path}:{line}\n")), "{text}");
    assert!(text.contains("Search refreshes this index"), "{text}");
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
    // An indexing error must reach the client without restarting the worker.
    fs::write(root.join(path), b"binary\0data").unwrap();
    let error = command(root, DEN, &["search", "test"]).output().unwrap();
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
        let draft = root.join("docs/busy.md");
        fs::write(&draft, "A new document forces a write during search.").unwrap();
        let mut search = command(root, DEN, &["search", "document", "--json"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let status = run(root, DEN, &["status"]);
            if status.trim() == "busy" {
                break;
            }
            assert!(search.try_wait().unwrap().is_none(), "search exited early");
            assert!(Instant::now() < deadline, "expected busy, got {status}");
            thread::sleep(Duration::from_millis(25));
        }
        run(root, DEN, &["daemon", "start"]);
        assert_eq!(run(root, DEN, &["daemon", "status"]).trim(), "busy");
        assert_status_json(root, "busy");
        lock.rollback().await.unwrap();
        assert!(search.wait().unwrap().success());
        fs::remove_file(draft).unwrap();
        pool.close().await;
    });
}
