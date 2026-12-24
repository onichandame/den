//! Incremental indexing: frozen sources -> chunks -> vectors -> transaction.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::{
    chunking::{route, Chunk, Chunker},
    database,
    models::{select_reference, ModelRef, ModelStore},
    source::{hash, repository, Snapshot},
};

#[derive(Debug)]
pub struct Options {
    pub repo: Option<PathBuf>,
    pub staged: bool,
    pub index_file: Option<PathBuf>,
    pub all: bool,
    pub json: bool,
    pub data_dir: Option<PathBuf>,
    pub runtime: Option<PathBuf>,
    pub threads: usize,
    pub chunk_tokens: usize,
    pub overlap: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pipeline {
    pub model: ModelRef,
    pub dimensions: usize,
    pub chunk_tokens: usize,
    pub overlap: usize,
    pub contract: String,
}

impl Pipeline {
    fn new(model: ModelRef, tokens: usize, overlap: usize) -> Self {
        Self { model, dimensions: 384, chunk_tokens: tokens, overlap,
            contract: "raw-v1;mean-mask-l2;text-splitter-0.33.0;tokenizers-0.23.2;routes-v1-ignore-0.4.33;tree-sitter-0.27.1;grammars-rust-0.24.2-python-0.25.0-js-0.25.0-ts-0.23.2-go-0.25.0-bash-0.25.1".to_owned() }
    }

