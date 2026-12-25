//! Refresh the active worktree index before search.
use crate::{
    chunking::{route, Chunk, Chunker},
    database,
    models::ModelRef,
    source::{hash, unix_ns, Identity, IndexedFiles, Snapshot, SourceFile},
};
use anyhow::{ensure, Context, Result};
use rayon::{prelude::*, ThreadPool};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    path::Path,
};

#[derive(Serialize, Deserialize)]
struct Pipeline {
    model: ModelRef,
    // The HF revision alone cannot distinguish derived and original weights.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_sha256: Option<String>,
    dimensions: usize,
    chunk_tokens: usize,
    overlap: usize,
    contract: String,
}

impl Pipeline {
    fn new(model: ModelRef, model_sha256: Option<&str>, tokens: usize, overlap: usize) -> Self {
        Self {
            model,
            model_sha256: model_sha256.map(str::to_owned),
            dimensions: 384,
            chunk_tokens: tokens,
            overlap,
            contract: concat!(
                "raw-v1;mean-mask-l2;text-splitter-0.33.0;tokenizers-0.23.2;",
                "routes-v1-ignore-0.4.33;tree-sitter-0.27.1;",
                "grammars-rust-0.24.2-python-0.25.0-js-0.25.0-ts-0.23.2-go-0.25.0-bash-0.25.1"
            )
            .to_owned(),
        }
    }

    fn fingerprint(&self) -> Result<String> {
        Ok(hash(&serde_json::to_vec(self)?))
    }
}

/// Limit parallel work per indexing request, including concurrent CPU inference.
pub const MAX_THREADS: usize = 8;

#[derive(Clone, Copy, Default)]
pub struct RefreshOptions<'a> {
    pub model_sha256: Option<&'a str>,
    pub chunk_tokens: Option<u16>,
    pub overlap: Option<u16>,
    pub workers: Option<&'a ThreadPool>,
}

// A concurrent Git child on Unix may briefly inherit the locked file
// description between fork and exec. Explicit unlock releases it immediately
// on every exit path, including failed refreshes.
struct RefreshLock(File);

impl Drop for RefreshLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Retry a failed deferred read with full hash validation on the next search.
pub async fn invalidate_refresh(pool: &SqlitePool) -> Result<()> {
    sqlx::query("UPDATE index_config SET refresh_started_ns=NULL WHERE id=1")
        .execute(pool)
        .await?;
    Ok(())
}

