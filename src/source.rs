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
    Ok(git_path(&cwd, &["--show-toplevel"])?.canonicalize()?)
}

pub fn git_path(root: &Path, args: &[&str]) -> Result<PathBuf> {
    let mut command = vec!["rev-parse", "--path-format=absolute"];
    command.extend_from_slice(args);
    let output = git(root, &command, None)?;
    let path = std::str::from_utf8(&output)?;
    let path = PathBuf::from(path.strip_suffix('\n').unwrap_or(path));
    ensure!(
        path.is_absolute(),
        "expected absolute path from git rev-parse"
    );
    Ok(path)
}

pub(crate) fn git(root: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>> {
    git_with_index(root, args, input, None)
}

fn git_with_index(
    root: &Path,
    args: &[&str],
    input: Option<Vec<u8>>,
    index_file: Option<&Path>,
) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    if let Some(index) = index_file {
        ensure!(index.is_absolute(), "expected absolute Git index path");
        command.env("GIT_INDEX_FILE", index);
    }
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
    let top = path.split('/').next().unwrap();
    ensure!(
        top != ".den" && !(cfg!(windows) && top.eq_ignore_ascii_case(".den")),
        "cannot index den's own state: {path}"
    );
    #[cfg(windows)]
    ensure!(
        path.split('/').all(windows_component),
        "invalid Windows source path: {path}"
    );
    Ok(())
}

pub(crate) fn read_worktree(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    validate_path(path)?;
    let full = root.join(path);
    let metadata = match fs::symlink_metadata(&full) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {path}")),
    };
    ensure!(
        metadata.is_file(),
        "{path}: expected a regular worktree file"
    );
    let canonical = full.canonicalize()?;
    let relative = canonical
        .strip_prefix(root.canonicalize()?)
        .with_context(|| format!("{path}: path escapes repository"))?;
    // A junction or symlink in a parent directory can redirect an otherwise
    // ordinary Git path back into the local state directory.
    if let Some(first) = relative.iter().next().and_then(|part| part.to_str()) {
        validate_path(first)?;
    }
    Ok(Some(
        fs::read(full).with_context(|| format!("read {path}"))?,
    ))
}

fn core_autocrlf(root: &Path) -> Result<bool> {
    let args = [
        "config",
        "--type=bool-or-str",
        "--default=false",
        "--get",
        "core.autocrlf",
    ];
    let value = git(root, &args, None)?;
    Ok(matches!(value.trim_ascii(), b"true" | b"input"))
}

fn converts_crlf(text: &[u8], eol: &[u8], crlf: &[u8], autocrlf: bool) -> bool {
    // Legacy crlf is used only in the absence of a text attribute. Both
    // core.autocrlf=input and eol=lf still clean CRLF on the way into Git.
    match text {
        b"unset" => false,
        b"set" | b"auto" => true,
        _ => match crlf {
            b"unset" => false,
            b"set" | b"input" => true,
            _ => matches!(eol, b"lf" | b"crlf") || autocrlf,
        },
    }
}

#[derive(Debug)]
pub struct SourceFile {
    pub path: String,
    pub text: String,
    pub hash: String,
    pub allow_crlf: bool,
}

#[derive(Debug)]
pub struct Snapshot {
    pub files: Vec<SourceFile>,
    pub tree: Option<String>,
    index_file: Option<PathBuf>,
}

impl Snapshot {
    pub fn capture(root: &Path, staged: bool) -> Result<Self> {
        Self::capture_with_index(root, staged, None)
    }

    pub(crate) fn capture_with_index(
        root: &Path,
        staged: bool,
        index_file: Option<PathBuf>,
    ) -> Result<Self> {
        let tree = staged
            .then(|| git_with_index(root, &["write-tree"], None, index_file.as_deref()))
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
        if staged {
            args.extend(["text", "eol", "crlf"]);
        }
        let autocrlf = staged && core_autocrlf(root)?;
        let attrs = git(root, &args, Some(input))?;
        let mut fields = attrs.split(|b| *b == 0);
        let mut files = Vec::new();
        #[cfg(windows)]
        let mut selected = std::collections::HashSet::new();
        for (path, (mode, oid)) in entries {
            // check-attr -z emits path, attribute, value for each requested
            // attribute of every input path. Empty values are significant.
            let mut attr = |name: &[u8]| {
                ensure!(
                    fields.next() == Some(path.as_bytes()) && fields.next() == Some(name),
                    "invalid Git attribute record for {path}"
                );
                fields.next().context("missing Git attribute value")
            };
            let value = attr(b"den-knowledge")?;
            let converts =
                staged && converts_crlf(attr(b"text")?, attr(b"eol")?, attr(b"crlf")?, autocrlf);
            if matches!(value, b"unset" | b"unspecified") {
                continue;
            }
            ensure!(
                value == b"set",
                "{path}: use den-knowledge or -den-knowledge without a value"
            );
            ensure!(
                matches!(mode.as_str(), "100644" | "100755"),
                "{path}: only regular files are supported (no symlinks or submodules)"
            );
            #[cfg(windows)]
            ensure!(
                selected.insert(path.to_lowercase()),
                "ambiguous Windows source path: {path}"
            );
            let bytes = if staged {
                validate_path(&path)?;
                git(root, &["cat-file", "blob", &oid], None)?
            } else if let Some(bytes) = read_worktree(root, &path)? {
                bytes
            } else {
                continue;
            };
            let allow_crlf = converts && !bytes.contains(&b'\r');
            ensure!(
                !bytes.contains(&0),
                "{path}: binary content is not supported"
            );
            let digest = hash(&bytes);
            let text = String::from_utf8(bytes)
                .with_context(|| format!("{path}: content must be UTF-8"))?;
            files.push(SourceFile {
                path,
                text,
                hash: digest,
                allow_crlf,
            });
        }
        Ok(Self {
            files,
            tree,
            index_file,
        })
    }

    pub fn validate(&self, root: &Path, staged: bool) -> Result<()> {
        let latest = Self::capture_with_index(root, staged, self.index_file.clone())?;
        let same = self.tree == latest.tree
            && self
                .files
                .iter()
                .map(|f| (&f.path, &f.hash, f.allow_crlf))
                .eq(latest
                    .files
                    .iter()
                    .map(|f| (&f.path, &f.hash, f.allow_crlf)));
        if !same {
            bail!("source changed during indexing; previous index retained, rerun den index");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
