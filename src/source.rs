//! Freeze selected Git sources before any tokenization or inference.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn repository(path: Option<&Path>) -> Result<PathBuf> {
    let cwd = path
        .map(Path::to_path_buf)
        .unwrap_or(std::env::current_dir()?);
    let output = git(&cwd, &["rev-parse", "--show-toplevel"], None)?;
    let root = std::str::from_utf8(&output)?.trim_end_matches('\n');
    Ok(PathBuf::from(root).canonicalize()?)
}

pub(crate) fn git(root: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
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
    if let Some(result) = write_result {
        result??;
    }
    Ok(output.stdout)
}

#[derive(Debug)]
pub struct SourceFile {
    pub path: String,
    pub text: String,
    pub hash: String,
}

#[derive(Debug)]
pub struct Snapshot {
    pub files: Vec<SourceFile>,
    pub tree: Option<String>,
}

impl Snapshot {
    pub fn capture(root: &Path, staged: bool) -> Result<Self> {
        let tree = staged
            .then(|| git(root, &["write-tree"], None))
            .transpose()?
            .map(|bytes| String::from_utf8(bytes).map(|s| s.trim().to_owned()))
            .transpose()?;
        let listing = if let Some(tree) = &tree {
            git(root, &["ls-tree", "-rz", tree], None)?
        } else {
            git(root, &["ls-files", "--stage", "-z"], None)?
        };
        let mut entries = BTreeMap::new();
        for entry in listing.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let tab = entry
                .iter()
                .position(|b| *b == b'\t')
                .context("invalid Git file record")?;
            let header = std::str::from_utf8(&entry[..tab])?
                .split_whitespace()
                .collect::<Vec<_>>();
            ensure!(header.len() == 3, "invalid Git file header");
            if !staged {
                ensure!(
                    header[2] == "0",
                    "resolve unmerged Git entries before indexing"
                );
            }
            let path = std::str::from_utf8(&entry[tab + 1..])
                .context("selected file paths must be UTF-8")?
                .to_owned();
            let oid = if staged { header[2] } else { header[1] };
            entries.insert(path, (header[0].to_owned(), oid.to_owned()));
        }
        let input = entries
            .keys()
            .flat_map(|path| path.bytes().chain([0]))
            .collect();
        let mut args = vec!["check-attr", "-z"];
        let source_arg;
        if let Some(tree) = &tree {
            source_arg = format!("--source={tree}");
            args.push(&source_arg);
        }
        args.extend(["--stdin", "den-knowledge"]);
        let attrs = git(root, &args, Some(input))?;
        let fields: Vec<_> = attrs.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
        ensure!(
            fields.len().is_multiple_of(3),
            "invalid Git attribute result"
        );
        let mut files = Vec::new();
        for record in fields.as_chunks::<3>().0 {
            if matches!(record[2], b"unset" | b"unspecified") {
                continue;
            }
            let path = std::str::from_utf8(record[0])?;
            ensure!(
                record[2] == b"set",
                "{path}: use den-knowledge or -den-knowledge without a value"
            );
            ensure!(
                !path.starts_with(".den/"),
                "cannot index den's own state: {path}"
            );
            let (mode, oid) = entries
                .get(path)
                .context("attribute path absent from Git listing")?;
            ensure!(
                matches!(mode.as_str(), "100644" | "100755"),
                "{path}: only regular files are supported (no symlinks or submodules)"
            );
            let bytes = if staged {
                git(root, &["cat-file", "blob", oid], None)?
            } else {
                let full = root.join(path);
                let metadata = match fs::symlink_metadata(&full) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error).with_context(|| format!("read {path}")),
                };
                ensure!(
                    metadata.is_file(),
                    "{path}: expected a regular worktree file"
                );
                ensure!(
                    full.canonicalize()?.starts_with(root),
                    "{path}: path escapes repository"
                );
                fs::read(full).with_context(|| format!("read {path}"))?
            };
            ensure!(
                !bytes.contains(&0),
                "{path}: binary content is not supported"
            );
            let digest = hash(&bytes);
            let text = String::from_utf8(bytes)
                .with_context(|| format!("{path}: content must be UTF-8"))?;
            files.push(SourceFile {
                path: path.to_owned(),
                text,
                hash: digest,
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Self { files, tree })
    }

    pub fn validate(&self, root: &Path, staged: bool) -> Result<()> {
        let latest = Self::capture(root, staged)?;
        let same = self.tree == latest.tree
            && self
                .files
                .iter()
                .map(|f| (&f.path, &f.hash))
                .eq(latest.files.iter().map(|f| (&f.path, &f.hash)));
        if !same {
            bail!("source changed during indexing; previous index retained, rerun den index");
        }
        Ok(())
    }
}