    fn fingerprint(&self) -> Result<String> {
        Ok(hash(&serde_json::to_vec(self)?))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Summary {
    pub files: usize,
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub chunks: usize,
    pub embedded: usize,
    pub reused: usize,
    pub text_files: usize,
    pub source: String,
    pub elapsed_ms: u128,
}

struct Progress(ProgressBar);
impl Progress {
    fn new(quiet: bool) -> Self {
        let bar = if quiet {
            ProgressBar::hidden()
        } else {
            ProgressBar::new_spinner()
        };
        bar.set_style(
            ProgressStyle::with_template("{spinner:.cyan} {elapsed_precise} {msg}").unwrap(),
        );
        bar.enable_steady_tick(Duration::from_millis(90));
        Self(bar)
    }
    fn stage(&self, message: impl Into<String>) {
        self.0.set_message(message.into());
        self.0.tick();
    }
    fn count(&self, prefix: &str, length: usize) {
        self.0.set_style(
            ProgressStyle::with_template(
                "{spinner:.cyan} {prefix:>8} [{bar:28.cyan/blue}] {pos}/{len} {msg}",
            )
            .unwrap()
            .progress_chars("=>-"),
        );
        self.0.set_prefix(prefix.to_owned());
        self.0.set_length(length as u64);
        self.0.set_position(0);
    }
}
impl Drop for Progress {
    fn drop(&mut self) {
        self.0.finish_and_clear();
    }
}

/// Tests supply a deterministic backend; production constructs ONNX lazily.
pub trait Encoder {
    fn encode(&mut self, text: &str) -> Result<Vec<f32>>;
}

#[cfg(feature = "bekko")]
impl Encoder for crate::embedding::Bekko {
    fn encode(&mut self, text: &str) -> Result<Vec<f32>> {
        let result = self.embed(text)?;
        ensure!(
            !result.truncated,
            "embedding input was truncated; index not published"
        );
        Ok(result.vector)
    }
}

pub async fn run(options: Options) -> Result<Summary> {
    let started = Instant::now();
    ensure!(
        (8..=510).contains(&options.chunk_tokens),
        "chunk-tokens must be between 8 and 510"
    );
    ensure!(
        options.overlap < options.chunk_tokens.min(256),
        "overlap must be smaller than min(256, chunk-tokens)"
    );
    let root = repository(options.repo.as_deref())?;
    let state = root.join(".den");
    fs::create_dir_all(&state)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(state.join("index.lock"))?;
    lock.try_lock()
        .context("another den index process is running")?;
    let progress = Progress::new(options.json);
    progress.stage("Preparing SQLite and applying migrations");
    let pool = database::open(&state.join("index.sqlite")).await?;
    let result = async {
        progress.stage("Freezing selected Git sources");
        let snapshot = Snapshot::capture_with_index(&root, options.staged, options.index_file)?;
        let store = ModelStore::new(options.data_dir.as_deref())?;
        let reference = select_reference(&store, Some(&root), None)?;
        let pipeline = Pipeline::new(reference.clone(), options.chunk_tokens, options.overlap);
        // Reuse unchanged files without downloading, loading or tokenizing a model.
        let needs_chunking = needs_chunker(&pool, &snapshot, &pipeline, options.all).await?;
        let chunker = if needs_chunking {
            progress.stage("Verifying model and tokenizer artifacts");
            let files = store.ensure(&reference)?;
            Some(Chunker::from_file(
                &files.tokenizer,
                options.chunk_tokens,
                options.overlap,
            )?)
        } else {
            None
        };
        let mut factory = || -> Result<Box<dyn Encoder>> {
            #[cfg(feature = "bekko")]
            {
                let runtime = options
                    .runtime
                    .clone()
                    .map(Ok)
                    .unwrap_or_else(|| store.ensure_runtime())?;
                let runtime = runtime.canonicalize().context("locate ONNX Runtime")?;
                ort::init_from(runtime.to_str().context("runtime path must be UTF-8")?)
                    .with_name("den-index")
                    .commit()?;
                let files = store.ensure(&reference)?;
                Ok(Box::new(crate::embedding::Bekko::load(
                    &files.model,
                    &files.tokenizer,
                    options.threads,
                    512,
                    384,
                )?))
            }
            #[cfg(not(feature = "bekko"))]
            {
                anyhow::bail!("index encoding requires building den with the bekko feature");
            }
        };
        let mut summary = build(
            &pool,
            &root,
            &snapshot,
            BuildConfig {
                pipeline: &pipeline,
                chunker: chunker.as_ref(),
                force: options.all,
            },
            &progress,
            &mut factory,
        )
        .await?;
        // The pipeline identity is also in SQLite, so a failed JSON write cannot
        // silently mix vector spaces on the next run.
        reference.write(&root)?;
        summary.elapsed_ms = started.elapsed().as_millis();
        Ok(summary)
    }
    .await;
    pool.close().await;
    result
}

/// Run indexing with an already loaded encoder and database. Used by the
/// search daemon so repeated index commands do not reload ONNX Runtime.
pub async fn run_with_encoder(
    options: Options,
    root: PathBuf,
    pool: SqlitePool,
    reference: ModelRef,
    tokenizer: PathBuf,
    encoder: Box<dyn Encoder>,
) -> Result<Summary> {
    let started = Instant::now();
    ensure!(
        (8..=510).contains(&options.chunk_tokens),
        "chunk-tokens must be between 8 and 510"
    );
    ensure!(
        options.overlap < options.chunk_tokens.min(256),
        "overlap must be smaller than min(256, chunk-tokens)"
    );
    let state = root.join(".den");
    fs::create_dir_all(&state)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(state.join("index.lock"))?;
    lock.try_lock()
        .context("another den index process is running")?;
    let progress = Progress::new(options.json);
    progress.stage("Freezing selected Git sources");
    let snapshot = Snapshot::capture_with_index(&root, options.staged, options.index_file)?;
    let pipeline = Pipeline::new(reference.clone(), options.chunk_tokens, options.overlap);
    let needs_chunking = needs_chunker(&pool, &snapshot, &pipeline, options.all).await?;
    let chunker = if needs_chunking {
        Some(Chunker::from_file(
            &tokenizer,
            options.chunk_tokens,
            options.overlap,
        )?)
    } else {
        None
    };
    let mut encoder = Some(encoder);
    let mut factory = || encoder.take().context("index encoder already consumed");
    let mut summary = build(
        &pool,
        &root,
        &snapshot,
        BuildConfig {
            pipeline: &pipeline,
            chunker: chunker.as_ref(),
            force: options.all,
        },
        &progress,
        &mut factory,
    )
    .await?;
    reference.write(&root)?;
    summary.elapsed_ms = started.elapsed().as_millis();
    Ok(summary)
}

async fn needs_chunker(
    pool: &SqlitePool,
    snapshot: &Snapshot,
    pipeline: &Pipeline,
    force: bool,
) -> Result<bool> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT fingerprint FROM index_config WHERE id=1")
            .fetch_optional(pool)
            .await?;
    if let Some(stored) = stored {
        ensure!(
            stored == pipeline.fingerprint()? || force,
            "model or chunking configuration changed; run den index --all to rebuild"
        );
    }
    if force {
        return Ok(!snapshot.files.is_empty());
    }
    let rows = sqlx::query("SELECT path, source_hash FROM files")
        .fetch_all(pool)
        .await?;
    let old: HashMap<String, String> = rows
        .into_iter()
        .map(|r| (r.get("path"), r.get("source_hash")))
        .collect();
    Ok(snapshot
        .files
        .iter()
        .any(|f| old.get(&f.path) != Some(&f.hash)))
}

struct Prepared {
    path: String,
    hash: String,
    allow_crlf: bool,
    kind: &'static str,
    chunks: Vec<Chunk>,
}

#[derive(Clone, Copy)]
struct BuildConfig<'a> {
    pipeline: &'a Pipeline,
    chunker: Option<&'a Chunker>,
    force: bool,
}

async fn build(
    pool: &SqlitePool,
    root: &Path,
    snapshot: &Snapshot,
    settings: BuildConfig<'_>,
    progress: &Progress,
    factory: &mut dyn FnMut() -> Result<Box<dyn Encoder>>,
) -> Result<Summary> {
    let BuildConfig {
        pipeline,
        chunker,
        force,
    } = settings;
    let mut summary = Summary {
        files: snapshot.files.len(),
        source: if snapshot.tree.is_some() {
            "staged"
        } else {
            "worktree"
        }
        .to_owned(),
        ..Summary::default()
    };
    let rows = sqlx::query("SELECT path, source_hash, allow_crlf FROM files")
        .fetch_all(pool)
        .await?;
    let old: HashMap<String, (String, bool)> = rows
        .into_iter()
        .map(|r| (r.get("path"), (r.get("source_hash"), r.get("allow_crlf"))))
        .collect();
    let paths: HashSet<_> = snapshot.files.iter().map(|f| f.path.as_str()).collect();
    let deleted: Vec<_> = old
        .keys()
        .filter(|path| !paths.contains(path.as_str()))
        .cloned()
        .collect();
    summary.deleted = deleted.len();
    let mut prepared = Vec::new();
    let mut policy_updates = Vec::new();
    let mut pending = BTreeMap::new();
    let mut vectors: HashMap<String, Vec<u8>> = HashMap::new();
    progress.count("Split", snapshot.files.len());
    for file in &snapshot.files {
        progress.stage(file.path.clone());
        let kind = route(&file.path);
        summary.text_files += usize::from(kind == "text");
        if let Some((_, previous)) = old
            .get(&file.path)
            .filter(|(hash, _)| !force && hash == &file.hash)
        {
            if *previous != file.allow_crlf {
                policy_updates.push(file);
            }
            summary.unchanged += 1;
            progress.0.inc(1);
            continue;
        }
        if old.contains_key(&file.path) {
            summary.updated += 1;
        } else {
            summary.added += 1;
        }
        let chunks = chunker
            .context("chunker required for changed files")?
            .split(&file.path, &file.text)?;
        for chunk in &chunks {
            if vectors.contains_key(&chunk.hash) || pending.contains_key(&chunk.hash) {
                summary.reused += 1;
                continue;
            }
            let exists = if force {
                None
            } else {
                sqlx::query_scalar::<_, Vec<u8>>("SELECT v.embedding FROM chunks c JOIN chunk_vectors v ON v.chunk_id=c.id WHERE c.source_hash=? LIMIT 1")
                    .bind(&chunk.hash).fetch_optional(pool).await?
            };
            if let Some(vector) = exists {
                vectors.insert(chunk.hash.clone(), vector);
                summary.reused += 1;
            } else {
                pending
                    .entry(chunk.hash.clone())
                    .or_insert_with(|| file.text[chunk.start_byte..chunk.end_byte].to_owned());
            }
        }
        prepared.push(Prepared {
            path: file.path.clone(),
            hash: file.hash.clone(),
            allow_crlf: file.allow_crlf,
            kind,
            chunks,
        });
        progress.0.inc(1);
    }
    if !pending.is_empty() {
        progress.count("Encode", pending.len());
        progress.stage("Loading ONNX Runtime and fixed model");
        let mut encoder = factory()?;
        for (digest, text) in pending {
            progress.stage(format!("{} tokens max", pipeline.chunk_tokens));
            let vector = encoder
                .encode(&text)
                .context("encode chunk; previous index retained")?;
            vectors.insert(digest, database::vector_blob(&vector)?);
            summary.embedded += 1;
            progress.0.inc(1);
        }
    }
    progress.stage("Checking source snapshot and publishing transaction");
    snapshot.validate(root, snapshot.tree.is_some())?;
    let mut tx = pool.begin().await?;
    for path in deleted.iter().chain(prepared.iter().map(|file| &file.path)) {
        sqlx::query("DELETE FROM chunk_vectors WHERE chunk_id IN (SELECT c.id FROM chunks c JOIN files f ON f.id=c.file_id WHERE f.path=?)")
            .bind(path).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM files WHERE path=?")
            .bind(path)
            .execute(&mut *tx)
            .await?;
    }
    for file in policy_updates {
        sqlx::query("UPDATE files SET allow_crlf=? WHERE path=?")
            .bind(file.allow_crlf)
            .bind(&file.path)
            .execute(&mut *tx)
            .await?;
    }
    for file in prepared {
        let id =
            sqlx::query("INSERT INTO files(path,source_hash,splitter,allow_crlf) VALUES (?,?,?,?)")
                .bind(file.path)
                .bind(file.hash)
                .bind(file.kind)
                .bind(file.allow_crlf)
                .execute(&mut *tx)
                .await?
                .last_insert_rowid();
        for chunk in file.chunks {
            let chunk_id = sqlx::query("INSERT INTO chunks(file_id,start_byte,end_byte,start_line,start_column,end_line,end_column,source_hash) VALUES (?,?,?,?,?,?,?,?)")
                .bind(id).bind(chunk.start_byte as i64).bind(chunk.end_byte as i64)
                .bind(chunk.start_line as i64).bind(chunk.start_column as i64).bind(chunk.end_line as i64).bind(chunk.end_column as i64)
                .bind(&chunk.hash).execute(&mut *tx).await?.last_insert_rowid();
            sqlx::query("INSERT INTO chunk_vectors(chunk_id,embedding) VALUES (?,?)")
                .bind(chunk_id)
                .bind(
                    vectors
                        .get(&chunk.hash)
                        .context("prepared vector missing")?,
                )
                .execute(&mut *tx)
                .await?;
        }
    }
    sqlx::query("INSERT INTO index_config(id,fingerprint,config_json,source_kind,source_revision,generation) VALUES (1,?,?,?,?,1)
        ON CONFLICT(id) DO UPDATE SET fingerprint=excluded.fingerprint,config_json=excluded.config_json,source_kind=excluded.source_kind,source_revision=excluded.source_revision,generation=index_config.generation+1")
        .bind(pipeline.fingerprint()?).bind(serde_json::to_string(pipeline)?).bind(&summary.source).bind(&snapshot.tree).execute(&mut *tx).await?;
    summary.chunks = usize::try_from(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chunks")
            .fetch_one(&mut *tx)
            .await?,
    )?;
    tx.commit().await?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, process::Command, rc::Rc};
    use tokenizers::{
        models::wordlevel::WordLevel, pre_tokenizers::whitespace::Whitespace, Tokenizer,
    };

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    struct Fake(Rc<Cell<usize>>);
    impl Encoder for Fake {
        fn encode(&mut self, _: &str) -> Result<Vec<f32>> {
            self.0.set(self.0.get() + 1);
            let mut vector = vec![0.0; 384];
            vector[0] = 1.0;
            Ok(vector)
        }
    }

    fn chunker() -> Chunker {
        let model = WordLevel::builder()
            .vocab([("[UNK]".to_owned(), 0)].into_iter().collect())
            .unk_token("[UNK]".to_owned())
            .build()
            .unwrap();
        let mut tokenizer = Tokenizer::new(model);
        tokenizer.with_pre_tokenizer(Some(Whitespace));
        Chunker::new(tokenizer, 480, 32).unwrap()
    }

    #[tokio::test]
    async fn unchanged_blob_tracks_staged_eol_rules_without_reencoding() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "core.autocrlf", "false"]);
        git(&root, &["config", "core.safecrlf", "false"]);
        let path = root.join("guide.md");
        let lf = "# Guide\n\n中文 text.\n";
        let crlf = lf.replace('\n', "\r\n");
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let config = Pipeline::new(
            ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap(),
            480,
            32,
        );
        let chunker = chunker();
        let progress = Progress::new(true);
        let calls = Rc::new(Cell::new(0));
        let mut factory = || Ok(Box::new(Fake(calls.clone())) as Box<dyn Encoder>);
        let mut query = vec![0.0; 384];
        query[0] = 1.0;
        for (staged, rule, auto, matches) in [
            (false, "text eol=crlf", false, false),
            (true, "text eol=crlf", false, true),
            (true, "-text", true, false),
            (true, "", true, true),
            (true, "", false, false),
            (true, "text=auto", false, true),
            (false, "text=auto", false, false),
        ] {
            git(
                &root,
                &[
                    "config",
                    "core.autocrlf",
                    if auto { "true" } else { "false" },
                ],
            );
            fs::write(
                root.join(".gitattributes"),
                format!("*.md den-knowledge {rule}\n"),
            )
            .unwrap();
            fs::write(&path, lf).unwrap();
            git(&root, &["add", ".gitattributes", "guide.md"]);
            let snapshot = Snapshot::capture(&root, staged).unwrap();
            let settings = BuildConfig {
                pipeline: &config,
                chunker: Some(&chunker),
                force: false,
            };
            build(&pool, &root, &snapshot, settings, &progress, &mut factory)
                .await
                .unwrap();
            assert_eq!(calls.get(), 1);
            let hit = database::nearest(&pool, &query, 1)
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(hit.file_hash, hash(lf.as_bytes()));
            assert!(serde_json::to_value(&hit)
                .unwrap()
                .get("allow_crlf")
                .is_none());
            fs::write(&path, &crlf).unwrap();
            let result = database::read_source(&root, &hit);
            assert_eq!(
                result.is_ok(),
                matches,
                "staged={staged}, {rule}, autocrlf={auto}"
            );
            if matches {
                assert_eq!(result.unwrap(), lf);
            }
            fs::write(&path, format!("{crlf}extra")).unwrap();
            assert!(database::read_source(&root, &hit).is_err());
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn incremental_updates_retrieval_staleness_failure_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
        fs::write(
            root.join("guide.md"),
            "# Guide\n\nGit is the source of truth.\n",
        )
        .unwrap();
        git(&root, &["add", "."]);
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let config = Pipeline::new(
            ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap(),
            480,
            32,
        );
        let chunker = chunker();
        let settings = BuildConfig {
            pipeline: &config,
            chunker: Some(&chunker),
            force: false,
        };
        let progress = Progress::new(true);
        let calls = Rc::new(Cell::new(0));
        let mut factory = || Ok(Box::new(Fake(calls.clone())) as Box<dyn Encoder>);
        let snapshot = Snapshot::capture(&root, false).unwrap();
        let first = build(&pool, &root, &snapshot, settings, &progress, &mut factory)
            .await
            .unwrap();
        assert_eq!(first.added, 1);
        assert_eq!(first.embedded, 1);
        let mut query = vec![0.0; 384];
        query[0] = 1.0;
        let hits = database::nearest(&pool, &query, 5).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(database::read_candidate(&root, &hits[0])
            .unwrap()
            .contains("source of truth"));
        let second = build(&pool, &root, &snapshot, settings, &progress, &mut factory)
            .await
            .unwrap();
        assert_eq!(second.unchanged, 1);
        assert_eq!(calls.get(), 1);

        // Leading blank lines alter positions and file hash, but not chunk text.
        fs::write(
            root.join("guide.md"),
            "\n\n# Guide\n\nGit is the source of truth.\n",
        )
        .unwrap();
        assert!(database::read_candidate(&root, &hits[0]).is_err());
        let snapshot = Snapshot::capture(&root, false).unwrap();
        let moved = build(&pool, &root, &snapshot, settings, &progress, &mut factory)
            .await
            .unwrap();
        assert_eq!(moved.updated, 1);
        assert_eq!(moved.embedded, 0);
        assert_eq!(moved.reused, 1);
        let hits = database::nearest(&pool, &query, 5).await.unwrap();
        assert_eq!(hits[0].start_line, 3);

        let generation: i64 = sqlx::query_scalar("SELECT generation FROM index_config")
            .fetch_one(&pool)
            .await
            .unwrap();
        fs::write(root.join("guide.md"), "new content requiring new vectors\n").unwrap();
        let snapshot = Snapshot::capture(&root, false).unwrap();
        let mut failing =
            || -> Result<Box<dyn Encoder>> { anyhow::bail!("simulated inference failure") };
        assert!(
            build(&pool, &root, &snapshot, settings, &progress, &mut failing)
                .await
                .is_err()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT generation FROM index_config")
                .fetch_one(&pool)
                .await
                .unwrap(),
            generation
        );
        assert_eq!(
            database::nearest(&pool, &query, 5).await.unwrap()[0].chunk_hash,
            hits[0].chunk_hash
        );

        // A source modified after freezing must not publish even if encoding succeeds.
        fs::write(
            root.join("guide.md"),
            "changed during the index operation\n",
        )
        .unwrap();
        assert!(
            build(&pool, &root, &snapshot, settings, &progress, &mut factory)
                .await
                .is_err()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT generation FROM index_config")
                .fetch_one(&pool)
                .await
                .unwrap(),
            generation
        );
        fs::remove_file(root.join("guide.md")).unwrap();
        let snapshot = Snapshot::capture(&root, false).unwrap();
        let removed = build(&pool, &root, &snapshot, settings, &progress, &mut factory)
            .await
            .unwrap();
        assert_eq!(removed.deleted, 1);
        assert_eq!(removed.chunks, 0);
        assert!(database::nearest(&pool, &query, 5)
            .await
            .unwrap()
            .is_empty());
        let different = Pipeline {
            overlap: 0,
            ..config
        };
        assert!(needs_chunker(&pool, &snapshot, &different, false)
            .await
            .is_err());
        assert!(needs_chunker(&pool, &snapshot, &different, true)
            .await
            .is_ok());
        pool.close().await;
    }
}
