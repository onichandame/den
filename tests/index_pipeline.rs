use std::{fs, path::Path, process::Command};

use den::{
    chunking::{route, Chunker},
    source::{hash, Snapshot},
};
use tokenizers::{models::wordlevel::WordLevel, pre_tokenizers::whitespace::Whitespace, Tokenizer};

pub fn tokenizer() -> Tokenizer {
    let model = WordLevel::builder()
        .vocab([("[UNK]".to_owned(), 0)].into_iter().collect())
        .unk_token("[UNK]".to_owned())
        .build()
        .unwrap();
    let mut tokenizer = Tokenizer::new(model);
    tokenizer.with_pre_tokenizer(Some(Whitespace));
    tokenizer
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn all_supported_routes_have_working_grammars_and_exact_positions() {
    let chunker = Chunker::new(tokenizer(), 16, 3).unwrap();
    let cases = [
        (
            "doc.md",
            "markdown",
            "# 标题\r\n\r\n这是一段中文。\r\n\r\n## 第二节\r\nMore text repeated.\r\n",
        ),
        (
            "src/main.rs",
            "rust",
            "fn main() { println!(\"hello\"); }\n",
        ),
        ("test.py", "python", "def hello():\n    return 'hi'\n"),
        ("types.pyi", "python", "def hello() -> str: ...\n"),
        (
            "app.jsx",
            "javascript",
            "const App = () => <div>Hello</div>;\n",
        ),
        ("module.mjs", "javascript", "export const answer = 42;\n"),
        ("app.ts", "typescript", "const answer: number = 42;\n"),
        ("app.tsx", "tsx", "const App = () => <div>Hello</div>;\n"),
        ("main.go", "go", "package main\nfunc main() {}\n"),
        ("test.sh", "bash", "#!/bin/sh\necho hello\n"),
        ("test.bash", "bash", "echo hello\n"),
        ("doc.txt", "text", "中文 hello\nworld\n"),
        ("Cargo.toml", "text", "[package]\nname = 'test'\n"),
        (
            "doc.unknown",
            "text",
            "Unknown extensions remain searchable.\n",
        ),
    ];
    for (path, expected, text) in cases {
        assert_eq!(route(path), expected, "{path}");
        let chunks = chunker.split(path, text).unwrap();
        assert!(!chunks.is_empty(), "{path}");
        for chunk in chunks {
            let part = &text[chunk.start_byte..chunk.end_byte];
            assert_eq!(hash(part.as_bytes()), chunk.hash);
            let offset = |line: usize, column: usize| {
                let start = if line == 1 {
                    0
                } else {
                    text.match_indices('\n').nth(line - 2).unwrap().0 + 1
                };
                start
                    + text[start..]
                        .chars()
                        .take(column - 1)
                        .map(char::len_utf8)
                        .sum::<usize>()
            };
            assert_eq!(
                offset(chunk.start_line, chunk.start_column),
                chunk.start_byte
            );
            assert_eq!(offset(chunk.end_line, chunk.end_column), chunk.end_byte);
        }
    }
}

#[test]
fn long_sources_split_without_loss_of_non_whitespace_or_invalid_offsets() {
    let chunker = Chunker::new(tokenizer(), 24, 4).unwrap();
    for path in ["long.txt", "long.md", "long.rs"] {
        let text = "# 标题\n\n这是中文 mixed words and numbers 123.\n\nfn hello() { println!(\"世界\"); }\n".repeat(100);
        let chunks = chunker.split(path, &text).unwrap();
        assert!(chunks.len() > 10);
        let mut covered = vec![false; text.len()];
        for chunk in chunks {
            covered[chunk.start_byte..chunk.end_byte].fill(true);
        }
        for (index, ch) in text.char_indices() {
            assert!(
                ch.is_whitespace() || covered[index],
                "lost content at {index} in {path}"
            );
        }
    }
}

#[test]
fn snapshot_follows_worktree_rules_and_includes_unignored_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
    fs::write(root.join("one.md"), "staged content\n").unwrap();
    fs::write(root.join("two.txt"), "not selected\n").unwrap();
    git(&root, &["add", "."]);
    fs::write(root.join("one.md"), "unstaged changes\r\n").unwrap();
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    fs::write(root.join(".gitignore"), "one.md\nignored.md\n").unwrap();
    fs::write(root.join("ignored.md"), "ignored").unwrap();
    fs::write(root.join("草稿 draft.md"), "new draft").unwrap();
    fs::create_dir(root.join(".den")).unwrap();
    fs::write(root.join(".den/lookup.md"), "internal").unwrap();
    let snapshot = Snapshot::capture(&root).unwrap();
    assert_eq!(snapshot.files.len(), 2);
    assert_eq!(
        snapshot.files["one.md"].text().unwrap(),
        "unstaged changes\r\n"
    );
    assert_eq!(snapshot.files["草稿 draft.md"].text().unwrap(), "new draft");
    snapshot.validate(&root).unwrap();

    fs::write(root.join(".gitignore"), "*.md\n").unwrap();
    assert!(snapshot.validate(&root).is_err());
    let snapshot = Snapshot::capture(&root).unwrap();
    assert_eq!(snapshot.files.len(), 1);
    assert!(snapshot.files.contains_key("one.md"));
}

