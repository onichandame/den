//! Select worktree documents and load their text at most once per request.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, SystemTime},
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

#[derive(Debug, Default)]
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

    fn resolve(&self, path: &str) -> Result<Option<(PathBuf, fs::Metadata)>> {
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
            if !self.eligible.contains(target) {
                return Ok(None);
            }
            let metadata = resolved.symlink_metadata()?;
            if !metadata.is_file() {
                return Ok(None);
            }
            if !self.placeholders.contains(target) {
                return Ok(Some((resolved, metadata)));
            }
            let bytes = fs::read(&resolved).with_context(|| format!("read {path}"))?;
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
    validate_path(path)?;
    Worktree::discover(root)?
        .0
        .resolve(path)?
        .map(|(resolved, _)| fs::read(resolved).with_context(|| format!("read {path}")))
        .transpose()
}

// File identities distinguish old trees moved into the same paths. A link
// may become an ordinary draft without the placeholder bytes changing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Identity {
    pub id: Option<Vec<u8>>,
    pub is_link: bool,
}

pub(crate) type IndexedFiles = HashMap<String, (String, Identity)>;

#[cfg(unix)]
fn file_info(_: &Path, meta: &fs::Metadata) -> Option<(Vec<u8>, SystemTime)> {
    use std::os::unix::fs::MetadataExt;
    if meta.ino() == 0 {
        return None;
    }
    let changed = SystemTime::UNIX_EPOCH.checked_add(Duration::new(
        meta.ctime().try_into().ok()?,
        meta.ctime_nsec().try_into().ok()?,
    ))?;
    let id = [meta.dev().to_le_bytes(), meta.ino().to_le_bytes()].concat();
    Some((id, changed))
}

#[cfg(windows)]
fn file_info(path: &Path, _: &fs::Metadata) -> Option<(Vec<u8>, SystemTime)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES,
    };
    let file = fs::File::options()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES)
        .open(path)
        .ok()?;
    let mut basic = FILE_BASIC_INFO::default();
    let mut info = FILE_ID_INFO::default();
    // SAFETY: both calls use the same live handle and the output buffers
    // match their respective information classes.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            ) != 0
    };
    if !ok || info.FileId.Identifier == [0; 16] {
        return None;
    }
    let mut id = info.VolumeSerialNumber.to_le_bytes().to_vec();
    id.extend_from_slice(&info.FileId.Identifier);
    // Windows counts 100 ns ticks from 1601.
    let ticks = u64::try_from(basic.ChangeTime)
        .ok()?
        .checked_sub(116_444_736_000_000_000)?;
    let changed = SystemTime::UNIX_EPOCH.checked_add(Duration::new(
        ticks / 10_000_000,
        (ticks % 10_000_000) as u32 * 100,
    ))?;
    Some((id, changed))
}

pub(crate) fn unix_ns(time: SystemTime) -> Option<i64> {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos()
        .try_into()
        .ok()
}

fn safe_after(modified: SystemTime, changed: SystemTime) -> Option<i64> {
    // Allow for a filesystem clock tick, including coarse timestamps.
    let bound = |time| {
        let ns = unix_ns(time)?;
        let margin = if ns % 1_000_000_000 == 0 {
            1_000_000_000
        } else {
            10_000_000
        };
        ns.checked_add(margin)
    };
    Some(bound(modified)?.max(bound(changed)?))
}

#[derive(Debug)]
pub struct SourceFile {
    pub hash: String,
    pub(crate) identity: Identity,
    pub(crate) safe_after_ns: Option<i64>,
    // A failed lazy read is also final for this request, even if retrieval widens.
    text: OnceLock<Option<Arc<str>>>,
}

impl SourceFile {
    #[cfg(test)]
    pub(crate) fn from_text(text: &str) -> Self {
        Self {
            hash: hash(text.as_bytes()),
            identity: Identity::default(),
            safe_after_ns: None,
            text: OnceLock::from(Some(Arc::from(text))),
        }
    }

    pub fn text(&self) -> Option<&str> {
        self.text.get()?.as_deref()
    }
}

#[derive(Default, Debug)]
pub struct DocumentCache {
    entries: hashlink::LinkedHashMap<String, Arc<str>>,
    bytes: usize,
}

impl DocumentCache {
    const LIMIT: usize = 16 * 1024 * 1024;

    fn insert(&mut self, hash: &str, text: &Arc<str>) {
        if text.len() > Self::LIMIT || self.entries.to_back(hash).is_some() {
            return;
        }
        self.bytes += text.len();
        self.entries.insert(hash.to_owned(), text.clone());
        while self.bytes > Self::LIMIT || self.entries.len() > 4096 {
            self.bytes -= self.entries.pop_front().unwrap().1.len();
        }
    }
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub files: BTreeMap<String, SourceFile>,
    worktree: Worktree,
    pub cache: Option<Arc<Mutex<DocumentCache>>>,
}

