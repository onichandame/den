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

fn git(root: &Path, args: &[&str]) {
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
fn staged_snapshot_uses_staged_attributes_and_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    fs::write(root.join("one.md"), "staged content\n").unwrap();
    fs::write(root.join("two.txt"), "not selected\n").unwrap();
    git(&root, &["add", "."]);
    fs::write(root.join("one.md"), "unstaged changes\n").unwrap();
    fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
    let staged = Snapshot::capture(&root, true).unwrap();
    assert_eq!(staged.files.len(), 1);
    assert_eq!(staged.files[0].path, "one.md");
    assert_eq!(staged.files[0].text, "staged content\n");
    let worktree = Snapshot::capture(&root, false).unwrap();
    assert_eq!(worktree.files.len(), 1);
    assert_eq!(worktree.files[0].path, "two.txt");
    staged.validate(&root, true).unwrap();
    git(&root, &["add", "one.md"]);
    assert!(staged.validate(&root, true).is_err());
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
    assert!(Snapshot::capture(&root, false).unwrap().files.is_empty());
    fs::write(root.join("one.txt"), b"binary\0text").unwrap();
    assert!(Snapshot::capture(&root, false)
        .unwrap_err()
        .to_string()
        .contains("binary"));
}