#[cfg(unix)]
#[test]
fn git_permission_warnings_cannot_produce_partial_snapshots() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored.md\n").unwrap();
    fs::write(root.join("ignored.md"), "private").unwrap();
    fs::create_dir(root.join("drafts")).unwrap();
    fs::write(root.join("drafts/one.md"), "draft").unwrap();
    let snapshot = Snapshot::capture(&root).unwrap();
    assert_eq!(snapshot.files.len(), 1);
    assert!(snapshot.files.contains_key("drafts/one.md"));

    for name in [".gitignore", ".gitattributes", "drafts"] {
        let path = root.join(name);
        let metadata = fs::metadata(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let access = if metadata.is_dir() {
            fs::read_dir(&path).map(drop)
        } else {
            fs::read(&path).map(drop)
        };
        let result = Snapshot::capture(&root);
        fs::set_permissions(&path, metadata.permissions()).unwrap();
        // Root and some filesystems can still read mode 000.
        if let Err(error) = access {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(result.is_err(), "accepted an unreadable {name}");
        }
    }
    snapshot.validate(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn selected_symlinks_follow_worktree_content_under_the_alias_path() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join("source.txt"), "before").unwrap();
    symlink("../source.txt", root.join("docs/bridge")).unwrap();
    symlink("bridge", root.join("docs/alias.md")).unwrap();
    symlink("source.txt", root.join("direct.md")).unwrap();
    git(&root, &["add", "direct.md", "source.txt"]);

    let before = Snapshot::capture(&root).unwrap();
    fs::write(root.join("source.txt"), "edited").unwrap();
    assert!(before.validate(&root).is_err());
    let after = Snapshot::capture(&root).unwrap();
    for (snapshot, body) in [(&before, "before"), (&after, "edited")] {
        assert_eq!(snapshot.files.len(), 2);
        for path in ["docs/alias.md", "direct.md"] {
            assert_eq!(snapshot.files[path].text().unwrap(), body);
            assert_eq!(snapshot.files[path].hash, hash(body.as_bytes()));
        }
    }
    fs::remove_file(root.join("source.txt")).unwrap();
    assert!(after.validate(&root).is_err());
    assert!(Snapshot::capture(&root).unwrap().files.is_empty());
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_redirect_drafts_or_tracked_subdirectories() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join("docs/secret.md"), "tracked").unwrap();
    git(&root, &["add", "."]);
    fs::rename(root.join("docs"), root.join(".den")).unwrap();
    symlink(".den", root.join("docs")).unwrap();
    symlink(".den/secret.md", root.join("alias.md")).unwrap();
    fs::write(root.join(".git/secret"), b"private\0").unwrap();
    symlink(".git/secret", root.join("internal.md")).unwrap();
    fs::write(root.join(".gitignore"), "hidden.txt\n").unwrap();
    fs::write(root.join("hidden.txt"), b"private\0").unwrap();
    symlink("hidden.txt", root.join("ignored.md")).unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::write(outside.path(), b"private\0").unwrap();
    symlink(outside.path(), root.join("outside.md")).unwrap();
    symlink("missing", root.join("broken.md")).unwrap();
    symlink("loop", root.join("cycle.md")).unwrap();
    symlink("cycle.md", root.join("loop")).unwrap();
    assert!(Snapshot::capture(&root).unwrap().files.is_empty());
}

#[test]
fn git_symlink_placeholders_resolve_the_on_disk_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "core.symlinks", "false"]);
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    fs::write(root.join("first.txt"), "first body").unwrap();
    fs::write(root.join("second.txt"), "second body").unwrap();
    fs::write(root.join("pointer"), "first.txt").unwrap();
    let oid = git(&root, &["hash-object", "-w", "--no-filters", "pointer"]);
    let entry = format!("120000,{},alias.md", oid.trim());
    git(&root, &["update-index", "--add", "--cacheinfo", &entry]);
    git(&root, &["checkout-index", "--", "alias.md"]);
    let alias = root.join("alias.md");
    assert!(fs::symlink_metadata(&alias).unwrap().is_file());
    assert_eq!(fs::read_to_string(&alias).unwrap(), "first.txt");
    let snapshot = Snapshot::capture(&root).unwrap();
    assert_eq!(snapshot.files["alias.md"].text().unwrap(), "first body");
    fs::write(&alias, "second.txt").unwrap();
    let snapshot = Snapshot::capture(&root).unwrap();
    assert_eq!(snapshot.files["alias.md"].text().unwrap(), "second body");
    assert_eq!(snapshot.files["alias.md"].hash, hash(b"second body"));
    fs::remove_file(root.join("second.txt")).unwrap();
    assert!(Snapshot::capture(&root).unwrap().files.is_empty());
}

#[test]
fn worktree_deletion_is_removed_and_binary_input_fails_explicitly() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
    fs::write(root.join("one.txt"), "text\n").unwrap();
    git(&root, &["add", "."]);
    fs::remove_file(root.join("one.txt")).unwrap();
    assert!(Snapshot::capture(&root).unwrap().files.is_empty());
    fs::write(root.join("one.txt"), b"binary\0text").unwrap();
    assert!(Snapshot::capture(&root)
        .unwrap_err()
        .to_string()
        .contains("binary"));
}