impl Snapshot {
    pub fn capture(root: &Path) -> Result<Self> {
        Self::scan(root, None, None, &HashMap::new())
    }

    pub(crate) fn document(&self, path: &str) -> Option<(&str, &str)> {
        let file = self.files.get(path)?;
        let text = file
            .text
            .get_or_init(|| {
                if let Some(cache) = &self.cache {
                    if let Some(cached) = cache.lock().unwrap().entries.get(&file.hash) {
                        return Some(cached.clone());
                    }
                }
                // Re-resolve inside the selected worktree before a deferred read.
                let (resolved, _) = self.worktree.resolve(path).ok()??;
                let bytes = fs::read(resolved).ok()?;
                if hash(&bytes) != file.hash {
                    return None;
                }
                Some(Arc::from(std::str::from_utf8(&bytes).ok()?))
            })
            .as_ref()?;
        if let Some(cache) = &self.cache {
            cache.lock().unwrap().insert(&file.hash, text);
        }
        Some((&file.hash, text))
    }

    pub(crate) fn scan(
        root: &Path,
        pool: Option<&ThreadPool>,
        cutoff: Option<i64>,
        indexed: &IndexedFiles,
    ) -> Result<Self> {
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
            validate_path(path)?;
            selected.push(path);
        }

        let read = |path: &str| -> Result<Option<SourceFile>> {
            let Some((resolved, meta)) = worktree.resolve(path)? else {
                return Ok(None);
            };
            let is_link = resolved != worktree.root.join(path);
            let (id, safe_after_ns) = match file_info(&resolved, &meta) {
                Some((id, changed)) => (
                    Some(id),
                    meta.modified().ok().and_then(|m| safe_after(m, changed)),
                ),
                None => (None, None),
            };
            let identity = Identity { id, is_link };
            if let (Some((digest, prior)), Some(after), Some(since)) =
                (indexed.get(path), safe_after_ns, cutoff)
            {
                if !is_link && prior == &identity && after < since {
                    return Ok(Some(SourceFile {
                        hash: digest.clone(),
                        identity,
                        safe_after_ns,
                        text: OnceLock::new(),
                    }));
                }
            }
            let bytes = fs::read(&resolved).with_context(|| format!("read {path}"))?;
            ensure!(
                !bytes.contains(&0),
                "{path}: binary content is not supported"
            );
            let text = std::str::from_utf8(&bytes)
                .with_context(|| format!("{path}: content must be UTF-8"))?;
            Ok(Some(SourceFile {
                hash: hash(&bytes),
                identity,
                safe_after_ns,
                text: OnceLock::from(Some(Arc::from(text))),
            }))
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
        Ok(Self {
            files,
            worktree,
            cache: None,
        })
    }

    /// Explicit diagnostic for callers. Search never performs this second scan.
    pub fn validate(&self, root: &Path) -> Result<()> {
        let latest = Self::capture(root)?;
        ensure!(
            self.files
                .iter()
                .map(|(path, file)| (path, &file.hash))
                .eq(latest.files.iter().map(|(path, file)| (path, &file.hash))),
            "source changed"
        );
        Ok(())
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
        let parallel = Snapshot::scan(root, Some(&pool), None, &HashMap::new()).unwrap();
        assert_eq!(parallel.files.len(), 32);
        for (path, file) in &parallel.files {
            assert_eq!(file.text(), serial.files[path].text());
            assert_eq!(file.hash, serial.files[path].hash);
        }
        serial.validate(root).unwrap();
        fs::remove_file(root.join("7.md")).unwrap();
        assert!(serial.validate(root).is_err());
        for name in ["3.md", "11.md"] {
            fs::write(root.join(name), b"binary\0").unwrap();
        }
        let error = Snapshot::capture(root).unwrap_err().to_string();
        assert_eq!(serial.validate(root).unwrap_err().to_string(), error);
        assert_eq!(
            Snapshot::scan(root, Some(&pool), None, &HashMap::new())
                .unwrap_err()
                .to_string(),
            error
        );
    }

    #[test]
    fn warm_scan_defers_indexed_text_and_validates_cache_misses_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"], None).unwrap();
        fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
        for path in ["cached.md", "other.md", "new.md"] {
            fs::write(root.join(path), path).unwrap();
        }
        let mut cold = Snapshot::capture(root).unwrap();
        let mut indexed: HashMap<_, _> = cold
            .files
            .iter()
            .map(|(path, file)| (path.clone(), (file.hash.clone(), file.identity.clone())))
            .collect();
        indexed.remove("new.md");
        let cache = Arc::new(Mutex::new(DocumentCache::default()));
        cold.cache = Some(cache.clone());
        cold.document("cached.md").unwrap();
        let cached = cache.lock().unwrap().entries.front().unwrap().1.clone();
        assert_eq!(cache.lock().unwrap().entries.len(), 1);

