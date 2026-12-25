//! Freeze selected Git sources before any tokenization or inference.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use anyhow::{ensure, Context, Result};
use rayon::{prelude::*, ThreadPool};
use sha2::{Digest, Sha256};

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Git returns slash-separated paths. On Unix a backslash is a literal.
pub fn search_prefix(prefix: &str) -> String {
    #[cfg(windows)]
    return prefix.replace('\\', "/");
    #[cfg(unix)]
    prefix.to_owned()
}

pub fn repository(path: Option<&Path>) -> Result<PathBuf> {
    let cwd = path
        .map(Path::to_path_buf)
        .unwrap_or(std::env::current_dir()?);
    let output = git(
        &cwd,
        &["rev-parse", "--path-format=absolute", "--show-toplevel"],
        None,
    )?;
    let path = std::str::from_utf8(&output)?;
    let path = PathBuf::from(path.strip_suffix('\n').unwrap_or(path));
    ensure!(
        path.is_absolute(),
        "expected absolute path from git rev-parse"
    );
    Ok(path.canonicalize()?)
}

/// Cheap discovery for a session hook. Never open document contents, consult
/// the index database or invoke a repository's configured fsmonitor command.
#[cfg(feature = "codex")]
pub fn has_document_candidate(cwd: &Path) -> Result<bool> {
    let probe = |dir: &Path, args: &[&str], input| {
        let mut flags = vec!["-c", "core.fsmonitor=false"];
        flags.extend_from_slice(args);
        git(dir, &flags, input)
    };
    let root = probe(cwd, &["rev-parse", "--show-toplevel"], None)?;
    let root = Path::new(std::str::from_utf8(&root)?.trim_end_matches(['\r', '\n']));
    ensure!(root.is_absolute(), "expected an absolute Git root");
    // Attribute pathspecs can miss untracked drafts. Ask Git about each path.
    let paths = probe(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ":(exclude).den",
        ],
        None,
    )?;
    if paths.is_empty() {
        return Ok(false);
    }
    let attrs = probe(
        root,
        &["check-attr", "-z", "--stdin", "den-knowledge"],
        Some(paths),
    )?;
    let mut fields = attrs.split(|b| *b == 0);
    while let Some(name) = fields.next().filter(|p| !p.is_empty()) {
        if fields.next() != Some(b"den-knowledge") || fields.next() != Some(b"set") {
            continue;
        }
        if let Ok(path) = std::str::from_utf8(name) {
            if validate_path(path).is_ok() && root.join(path).is_file() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn git(root: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    // File discovery belongs to the worktree, independent of the launcher.
    command
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR");
    #[cfg(windows)]
    {
        // A detached worker has no console for child Git processes to inherit.
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
        .current_dir(root)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().context("start git")?;
    // Feed and drain concurrently: check-attr can emit more than a pipe buffer.
    let writer = input.map(|input| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        thread::spawn(move || stdin.write_all(&input))
    });
    let output = child.wait_with_output()?;
    let write_result = writer.map(|writer| {
        writer
            .join()
            .map_err(|_| anyhow::anyhow!("git input writer panicked"))
    });
    ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    // Git may exit successfully after skipping unreadable directories,
    // ignore files or attributes. A partial listing cannot prove deletion.
    if matches!(args.first(), Some(&"ls-files" | &"check-attr")) {
        ensure!(
            output.stderr.trim_ascii().is_empty(),
            "cannot verify worktree selection (git {}): {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    if let Some(result) = write_result {
        result??;
    }
    Ok(output.stdout)
}

#[cfg(any(windows, test))]
fn windows_component(part: &str) -> bool {
    // Win32 resolves these names as devices even with a file extension.
    let stem = part
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.bytes().any(|b| b < 32 || br#"<>:"\|?*"#.contains(&b))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !port.is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn validate_path(path: &str) -> Result<()> {
    ensure!(
        !path.split('/').any(|part| matches!(part, "" | "." | "..")),
        "unsafe source path: {path}"
    );
    ensure!(!internal_path(path), "internal repository path: {path}");
    #[cfg(windows)]
    ensure!(
        path.split('/').all(windows_component),
        "invalid Windows source path: {path}"
    );
    Ok(())
}

fn internal_path(path: &str) -> bool {
    path.split('/')
        .any(|part| part.eq_ignore_ascii_case(".git") || part.eq_ignore_ascii_case(".den"))
}

struct Worktree {
    root: PathBuf,
    eligible: HashSet<PathBuf>,
    placeholders: HashSet<PathBuf>,
}

impl Worktree {
    fn discover(root: &Path) -> Result<(Self, Vec<u8>)> {
        // -t distinguishes untracked names (which may include tabs) from
        // --stage records. Only the file mode matters, never the staged bytes.
        let listing = git(
            root,
            &[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-t",
                "--stage",
                "-z",
                "--",
                ":(exclude).den",
            ],
            None,
        )?;
        let mut eligible = HashSet::new();
        let mut placeholders = HashSet::new();
        let mut paths = Vec::new();
        for record in listing.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let (name, link) = if let Some(name) = record.strip_prefix(b"? ") {
                (name, false)
            } else {
                let tab = record
                    .iter()
                    .position(|b| *b == b'\t')
                    .context("invalid Git file record")?;
                let header = record.get(2..tab).context("invalid Git file header")?;
                (
                    &record[tab + 1..],
                    header.ends_with(b" 0") && header.starts_with(b"120000 "),
                )
            };
            if let Ok(path) = std::str::from_utf8(name) {
                if internal_path(path)
                    || path.ends_with('/')
                    || !eligible.insert(PathBuf::from(path))
                {
                    continue;
                }
                if link {
                    placeholders.insert(PathBuf::from(path));
                }
            }
            // Let check-attr decide whether a non-UTF-8 name matters.
            paths.extend_from_slice(name);
            paths.push(0);
        }
        if !placeholders.is_empty() {
            let args = [
                "config",
                "--bool",
                "--default=true",
                "--get",
                "core.symlinks",
            ];
            if git(root, &args, None)?.trim_ascii() != b"false" {
                placeholders.clear();
            }
        }
        Ok((
            Self {
                root: root.canonicalize()?,
                eligible,
                placeholders,
            },
            paths,
        ))
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        validate_path(path)?;
        let mut full = self.root.join(path);
        // canonicalize follows native links. Git link placeholders need
        // their own bounded traversal because the OS sees regular files.
        for _ in 0..40 {
            let resolved = match full.canonicalize() {
                Ok(target) => target,
                Err(e) if unavailable(&e) => return Ok(None),
                Err(e) => return Err(e).with_context(|| format!("resolve {path}")),
            };
            let Ok(target) = resolved.strip_prefix(&self.root) else {
                return Ok(None);
            };
            // A link can select a file without den-knowledge, but cannot
            // bypass Git's ignore rules or reach internal state.
            if !self.eligible.contains(target) || !resolved.symlink_metadata()?.is_file() {
                return Ok(None);
            }
            let bytes = fs::read(&resolved).with_context(|| format!("read {path}"))?;
            if !self.placeholders.contains(target) {
                return Ok(Some(bytes));
            }
            let name = std::str::from_utf8(&bytes)
                .with_context(|| format!("invalid link target: {path}"))?;
            full = resolved.parent().context("missing link parent")?.join(name);
        }
        Ok(None)
    }
}

fn unavailable(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    #[cfg(windows)]
    if error.raw_os_error()
        == Some(windows_sys::Win32::Foundation::ERROR_CANT_RESOLVE_FILENAME as i32)
    {
        return true;
    }
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

pub(crate) fn read_worktree(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    Worktree::discover(root)?.0.read(path)
}

#[derive(Debug)]
pub struct SourceFile {
    pub text: String,
    pub hash: String,
}

#[derive(Debug)]
pub struct Snapshot {
    pub files: BTreeMap<String, SourceFile>,
}

impl Snapshot {
    pub fn capture(root: &Path) -> Result<Self> {
        Self::capture_with_pool(root, None)
    }

    pub(crate) fn capture_with_pool(root: &Path, pool: Option<&ThreadPool>) -> Result<Self> {
        Ok(Self {
            files: Self::scan(root, pool, |file| file)?,
        })
    }

    fn scan<T: Send>(
        root: &Path,
        pool: Option<&ThreadPool>,
        keep: impl Fn(SourceFile) -> T + Sync,
    ) -> Result<BTreeMap<String, T>> {
        let (worktree, paths) = Worktree::discover(root)?;
        let attrs = git(
            root,
            &["check-attr", "-z", "--stdin", "den-knowledge"],
            Some(paths),
        )?;
        let mut fields = attrs.split(|b| *b == 0);
        let mut selected = Vec::new();
        while let Some(raw) = fields.next().filter(|p| !p.is_empty()) {
            ensure!(
                fields.next() == Some(b"den-knowledge"),
                "invalid Git attribute record"
            );
            let value = fields.next().context("missing Git attribute value")?;
            if matches!(value, b"unset" | b"unspecified") {
                continue;
            }
            let path = std::str::from_utf8(raw).context("selected file paths must be UTF-8")?;
            ensure!(
                value == b"set",
                "{path}: use den-knowledge or -den-knowledge without a value"
            );
            selected.push(path);
        }

        let read = |path: &str| -> Result<Option<T>> {
            let Some(bytes) = worktree.read(path)? else {
                return Ok(None);
            };
            ensure!(
                !bytes.contains(&0),
                "{path}: binary content is not supported"
            );
            let digest = hash(&bytes);
            let text = String::from_utf8(bytes)
                .with_context(|| format!("{path}: content must be UTF-8"))?;
            Ok(Some(keep(SourceFile { text, hash: digest })))
        };
        // Preserve Git's order for diagnostics even when reads complete out of order.
        let results: Vec<_> = match pool {
            Some(pool) if selected.len() > 1 => {
                pool.install(|| selected.par_iter().copied().map(read).collect())
            }
            _ => selected.iter().copied().map(read).collect(),
        };
        let mut files = BTreeMap::new();
        #[cfg(windows)]
        let mut seen = HashSet::new();
        for (path, result) in selected.into_iter().zip(results) {
            let Some(file) = result? else { continue };
            #[cfg(windows)]
            ensure!(
                seen.insert(path.to_lowercase()),
                "ambiguous Windows source path: {path}"
            );
            files.insert(path.to_owned(), file);
        }
        Ok(files)
    }

    pub fn validate(&self, root: &Path) -> Result<()> {
        ensure!(
            self.is_current(root, None)?,
            "source changed during indexing; previous index retained, retry the search"
        );
        Ok(())
    }

    /// Only two successful scans can establish a mismatch. Discovery, read
    /// and validation errors must propagate without a retry.
    pub(crate) fn is_current(&self, root: &Path, pool: Option<&ThreadPool>) -> Result<bool> {
        // Retain only the second scan's hashes while the search snapshot is live.
        let latest = Self::scan(root, pool, |file| file.hash)?;
        Ok(self
            .files
            .iter()
            .map(|(path, file)| (path, &file.hash))
            .eq(latest.iter()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_scan_and_validation_observe_the_same_worktree_as_serial() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"], None).unwrap();
        fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
        fs::write(root.join(".gitignore"), "ignored.md\n").unwrap();
        fs::write(root.join("ignored.md"), b"binary\0").unwrap();
        for n in 0..32 {
            fs::write(root.join(format!("{n}.md")), format!("正文 {n}\r\n")).unwrap();
        }
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        let serial = Snapshot::capture(root).unwrap();
        let parallel = Snapshot::capture_with_pool(root, Some(&pool)).unwrap();
        assert_eq!(parallel.files.len(), 32);
        for (path, file) in &parallel.files {
            assert_eq!(file.text, serial.files[path].text);
            assert_eq!(file.hash, serial.files[path].hash);
        }
        assert!(serial.is_current(root, Some(&pool)).unwrap());
        fs::remove_file(root.join("7.md")).unwrap();
        assert!(!serial.is_current(root, Some(&pool)).unwrap());
        for name in ["3.md", "11.md"] {
            fs::write(root.join(name), b"binary\0").unwrap();
        }
        let error = Snapshot::capture(root).unwrap_err().to_string();
        assert_eq!(
            serial
                .is_current(root, Some(&pool))
                .unwrap_err()
                .to_string(),
            error
        );
        assert_eq!(
            Snapshot::capture_with_pool(root, Some(&pool))
                .unwrap_err()
                .to_string(),
            error
        );
    }

    #[test]
    fn windows_device_names_and_aliases_are_invalid() {
        for part in [
            "NUL.txt",
            "cOn .md",
            "COM1",
            "LpT².log",
            "CONOUT$",
            "name:stream",
            "dir\\file",
            ".den.",
            "name ",
        ] {
            assert!(!windows_component(part), "{part}");
        }
        for part in ["com10.md", "console", "den's 文件", "AUXILIARY.txt"] {
            assert!(windows_component(part), "{part}");
        }
        for path in [".den/data", "/absolute", "../doc", "docs//a", "docs/./x"] {
            assert!(validate_path(path).is_err(), "{path}");
        }
        #[cfg(windows)]
        assert!(validate_path(".DEN/data").is_err());
    }
}