/// Only new content needs chunking. Record the start, so edits during
/// encoding are visible to the next worker even after a restart.
pub async fn refresh(
    pool: &SqlitePool,
    root: &Path,
    reference: &ModelRef,
    options: RefreshOptions<'_>,
    make_chunker: impl FnOnce(usize, usize) -> Result<Chunker>,
    encode: impl Fn(&str) -> Result<Vec<f32>> + Sync,
) -> Result<Snapshot> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".den/index.lock"))?;
    lock.try_lock()
        .context("another index refresh is running")?;
    let _guard = RefreshLock(lock);
    let started = unix_ns(std::time::SystemTime::now()).context("invalid system clock")?;

    let check_pin = || -> Result<bool> {
        let pin = ModelRef::read(root)?;
        ensure!(
            pin.as_ref().is_none_or(|pin| pin == reference),
            "model reference changed; run `den daemon stop` and search again"
        );
        Ok(pin.is_some())
    };
    let pinned = check_pin()?;
    let pin_if_missing = || -> Result<()> {
        if !pinned && !check_pin()? {
            reference.write(root)?;
        }
        Ok(())
    };
    let previous: Option<(String, String, String, Option<i64>)> =
        sqlx::query_as("SELECT fingerprint,config_json,source_kind,refresh_started_ns FROM index_config WHERE id=1")
            .fetch_optional(pool)
            .await?;
    let prior = previous
        .as_ref()
        .map(|(_, json, _, _)| serde_json::from_str::<Pipeline>(json))
        .transpose()?;
    let tokens = options
        .chunk_tokens
        .map(usize::from)
        .unwrap_or_else(|| prior.as_ref().map_or(240, |p| p.chunk_tokens));
    let overlap = options
        .overlap
        .map(usize::from)
        .unwrap_or_else(|| prior.as_ref().map_or(32, |p| p.overlap));
    ensure!(
        (8..=510).contains(&tokens),
        "chunk-tokens must be between 8 and 510"
    );
    ensure!(
        overlap < tokens.min(256),
        "overlap must be smaller than min(256, chunk-tokens)"
    );

    let pipeline = Pipeline::new(reference.clone(), options.model_sha256, tokens, overlap);
    let fingerprint = pipeline.fingerprint()?;
    let force = previous
        .as_ref()
        .is_none_or(|(stored, _, kind, _)| stored != &fingerprint || kind != "worktree");
    let cutoff = previous
        .and_then(|(_, _, _, time)| time)
        .filter(|&time| !force && time <= started);
    let mut old: IndexedFiles = sqlx::query_as::<_, (String, String, Option<Vec<u8>>, bool)>(
        "SELECT path, source_hash, file_identity, is_link FROM files",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|(path, hash, id, is_link)| (path, (hash, Identity { id, is_link })))
    .collect();
    let snapshot = Snapshot::scan(root, options.workers, cutoff, &old)?;
    let mut changed = Vec::new();
    let mut metadata = Vec::new();
    let mut advance = cutoff.is_none();
    for (path, file) in &snapshot.files {
        let prior = old.remove(path);
        match prior {
            Some((hash, identity)) if !force && hash == file.hash => {
                if identity != file.identity {
                    metadata.push((path.as_str(), &file.identity));
                }
                // A touch or a timestamp near the last scan may require
                // one extra check. Advance only when this makes it reusable.
                advance |= file.text().is_some()
                    && !file.identity.is_link
                    && file.safe_after_ns.is_some_and(|after| after < started);
            }
            _ => changed.push((path.as_str(), file)),
        }
    }
    // Paths left in the previous index are deletions (including newly ignored drafts).
    let content_changed = force || !changed.is_empty() || !old.is_empty();
    if !content_changed && metadata.is_empty() && !advance {
        pin_if_missing()?;
        return Ok(snapshot);
    }
    let prepared = if changed.is_empty() {
        Vec::new()
    } else {
        let chunker = make_chunker(tokens, overlap)?;
        split_files(changed, &chunker, options.workers)?
    };
    let vectors = prepare_vectors(pool, &prepared, force, options.workers, encode).await?;
    // A failed first pin must never leave a newly committed index behind.
    pin_if_missing()?;
    publish(
        pool,
        content_changed.then_some(&pipeline),
        &old,
        prepared,
        &vectors,
        metadata,
        started,
    )
    .await?;
    Ok(snapshot)
}

struct Prepared<'a> {
    path: &'a str,
    source: &'a str,
    file: &'a SourceFile,
    chunks: Vec<Chunk>,
}

// Split in parallel, but preserve path order for stable SQLite row IDs and
// tie-breaking, regardless of which worker finishes first.
fn split_files<'a>(
    changed: Vec<(&'a str, &'a SourceFile)>,
    chunker: &Chunker,
    workers: Option<&ThreadPool>,
) -> Result<Vec<Prepared<'a>>> {
    let split = |(path, file): (&'a str, &'a SourceFile)| {
        let source = file.text().context("changed file missing text")?;
        Ok(Prepared {
            path,
            source,
            file,
            chunks: chunker.split(path, source)?,
        })
    };
    match workers {
        Some(pool) if changed.len() > 1 => {
            pool.install(|| changed.into_par_iter().map(split).collect())
        }
        _ => changed.into_iter().map(split).collect(),
    }
}