        // Simulate an old, stable timestamp without sleeping.
        let mut warm = Snapshot::scan(root, None, Some(i64::MAX), &indexed).unwrap();
        warm.cache = Some(cache.clone());
        assert_eq!(warm.files["new.md"].text(), Some("new.md"));
        assert_eq!(warm.files["cached.md"].text(), None);
        assert_eq!(warm.files["other.md"].text(), None);
        let path = root.join("other.md");
        fs::write(&path, "different").unwrap();
        assert!(warm.document("other.md").is_none());
        fs::write(&path, "other.md").unwrap();
        assert!(warm.document("other.md").is_none());
        assert_eq!(cache.lock().unwrap().entries.len(), 1);
        assert!(std::ptr::eq(
            &*cached,
            warm.document("cached.md").unwrap().1
        ));

        let retry = Snapshot::scan(root, None, Some(i64::MAX), &indexed).unwrap();
        assert_eq!(retry.document("other.md").unwrap().1, "other.md");
        fs::remove_file(path).unwrap();
        assert_eq!(retry.document("other.md").unwrap().1, "other.md");
    }

    #[test]
    fn ancestor_swap_rereads_only_the_replaced_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"], None).unwrap();
        fs::write(root.join(".gitattributes"), "docs/**/*.md den-knowledge\n").unwrap();
        for (folder, text) in [("docs/a", "old"), ("next", "new"), ("docs/b", "keep")] {
            let parent = root.join(folder).join("deep");
            fs::create_dir_all(&parent).unwrap();
            fs::write(parent.join("file.md"), text).unwrap();
        }
        let cold = Snapshot::capture(root).unwrap();
        let indexed = cold
            .files
            .iter()
            .map(|(path, file)| (path.clone(), (file.hash.clone(), file.identity.clone())))
            .collect();
        // File identity still matters when the entire tree predates the cutoff.
        fs::rename(root.join("docs/a"), root.join("retired")).unwrap();
        fs::rename(root.join("next"), root.join("docs/a")).unwrap();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let warm = Snapshot::scan(root, Some(&pool), Some(i64::MAX), &indexed).unwrap();
        assert_eq!(warm.files["docs/a/deep/file.md"].text(), Some("new"));
        assert_eq!(warm.files["docs/b/deep/file.md"].text(), None);
    }

    #[test]
    fn former_link_placeholder_becomes_a_plain_draft_even_with_warm_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"], None).unwrap();
        git(root, &["config", "core.symlinks", "false"], None).unwrap();
        fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
        fs::write(root.join("first.txt"), "target body").unwrap();
        fs::write(root.join("alias.md"), "first.txt").unwrap();
        let oid = git(
            root,
            &["hash-object", "-w", "--no-filters", "alias.md"],
            None,
        )
        .unwrap();
        let entry = format!(
            "120000,{},alias.md",
            std::str::from_utf8(&oid).unwrap().trim()
        );
        git(
            root,
            &["update-index", "--add", "--cacheinfo", &entry],
            None,
        )
        .unwrap();
        let mut cold = Snapshot::capture(root).unwrap();
        let cache = Arc::new(Mutex::new(DocumentCache::default()));
        cold.cache = Some(cache.clone());
        let (digest, text) = cold.document("alias.md").unwrap();
        assert_eq!(text, "target body");
        let indexed = HashMap::from([(
            "alias.md".to_owned(),
            (digest.to_owned(), cold.files["alias.md"].identity.clone()),
        )]);
        git(root, &["rm", "--cached", "alias.md"], None).unwrap();
        let mut warm = Snapshot::scan(root, None, Some(i64::MAX), &indexed).unwrap();
        warm.cache = Some(cache);
        assert_eq!(warm.document("alias.md").unwrap().1, "first.txt");
    }

    #[test]
    fn cache_evicts_least_recently_used_text_and_skips_oversized_documents() {
        let mut cache = DocumentCache::default();
        let half: Arc<str> = "x".repeat(DocumentCache::LIMIT / 2).into();
        cache.insert("a", &half);
        cache.insert("b", &half);
        cache.insert("a", &half);
        cache.insert("c", &Arc::from("c"));
        assert!(cache.entries.contains_key("a"));
        assert!(!cache.entries.contains_key("b"));
        cache.insert("large", &"x".repeat(DocumentCache::LIMIT + 1).into());
        assert_eq!(cache.bytes, half.len() + 1);
        assert_eq!(cache.entries.len(), 2);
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
