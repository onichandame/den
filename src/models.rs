//! Persistent model storage, separate from portable project references.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use hf_hub::{
    api::sync::{Api, ApiBuilder},
    Cache, Repo, RepoType,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod bundle;
pub use bundle::Bundle;

const ORT_VERSION: &str = "1.22.0";

pub const BEKKO: &str = "hotchpotch/bekko-embedding-v1-a8m";
pub const DEFAULT_REVISION: &str = "c721113d59a1d91b447450324f51c4b3332c924a";
const FILES: [&str; 2] = ["onnx/model.onnx", "tokenizer.json"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRef {
    pub model: String,
    pub revision: String,
}

impl ModelRef {
    pub fn new(model: String, revision: String) -> Result<Self> {
        ensure!(model == BEKKO, "unsupported model: {model}");
        ensure!(
            revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "revision must be a full 40-character HF commit hash"
        );
        Ok(Self {
            model,
            revision: revision.to_ascii_lowercase(),
        })
    }

    pub fn read(project: &Path) -> Result<Option<Self>> {
        let path = project.join(".den/model.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let reference: Self =
                    serde_json::from_slice(&bytes).context("read project model reference")?;
                Ok(Some(Self::new(reference.model, reference.revision)?))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
        }
    }

    pub fn write(&self, project: &Path) -> Result<()> {
        atomic_json(&project.join(".den/model.json"), self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Artifact {
    filename: String,
    size: u64,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    reference: ModelRef,
    files: Vec<Artifact>,
}

#[derive(Deserialize)]
struct RemoteInfo {
    sha: String,
    siblings: Vec<RemoteFile>,
}
#[derive(Deserialize)]
struct RemoteFile {
    rfilename: String,
    size: Option<u64>,
    lfs: Option<Lfs>,
}
#[derive(Deserialize)]
struct Lfs {
    sha256: String,
    size: u64,
}

pub struct ModelStore {
    root: PathBuf,
    endpoint: String,
}

#[derive(Debug)]
pub struct ModelFiles {
    pub reference: ModelRef,
    pub model: PathBuf,
    pub model_sha256: String,
    pub tokenizer: PathBuf,
}

impl ModelStore {
    /// XDG_DATA_HOME is a platform storage convention, not HF configuration.
    pub fn new(data_dir: Option<&Path>) -> Result<Self> {
        let root = match data_dir {
            Some(path) => path.to_path_buf(),
            None => dirs::data_dir()
                .context("cannot locate user data directory; pass --data-dir")?
                .join("den"),
        };
        let root = if root.is_absolute() {
            root
        } else {
            std::env::current_dir()?.join(root)
        };
        Ok(Self {
            root,
            endpoint: "https://huggingface.co".to_owned(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Locate a runtime installed in den's persistent data directory.
    /// Explicit CLI paths remain the override for development and other platforms.
    #[cfg(windows)]
    pub fn runtime(&self) -> Result<PathBuf> {
        // x64 and ARM64 archives use the same DLL name. Only reuse this target's copy.
        let (asset, _, library) = runtime_asset()?;
        let path = self
            .root
            .join("runtime")
            .join(asset)
            .join("lib")
            .join(library);
        path.canonicalize()
            .with_context(|| format!("resolve ONNX Runtime library {}", path.display()))
    }

    #[cfg(not(windows))]
    pub fn runtime(&self) -> Result<PathBuf> {
        let mut candidates = Vec::new();
        let mut pending = vec![self.root.join("runtime")];
        while let Some(directory) = pending.pop() {
            if !directory.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&directory)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.file_name().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with("libonnxruntime.so") || name == "libonnxruntime.dylib"
                }) {
                    // Package layouts commonly expose unversioned symlinks
                    // beside the real SONAME. Resolve and deduplicate them.
                    candidates.push(path.canonicalize().with_context(|| {
                        format!("resolve ONNX Runtime library {}", path.display())
                    })?);
                }
            }
        }
        candidates.sort();
        candidates.dedup();
        match candidates.as_slice() {
            [runtime] => Ok(runtime.clone()),
            [] => bail!(
                "ONNX Runtime is not installed; run model/runtime setup or pass --runtime <shared-library>"
            ),
            _ => bail!(
                "multiple ONNX Runtime libraries found; pass --runtime <shared-library>"
            ),
        }
    }

    pub fn ensure_runtime(&self) -> Result<PathBuf> {
        if let Ok(path) = self.runtime() {
            return Ok(path);
        }
        let (asset, archive_ext, library) = runtime_asset()?;
        let runtime_dir = self.root.join("runtime");
        fs::create_dir_all(&runtime_dir)?;
        // Multiple explicit fetches can finish model preparation concurrently.
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(runtime_dir.join("install.lock"))?;
        lock.lock()?;
        let target = runtime_dir.join(asset);
        let library_path = target.join("lib").join(library);
        if library_path.exists() {
            return Ok(library_path);
        }
        fs::create_dir_all(&target)?;
        let archive = self
            .root
            .join("runtime")
            .join(format!("{asset}.{archive_ext}"));
        let url = format!("https://github.com/microsoft/onnxruntime/releases/download/v{ORT_VERSION}/{asset}.{archive_ext}");
        let response = ureq::get(&url).call().context("download ONNX Runtime")?;
        let mut file = File::create(&archive)?;
        std::io::copy(&mut response.into_reader(), &mut file)?;
        file.sync_all()?;
        drop(file);
        let temporary = target.with_extension("partial");
        if temporary.exists() {
            fs::remove_dir_all(&temporary)?;
        }
        fs::create_dir_all(&temporary)?;
        if archive_ext == "tgz" {
            let input = flate2::read::GzDecoder::new(File::open(&archive)?);
            tar::Archive::new(input).unpack(&temporary)?;
        } else {
            let mut archive_file = zip::ZipArchive::new(File::open(&archive)?)?;
            for index in 0..archive_file.len() {
                let mut entry = archive_file.by_index(index)?;
                let Some(relative) = entry.enclosed_name() else {
                    continue;
                };
                let output = temporary.join(relative);
                if entry.is_dir() {
                    fs::create_dir_all(&output)?;
                } else {
                    if let Some(parent) = output.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    std::io::copy(&mut entry, &mut File::create(output)?)?;
                }
            }
        }
        let extracted = fs::read_dir(&temporary)?
            .next()
            .context("empty ONNX Runtime archive")??
            .path();
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        fs::rename(extracted, &target)?;
        fs::remove_dir_all(&temporary)?;
        fs::remove_file(archive)?;
        ensure!(
            library_path.exists(),
            "ONNX Runtime archive did not contain expected library"
        );
        Ok(library_path)
    }

    fn hub(&self) -> PathBuf {
        self.root.join("models/hub")
    }

    fn api(&self) -> Result<Api> {
        // Never call from_env(), use a cached login, or inherit HF endpoint settings.
        Ok(ApiBuilder::from_cache(Cache::new(self.hub()))
            .with_endpoint(self.endpoint.clone())
            .with_token(None)
            .with_retries(3)
            .with_progress(false)
            .build()?)
    }

    pub fn resolve_current(&self) -> Result<ModelRef> {
        let info = self
            .api()?
            .repo(Repo::new(BEKKO.to_owned(), RepoType::Model))
            .info()?;
        ModelRef::new(BEKKO.to_owned(), info.sha)
    }

    fn record(&self, reference: &ModelRef) -> PathBuf {
        self.root
            .join("models/records")
            .join(&reference.model)
            .join(format!("{}.json", reference.revision))
    }

    /// Search may only read already installed files. Only explicit preparation
    /// can fetch missing metadata or blobs.
    pub fn local(&self, reference: &ModelRef) -> Result<ModelFiles> {
        let reference = ModelRef::new(reference.model.clone(), reference.revision.clone())?;
        let record = self.record(&reference);
        let bytes = fs::read(&record).with_context(|| format!(
            "cannot use local model {}@{}. Install the full den archive or run `den model fetch --revision {}` with the same data directory",
            reference.model, reference.revision, reference.revision
        ))?;
        let manifest = serde_json::from_slice(&bytes).context("invalid model manifest")?;
        self.resolve_files(reference, &manifest, false)
    }

    pub fn ensure(&self, reference: &ModelRef) -> Result<ModelFiles> {
        let reference = ModelRef::new(reference.model.clone(), reference.revision.clone())?;
        let record = self.record(&reference);
        let lock_dir = self.root.join("models/locks").join(&reference.model);
        fs::create_dir_all(&lock_dir)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_dir.join(format!("{}.lock", reference.revision)))?;
        lock.lock()?;
        let repo = Repo::with_revision(
            reference.model.clone(),
            RepoType::Model,
            reference.revision.clone(),
        );
        let manifest = match fs::read(&record) {
            Ok(bytes) => {
                serde_json::from_slice::<Manifest>(&bytes).context("invalid model manifest")?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let remote: RemoteInfo = self
                    .api()?
                    .repo(repo.clone())
                    .info_request()
                    .query("blobs", "true")
                    .call()?
                    .into_json()?;
                ensure!(
                    remote.sha == reference.revision,
                    "HF returned a different commit"
                );
                let mut files = Vec::new();
                for filename in FILES {
                    let file = remote
                        .siblings
                        .iter()
                        .find(|file| file.rfilename == filename)
                        .with_context(|| format!("missing required artifact {filename}"))?;
                    // Bekko's model and tokenizer are both LFS objects: verify remote SHA-256.
                    let lfs = file
                        .lfs
                        .as_ref()
                        .with_context(|| format!("{filename} has no published LFS SHA-256"))?;
                    ensure!(
                        lfs.sha256.len() == 64 && lfs.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                        "invalid LFS hash"
                    );
                    ensure!(
                        lfs.size > 0 && file.size.is_none_or(|size| size == lfs.size),
                        "invalid file size"
                    );
                    files.push(Artifact {
                        filename: filename.to_owned(),
                        size: lfs.size,
                        sha256: lfs.sha256.to_ascii_lowercase(),
                    });
                }
                Manifest {
                    schema: 1,
                    reference: reference.clone(),
                    files,
                }
            }
            Err(error) => return Err(error.into()),
        };
        let files = self.resolve_files(reference, &manifest, true)?;
        atomic_json(&record, &manifest)?;
        Ok(files)
    }

    fn resolve_files(
        &self,
        reference: ModelRef,
        manifest: &Manifest,
        download: bool,
    ) -> Result<ModelFiles> {
        ensure!(
            manifest.schema == 1 && manifest.reference == reference,
            "manifest identity mismatch"
        );
        ensure!(
            manifest.files.len() == FILES.len()
                && FILES
                    .iter()
                    .all(|name| manifest.files.iter().any(|file| file.filename == *name)),
            "unexpected model file set"
        );
        let repo = Repo::with_revision(
            reference.model.clone(),
            RepoType::Model,
            reference.revision.clone(),
        );
        let cached = Cache::new(self.hub()).repo(repo.clone());
        let mut paths = Vec::new();
        for artifact in &manifest.files {
            ensure!(safe_relative(&artifact.filename), "invalid artifact path");
            let path = match cached.get(&artifact.filename) {
                Some(path) => path,
                None => {
                    ensure!(download, "missing cached {}. Run `den model fetch --revision {}` with the same data directory", artifact.filename, reference.revision);
                    eprintln!(
                        "Downloading {}@{} {} ({} bytes)",
                        reference.model, reference.revision, artifact.filename, artifact.size
                    );
                    self.api()?.repo(repo.clone()).get(&artifact.filename)?
                }
            };
            verify(&path, artifact).with_context(|| {
                format!(
                    "model artifact corrupt: {}; no automatic replacement performed",
                    artifact.filename
                )
            })?;
            paths.push((artifact, path));
        }
        let (weights, model) = paths
            .iter()
            .find(|(file, _)| file.filename == FILES[0])
            .context("model missing")?;
        Ok(ModelFiles {
            reference,
            model: model.clone(),
            model_sha256: weights.sha256.clone(),
            tokenizer: paths
                .iter()
                .find(|(file, _)| file.filename == FILES[1])
                .context("tokenizer missing")?
                .1
                .clone(),
        })
    }

    pub fn installed(&self) -> Result<Vec<ModelRef>> {
        let dir = self.root.join("models/records").join(BEKKO);
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut installed = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                let manifest: Manifest = serde_json::from_slice(&fs::read(path)?)?;
                installed.push(ModelRef::new(
                    manifest.reference.model,
                    manifest.reference.revision,
                )?);
            }
        }
        installed.sort_by(|a, b| a.revision.cmp(&b.revision));
        Ok(installed)
    }
}

fn safe_relative(value: &str) -> bool {
    !value.is_empty()
        && Path::new(value)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn runtime_asset() -> Result<(&'static str, &'static str, &'static str)> {
    let target = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    runtime_asset_for(&target)
}

fn runtime_asset_for(target: &str) -> Result<(&'static str, &'static str, &'static str)> {
    match target {
        "linux-aarch64" => Ok((
            "onnxruntime-linux-aarch64-1.22.0",
            "tgz",
            "libonnxruntime.so.1.22.0",
        )),
        "linux-x86_64" => Ok((
            "onnxruntime-linux-x64-1.22.0",
            "tgz",
            "libonnxruntime.so.1.22.0",
        )),
        "macos-aarch64" => Ok((
            "onnxruntime-osx-arm64-1.22.0",
            "tgz",
            "libonnxruntime.1.22.0.dylib",
        )),
        "macos-x86_64" => Ok((
            "onnxruntime-osx-x86_64-1.22.0",
            "tgz",
            "libonnxruntime.1.22.0.dylib",
        )),
        "windows-x86_64" => Ok(("onnxruntime-win-x64-1.22.0", "zip", "onnxruntime.dll")),
        "windows-aarch64" => Ok(("onnxruntime-win-arm64-1.22.0", "zip", "onnxruntime.dll")),
        _ => bail!(
            "unsupported platform for automatic ONNX Runtime download: {target}; pass --runtime"
        ),
    }
}

fn verify(path: &Path, artifact: &Artifact) -> Result<()> {
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == artifact.size,
        "file length mismatch"
    );
    verify_hash(file, &artifact.sha256)
}

fn verify_hash(mut file: File, expected: &str) -> Result<()> {
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    ensure!(
        format!("{:x}", digest.finalize()) == expected,
        "SHA-256 mismatch"
    );
    Ok(())
}

fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("missing parent directory")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, value)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub fn select_reference(
    _store: &ModelStore,
    project: Option<&Path>,
    revision: Option<&str>,
) -> Result<ModelRef> {
    if let Some(revision) = revision {
        return ModelRef::new(BEKKO.to_owned(), revision.to_owned());
    }
    if let Some(project) = project {
        if let Some(reference) = ModelRef::read(project)? {
            return Ok(reference);
        }
    }
    ModelRef::new(BEKKO.to_owned(), DEFAULT_REVISION.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_runtime_archives_match_the_process_architecture() {
        for (arch, asset_arch) in [("x86_64", "x64"), ("aarch64", "arm64")] {
            let (asset, extension, library) =
                runtime_asset_for(&format!("windows-{arch}")).unwrap();
            assert_eq!(asset, format!("onnxruntime-win-{asset_arch}-{ORT_VERSION}"));
            assert_eq!(extension, "zip");
            assert_eq!(library, "onnxruntime.dll");
        }
        assert!(runtime_asset_for("windows-x86").is_err());
    }

    #[test]
    fn project_reference_is_portable() {
        let dir = tempfile::tempdir().unwrap();
        let reference = ModelRef::new(BEKKO.to_owned(), "a".repeat(40)).unwrap();
        reference.write(dir.path()).unwrap();
        assert_eq!(ModelRef::read(dir.path()).unwrap(), Some(reference));
        let json = fs::read_to_string(dir.path().join(".den/model.json")).unwrap();
        assert!(!json.contains(dir.path().to_str().unwrap()));
        assert!(!json.contains("data_dir"));
    }

    #[test]
    fn project_pin_is_reused_and_explicit_revision_does_not_persist_early() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ModelStore::new(Some(dir.path())).unwrap();
        store.endpoint = "http://127.0.0.1:0".to_owned();
        let pinned = ModelRef::new(BEKKO.to_owned(), "a".repeat(40)).unwrap();
        pinned.write(dir.path()).unwrap();
        // Even online mode must reuse the pin without resolving remote main.
        assert_eq!(
            select_reference(&store, Some(dir.path()), None).unwrap(),
            pinned
        );
        let explicit = "b".repeat(40);
        assert_eq!(
            select_reference(&store, Some(dir.path()), Some(&explicit))
                .unwrap()
                .revision,
            explicit
        );
        assert_eq!(ModelRef::read(dir.path()).unwrap(), Some(pinned));
    }

    #[test]
    fn invalid_identifiers_are_rejected() {
        assert!(ModelRef::new("../../escape".to_owned(), "a".repeat(40)).is_err());
        assert!(ModelRef::new(BEKKO.to_owned(), "main".to_owned()).is_err());
        assert!(!safe_relative("../model.onnx"));
    }

    #[test]
    fn integrity_check_rejects_same_size_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, b"good").unwrap();
        let artifact = Artifact {
            filename: "file".to_owned(),
            size: 4,
            sha256: format!("{:x}", Sha256::digest(b"good")),
        };
        verify(&path, &artifact).unwrap();
        fs::write(&path, b"evil").unwrap();
        assert!(verify(&path, &artifact).is_err());
    }

    #[test]
    fn concurrent_downloads_share_one_validated_installation() {
        use std::{
            net::TcpListener,
            sync::{
                atomic::{AtomicUsize, Ordering},
                Arc,
            },
            thread,
            time::{Duration, Instant},
        };
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let revision = "b".repeat(40);
        let model = b"test model artifact";
        let tokenizer = b"test tokenizer artifact";
        let files: Vec<_> = FILES.iter().zip([model.as_slice(), tokenizer.as_slice()]).map(|(name, bytes)| {
            serde_json::json!({"rfilename": name, "size": bytes.len(), "lfs": {"sha256": format!("{:x}", Sha256::digest(bytes)), "size": bytes.len()}})
        }).collect();
        let metadata =
            serde_json::to_vec(&serde_json::json!({"sha": revision, "siblings": files})).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        let server_revision = revision.clone();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while observed.load(Ordering::SeqCst) < 5 && Instant::now() < deadline {
                let (mut socket, _) = match listener.accept() {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                if request.starts_with("GET /api/") {
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", metadata.len()).unwrap();
                    socket.write_all(&metadata).unwrap();
                } else {
                    let content: &[u8] =
                        if request.lines().next().unwrap().contains("onnx/model.onnx") {
                            model
                        } else {
                            tokenizer
                        };
                    let last = if request
                        .to_ascii_lowercase()
                        .contains("range: bytes=0-0\r\n")
                    {
                        0
                    } else {
                        content.len() - 1
                    };
                    write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-{last}/{}\r\nx-repo-commit: {server_revision}\r\netag: \"{:x}\"\r\nConnection: close\r\n\r\n", last+1, content.len(), Sha256::digest(content)).unwrap();
                    socket.write_all(&content[..=last]).unwrap();
                }
                observed.fetch_add(1, Ordering::SeqCst);
            }
        });
        let reference = ModelRef::new(BEKKO.to_owned(), revision).unwrap();
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let root = dir.path().to_path_buf();
                let endpoint = endpoint.clone();
                let reference = reference.clone();
                thread::spawn(move || {
                    let mut store = ModelStore::new(Some(&root)).unwrap();
                    store.endpoint = endpoint;
                    store.ensure(&reference).unwrap()
                })
            })
            .collect();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        server.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 5);
        assert_eq!(results[0].model, results[1].model);
        let store = ModelStore::new(Some(dir.path())).unwrap();
        store.local(&reference).unwrap();
        store.ensure(&reference).unwrap();
        fs::write(&results[0].model, b"corrupt model bytes!").unwrap();
        assert!(store.local(&reference).is_err());
        assert!(store.ensure(&reference).is_err());
    }
}