fn encode_pending(
    pending: BTreeMap<String, &str>,
    workers: Option<&ThreadPool>,
    encode: impl Fn(&str) -> Result<Vec<f32>> + Sync,
) -> Result<HashMap<String, Vec<u8>>> {
    let run = |(digest, text): (String, &str)| {
        let vector = encode(text)
            .and_then(|vector| database::vector_blob(&vector))
            .context("encode chunk; previous index retained")?;
        Ok((digest, vector))
    };
    match workers {
        Some(pool) if pending.len() > 1 => {
            pool.install(|| pending.into_par_iter().map(run).collect())
        }
        _ => pending.into_iter().map(run).collect(),
    }
}

async fn prepare_vectors(
    pool: &SqlitePool,
    prepared: &[Prepared<'_>],
    force: bool,
    workers: Option<&ThreadPool>,
    encode: impl Fn(&str) -> Result<Vec<f32>> + Sync,
) -> Result<HashMap<String, Vec<u8>>> {
    let mut pending = BTreeMap::new();
    let mut vectors: HashMap<String, Vec<u8>> = HashMap::new();
    for file in prepared {
        let source = file.source;
        for chunk in &file.chunks {
            if vectors.contains_key(&chunk.hash) || pending.contains_key(&chunk.hash) {
                continue;
            }
            let existing = if force {
                None
            } else {
                sqlx::query_scalar::<_, Vec<u8>>("SELECT v.embedding FROM chunks c JOIN chunk_vectors v ON v.chunk_id=c.id WHERE c.source_hash=? LIMIT 1")
                        .bind(&chunk.hash).fetch_optional(pool).await?
            };
            if let Some(vector) = existing {
                vectors.insert(chunk.hash.clone(), vector);
            } else {
                pending.insert(
                    chunk.hash.clone(),
                    &source[chunk.start_byte..chunk.end_byte],
                );
            }
        }
    }
    vectors.extend(encode_pending(pending, workers, encode)?);
    Ok(vectors)
}

// Keep all Git and CPU work outside the single SQLite write transaction.
async fn publish(
    pool: &SqlitePool,
    pipeline: Option<&Pipeline>,
    old: &IndexedFiles,
    prepared: Vec<Prepared<'_>>,
    vectors: &HashMap<String, Vec<u8>>,
    metadata: Vec<(&str, &Identity)>,
    started: i64,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    for (path, identity) in metadata {
        sqlx::query("UPDATE files SET file_identity=?, is_link=? WHERE path=?")
            .bind(&identity.id)
            .bind(identity.is_link)
            .bind(path)
            .execute(&mut *tx)
            .await?;
    }
    for path in old
        .keys()
        .map(String::as_str)
        .chain(prepared.iter().map(|f| f.path))
    {
        sqlx::query("DELETE FROM chunk_vectors WHERE chunk_id IN (SELECT c.id FROM chunks c JOIN files f ON f.id=c.file_id WHERE f.path=?)")
            .bind(path).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM files WHERE path=?")
            .bind(path)
            .execute(&mut *tx)
            .await?;
    }
    for entry in prepared {
        let id = sqlx::query(
            "INSERT INTO files(path,source_hash,splitter,file_identity,is_link) VALUES (?,?,?,?,?)",
        )
        .bind(entry.path)
        .bind(&entry.file.hash)
        .bind(route(entry.path))
        .bind(&entry.file.identity.id)
        .bind(entry.file.identity.is_link)
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        for chunk in entry.chunks {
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
    if let Some(pipeline) = pipeline {
        sqlx::query(
            "INSERT INTO index_config(id,fingerprint,config_json,source_kind,source_revision,generation,refresh_started_ns)
             VALUES (1,?,?,'worktree',NULL,1,?)
             ON CONFLICT(id) DO UPDATE SET fingerprint=excluded.fingerprint,
             config_json=excluded.config_json,source_kind='worktree',source_revision=NULL,
             generation=index_config.generation+1,refresh_started_ns=excluded.refresh_started_ns",
        )
        .bind(pipeline.fingerprint()?)
        .bind(serde_json::to_string(pipeline)?)
        .bind(started)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query("UPDATE index_config SET refresh_started_ns=? WHERE id=1")
            .bind(started)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        process::Command,
        sync::atomic::{AtomicUsize, Ordering},
    };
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

    fn tokenizer() -> Tokenizer {
        let model = WordLevel::builder()
            .vocab([("[UNK]".to_owned(), 0)].into_iter().collect())
            .unk_token("[UNK]".to_owned())
            .build()
            .unwrap();
        let mut tokenizer = Tokenizer::new(model);
        tokenizer.with_pre_tokenizer(Some(Whitespace));
        tokenizer
    }

    async fn generation(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT generation FROM index_config")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn refresh_unlocks_even_while_a_child_holds_a_duplicate_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.lock");
        let file = File::create(&path).unwrap();
        file.try_lock().unwrap();
        let guard = RefreshLock(file);
        let inherited = guard.0.try_clone().unwrap();
        let next = File::options().write(true).open(path).unwrap();
        assert!(matches!(
            next.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(guard);
        next.try_lock().unwrap();
        drop(inherited);
    }

    #[tokio::test]
    async fn parallel_indexing_deduplicates_orders_and_aborts_before_writing() {
        use std::{
            collections::HashSet,
            sync::{Condvar, Mutex},
            time::Duration,
        };

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let reference = ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap();
        let workers = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let options = RefreshOptions {
            workers: Some(&workers),
            ..Default::default()
        };
        let make_chunker = |tokens, overlap| Chunker::new(tokenizer(), tokens, overlap);
        let vector = |i: usize| {
            let mut v = vec![0.0; 384];
            v[i] = 1.0;
            v
        };
        for i in 0..8 {
            fs::write(root.join(format!("{i:02}.txt")), (i % 4).to_string()).unwrap();
        }

        let calls = AtomicUsize::new(0);
        let started = Mutex::new(HashSet::new());
        let ready = Condvar::new();
        refresh(&pool, &root, &reference, options, make_chunker, |text| {
            calls.fetch_add(1, Ordering::Relaxed);
            // Require real overlap without a timing comparison or a barrier
            // that could hang forever if the implementation becomes serial.
            let mut seen = started.lock().unwrap();
            if seen.insert(std::thread::current().id()) {
                ready.notify_all();
                let (seen, _) = ready
                    .wait_timeout_while(seen, Duration::from_secs(5), |s| s.len() < 2)
                    .unwrap();
                ensure!(seen.len() == 2, "expected two concurrent encoders");
            }
            Ok(vector(text.parse()?))
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        let rows = sqlx::query_as::<_, (String, Vec<u8>)>(
            "SELECT f.path, v.embedding FROM files f JOIN chunks c ON f.id = c.file_id
             JOIN chunk_vectors v ON v.chunk_id = c.id ORDER BY f.id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 8);
        for (i, (path, blob)) in rows.into_iter().enumerate() {
            assert_eq!(path, format!("{i:02}.txt"));
            assert_eq!(blob, database::vector_blob(&vector(i % 4)).unwrap());
        }

        // Changing the thread limit must preserve the exact same index.
        refresh(
            &pool,
            &root,
            &reference,
            RefreshOptions::default(),
            |_, _| panic!("unexpected split"),
            |_| panic!("unexpected embedding"),
        )
        .await
        .unwrap();
        assert_eq!(generation(&pool).await, 1);

        for i in 0..4 {
            fs::write(root.join(format!("{i:02}.txt")), format!("changed {i}")).unwrap();
        }
        let result = refresh(&pool, &root, &reference, options, make_chunker, |text| {
            ensure!(text != "changed 1", "inference failed");
            Ok(vector(0))
        })
        .await;
        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("inference failed"), "{err}");
        assert_eq!(generation(&pool).await, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn edits_during_encoding_are_reconciled_on_the_next_search() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
        fs::write(root.join("a.txt"), "original").unwrap();
        fs::write(root.join("b.txt"), "shared").unwrap();
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let reference = ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap();
        let make_chunker = |tokens, overlap| Chunker::new(tokenizer(), tokens, overlap);
        let workers = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let options = RefreshOptions {
            workers: Some(&workers),
            ..Default::default()
        };

        let calls = AtomicUsize::new(0);
        let snapshot = refresh(&pool, &root, &reference, options, make_chunker, |text| {
            calls.fetch_add(1, Ordering::Relaxed);
            let mut vector = vec![0.0; 384];
            match text {
                "original" => {
                    fs::write(root.join("a.txt"), "final")?;
                    fs::rename(root.join("b.txt"), root.join("renamed.txt"))?;
                    fs::write(root.join("copy.txt"), "shared")?;
                    vector[0] = 1.0;
                }
                "shared" => vector[1] = 1.0,
                _ => panic!("unexpected chunk {text}"),
            }
            Ok(vector)
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(generation(&pool).await, 1);
        assert_eq!(snapshot.files["a.txt"].text().unwrap(), "original");
        assert_eq!(snapshot.files["b.txt"].text().unwrap(), "shared");
        let snapshot = refresh(&pool, &root, &reference, options, make_chunker, |text| {
            assert_eq!(text, "final");
            let mut vector = vec![0.0; 384];
            vector[2] = 1.0;
            Ok(vector)
        })
        .await
        .unwrap();
        assert_eq!(generation(&pool).await, 2);
        assert_eq!(snapshot.files["a.txt"].text().unwrap(), "final");
        assert!(!snapshot.files.contains_key("b.txt"));
        let mut query = vec![0.0; 384];
        query[2] = 1.0;
        let hits = database::nearest(&pool, &query, 10).await.unwrap();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].path, "a.txt");
        assert_eq!(hits[0].distance, 0.0);
        for hit in hits {
            assert_eq!(hit.file_hash, snapshot.files[&hit.path].hash);
        }

        // A later request can still reuse a renamed chunk from the active index.
        fs::rename(root.join("a.txt"), root.join("new.txt")).unwrap();
        let snapshot = refresh(&pool, &root, &reference, options, make_chunker, |_| {
            panic!("renamed file unexpectedly re-encoded")
        })
        .await
        .unwrap();
        assert_eq!(snapshot.files["new.txt"].text().unwrap(), "final");
        assert_eq!(generation(&pool).await, 3);
        assert_eq!(
            database::nearest(&pool, &query, 1).await.unwrap()[0].path,
            "new.txt"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn persisted_identity_skips_clean_files_and_updates_atomically_without_reindexing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
        let path = root.join("a.txt");
        fs::write(&path, "same").unwrap();
        let db = root.join(".den/index.sqlite");
        let pool = database::open(&db).await.unwrap();
        let reference = ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap();
        let options = RefreshOptions::default();
        let first = refresh(
            &pool,
            &root,
            &reference,
            options,
            |tokens, overlap| Chunker::new(tokenizer(), tokens, overlap),
            |_| Ok(vec![1.0; 384]),
        )
        .await
        .unwrap();
        let id = first.files["a.txt"].identity.id.clone().unwrap();
        let check = async |pool: &SqlitePool| {
            refresh(
                pool,
                &root,
                &reference,
                options,
                |_, _| panic!("unexpected split"),
                |_| panic!("unexpected embedding"),
            )
            .await
        };
        let stored = async |pool: &SqlitePool| {
            sqlx::query_as::<_, (Vec<u8>, i64)>(
                "SELECT file_identity, refresh_started_ns FROM files CROSS JOIN index_config",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        };

        // A new inode with identical text should change only the identity.
        let replacement = root.join("replacement");
        fs::write(&replacement, "same").unwrap();
        fs::rename(&replacement, &path).unwrap();
        let before = stored(&pool).await;
        sqlx::query(
            "CREATE TRIGGER reject_time BEFORE UPDATE ON index_config
            BEGIN SELECT RAISE(ABORT, 'reject time'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(check(&pool)
            .await
            .unwrap_err()
            .to_string()
            .contains("reject time"));
        assert_eq!(stored(&pool).await, before);
        sqlx::query("DROP TRIGGER reject_time")
            .execute(&pool)
            .await
            .unwrap();
        let updated = check(&pool).await.unwrap();
        let after = stored(&pool).await;
        assert_ne!(id, after.0);
        assert_eq!(updated.files["a.txt"].identity.id.as_ref(), Some(&after.0));
        assert_eq!(generation(&pool).await, 1);

        // Settle the clock-tick guard once, then forbid even a cutoff update.
        let safe_after = updated.files["a.txt"].safe_after_ns.unwrap();
        let now = unix_ns(std::time::SystemTime::now()).unwrap();
        if safe_after >= now {
            tokio::time::sleep(std::time::Duration::from_nanos(
                (safe_after - now) as u64 + 1,
            ))
            .await;
        }
        check(&pool).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER no_write BEFORE UPDATE ON index_config
            BEGIN SELECT RAISE(ABORT, 'unexpected write'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        let pool = database::open(&db).await.unwrap();
        assert!(check(&pool).await.unwrap().files["a.txt"].text().is_none());
        sqlx::query("DROP TRIGGER no_write")
            .execute(&pool)
            .await
            .unwrap();
        invalidate_refresh(&pool).await.unwrap();
        assert_eq!(
            check(&pool).await.unwrap().files["a.txt"].text(),
            Some("same")
        );
        assert_eq!(generation(&pool).await, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn failed_initial_pin_does_not_publish() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
        fs::write(root.join("a.txt"), "content").unwrap();
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let reference = ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap();
        let pin = root.join(".den/model.json");
        let make_chunker = |tokens, overlap| Chunker::new(tokenizer(), tokens, overlap);
        let result = refresh(
            &pool,
            &root,
            &reference,
            RefreshOptions::default(),
            make_chunker,
            |_| {
                fs::create_dir(&pin)?;
                Ok(vec![1.0; 384])
            },
        )
        .await;
        assert!(result.unwrap_err().to_string().contains("model.json"));
        for table in ["index_config", "files", "chunks", "chunk_vectors"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 0, "{table}");
        }
        fs::remove_dir(&pin).unwrap();
        refresh(
            &pool,
            &root,
            &reference,
            RefreshOptions::default(),
            make_chunker,
            |_| Ok(vec![1.0; 384]),
        )
        .await
        .unwrap();
        assert_eq!(generation(&pool).await, 1);
        assert_eq!(ModelRef::read(&root).unwrap().as_ref(), Some(&reference));
        pool.close().await;
    }

    #[tokio::test]
    async fn changing_weights_at_the_same_revision_rebuilds_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.txt den-knowledge\n").unwrap();
        fs::write(root.join("a.txt"), "unchanged").unwrap();
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let reference = ModelRef::new(
            crate::models::BEKKO.into(),
            crate::models::DEFAULT_REVISION.into(),
        )
        .unwrap();
        let calls = AtomicUsize::new(0);
        // A v0.3.2 pipeline has no artifact digest. Later runs can switch between
        // bundled INT4 and upstream weights without changing the project pin.
        for (digest, expected) in [
            (None, 1),
            (Some("int4"), 2),
            (Some("int4"), 2),
            (Some("upstream"), 3),
            (Some("int4"), 4),
        ] {
            refresh(
                &pool,
                &root,
                &reference,
                RefreshOptions {
                    model_sha256: digest,
                    chunk_tokens: digest.is_none().then_some(180),
                    ..Default::default()
                },
                |tokens, overlap| {
                    assert_eq!(tokens, 180);
                    Chunker::new(tokenizer(), tokens, overlap)
                },
                |_| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok(vec![1.0; 384])
                },
            )
            .await
            .unwrap();
            assert_eq!(generation(&pool).await, expected);
            assert_eq!(calls.load(Ordering::Relaxed), expected as usize);
            assert_eq!(ModelRef::read(&root).unwrap().as_ref(), Some(&reference));
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn incremental_updates_retrieval_staleness_failure_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
        let path = root.join("guide.md");
        let content = "# Guide\n\nGit is the source of truth.\n";
        fs::write(&path, content).unwrap();
        let pool = database::open(&root.join(".den/index.sqlite"))
            .await
            .unwrap();
        let reference = ModelRef::new(crate::models::BEKKO.to_owned(), "a".repeat(40)).unwrap();
        let model = root.join("tokenizer.json");
        tokenizer().save(&model, false).unwrap();
        let calls = AtomicUsize::new(0);
        let mut query = vec![0.0; 384];
        query[0] = 1.0;
        let fake = |_: &str| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(query.clone())
        };
        let make_chunker = |tokens, overlap| Chunker::from_file(&model, tokens, overlap);
        let run = |chunk_tokens| {
            refresh(
                &pool,
                &root,
                &reference,
                RefreshOptions {
                    chunk_tokens,
                    ..Default::default()
                },
                make_chunker,
                fake,
            )
        };
        run(None).await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let hits = database::nearest(&pool, &query, 5).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(database::read_candidate(&root, &hits[0])
            .unwrap()
            .contains("source of truth"));

        run(None).await.unwrap();
        assert_eq!(generation(&pool).await, 1);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // Forced rebuild on pipeline change, then preserve explicit settings.
        run(Some(480)).await.unwrap();
        run(None).await.unwrap();
        assert_eq!(generation(&pool).await, 2);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        sqlx::query("UPDATE index_config SET source_kind='staged',source_revision='old'")
            .execute(&pool)
            .await
            .unwrap();
        run(None).await.unwrap();
        let kind: (String, Option<String>) =
            sqlx::query_as("SELECT source_kind,source_revision FROM index_config")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kind, ("worktree".into(), None));
        assert_eq!(generation(&pool).await, 3);

        // Leading blank lines alter positions and file hash, but not chunk text.
        fs::write(&path, format!("\n\n{content}")).unwrap();
        assert!(database::read_candidate(&root, &hits[0]).is_err());
        run(None).await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        let hits = database::nearest(&pool, &query, 5).await.unwrap();
        assert_eq!(hits[0].start_line, 3);

        fs::write(&path, "new content requiring new vectors\n").unwrap();
        let failures = AtomicUsize::new(0);
        let failure = refresh(
            &pool,
            &root,
            &reference,
            RefreshOptions::default(),
            make_chunker,
            |_| {
                failures.fetch_add(1, Ordering::Relaxed);
                anyhow::bail!("simulated inference failure")
            },
        )
        .await;
        assert!(failure.is_err());
        assert_eq!(failures.load(Ordering::Relaxed), 1);
        assert_eq!(generation(&pool).await, 4);
        assert_eq!(
            database::nearest(&pool, &query, 5).await.unwrap()[0].chunk_hash,
            hits[0].chunk_hash
        );

        // Fail after replacing files and vec0 rows, before the generation advances.
        sqlx::query(
            "CREATE TRIGGER reject_publish BEFORE UPDATE ON index_config
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let before = calls.load(Ordering::Relaxed);
        let error = run(None).await.unwrap_err().to_string();
        assert!(error.contains("simulated write failure"), "{error}");
        assert_eq!(calls.load(Ordering::Relaxed), before + 1);
        assert_eq!(generation(&pool).await, 4);
        assert_eq!(
            database::nearest(&pool, &query, 5).await.unwrap()[0].chunk_hash,
            hits[0].chunk_hash
        );
        sqlx::query("DROP TRIGGER reject_publish")
            .execute(&pool)
            .await
            .unwrap();

        let snapshot = run(None).await.unwrap();
        assert_eq!(
            snapshot.files["guide.md"].text().unwrap(),
            "new content requiring new vectors\n"
        );
        assert_eq!(generation(&pool).await, 5);
        let hits = database::nearest(&pool, &query, 5).await.unwrap();
        assert_eq!(
            database::read_candidate(&root, &hits[0]).unwrap(),
            "new content requiring new vectors"
        );
        fs::remove_file(&path).unwrap();
        run(None).await.unwrap();
        assert!(database::nearest(&pool, &query, 5)
            .await
            .unwrap()
            .is_empty());
        pool.close().await;
    }
}
