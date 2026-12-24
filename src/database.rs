//! SQLx owns schema migrations, connections and all index transactions.

use std::{fs, path::Path, sync::OnceLock, time::Duration};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    Row, SqlitePool,
};

static REGISTERED: OnceLock<i32> = OnceLock::new();

pub async fn open(path: &Path) -> Result<SqlitePool> {
    let result = REGISTERED.get_or_init(|| {
        // sqlite-vec publishes the C entry point without its arguments. The
        // SQLite auto-extension API supplies the standard extension ABI.
        type Init = unsafe extern "C" fn(
            *mut libsqlite3_sys::sqlite3,
            *mut *mut std::ffi::c_char,
            *const libsqlite3_sys::sqlite3_api_routines,
        ) -> std::ffi::c_int;
        unsafe {
            let init: Init = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
            libsqlite3_sys::sqlite3_auto_extension(Some(init))
        }
    });
    ensure!(
        *result == libsqlite3_sys::SQLITE_OK,
        "register sqlite-vec: SQLite error {result}"
    );
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .after_connect(|connection, _| {
            Box::pin(async move {
                let _: String = sqlx::query_scalar("SELECT vec_version()")
                    .fetch_one(connection)
                    .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .context("open index database")?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .context("migrate index database")?;
    Ok(pool)
}

pub fn vector_blob(vector: &[f32]) -> Result<Vec<u8>> {
    ensure!(
        vector.len() == 384 && vector.iter().all(|v| v.is_finite()),
        "expected 384 finite embedding values"
    );
    ensure!(
        vector.iter().any(|v| *v != 0.0),
        "zero embedding is invalid"
    );
    Ok(vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub path: String,
    pub file_hash: String,
    #[serde(skip)]
    pub allow_crlf: bool,
    pub chunk_hash: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub distance: f64,
}

/// Internal retrieval primitive; the public search ranking is a separate command.
pub async fn nearest(pool: &SqlitePool, vector: &[f32], limit: usize) -> Result<Vec<Candidate>> {
    ensure!(
        (1..=4096).contains(&limit),
        "candidate limit must be 1..4096"
    );
    let rows = sqlx::query(
        "SELECT f.path, f.source_hash AS file_hash, f.allow_crlf, c.source_hash AS chunk_hash,
        c.start_byte, c.end_byte, c.start_line, c.start_column, c.end_line, c.end_column, v.distance
        FROM chunk_vectors v JOIN chunks c ON c.id = v.chunk_id JOIN files f ON f.id = c.file_id
        WHERE v.embedding MATCH ? AND v.k = ? ORDER BY v.distance",
    )
    .bind(vector_blob(vector)?)
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(Candidate {
                path: row.try_get("path")?,
                file_hash: row.try_get("file_hash")?,
                allow_crlf: row.try_get("allow_crlf")?,
                chunk_hash: row.try_get("chunk_hash")?,
                start_byte: usize::try_from(row.try_get::<i64, _>("start_byte")?)?,
                end_byte: usize::try_from(row.try_get::<i64, _>("end_byte")?)?,
                start_line: usize::try_from(row.try_get::<i64, _>("start_line")?)?,
                start_column: usize::try_from(row.try_get::<i64, _>("start_column")?)?,
                end_line: usize::try_from(row.try_get::<i64, _>("end_line")?)?,
                end_column: usize::try_from(row.try_get::<i64, _>("end_column")?)?,
                distance: row.try_get("distance")?,
            })
        })
        .collect()
}

/// Read and validate one source buffer before extracting a candidate's text.
/// A stale hit is represented explicitly so search can warn and fetch more.
pub fn read_candidate(root: &Path, candidate: &Candidate) -> Result<String> {
    let source = read_source(root, candidate)?;
    extract_candidate(&source, candidate).map(str::to_owned)
}

pub fn read_source(root: &Path, candidate: &Candidate) -> Result<String> {
    use crate::source::hash;
    let bytes = crate::source::read_worktree(root, &candidate.path)?
        .context("source missing; rerun den index")?;
    let source = String::from_utf8(bytes)?;
    if hash(source.as_bytes()) == candidate.file_hash {
        return Ok(source);
    }
    // Keep offsets, excerpts and hashes in the indexed Git blob's coordinate
    // system. Only an exact match of the entire reconstructed blob is valid.
    if candidate.allow_crlf && source.contains("\r\n") {
        let lf = source.replace("\r\n", "\n");
        if hash(lf.as_bytes()) == candidate.file_hash {
            return Ok(lf);
        }
    }
    anyhow::bail!("source changed; rerun den index")
}

pub fn extract_candidate<'a>(text: &'a str, candidate: &Candidate) -> Result<&'a str> {
    use crate::source::hash;
    let part = text
        .get(candidate.start_byte..candidate.end_byte)
        .context("invalid source offsets; rerun den index")?;
    ensure!(
        hash(part.as_bytes()) == candidate.chunk_hash,
        "chunk hash mismatch; rerun den index"
    );
    Ok(part)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn crlf_migration_preserves_existing_files_with_strict_hash_checks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.sqlite");
        let pool = open(&path).await.unwrap();
        // Restore the v1 schema and migration history before reopening it.
        sqlx::query("ALTER TABLE files DROP COLUMN allow_crlf")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version=2")
            .execute(&pool)
            .await
            .unwrap();
        let digest = crate::source::hash(b"original\n");
        sqlx::query(
            "INSERT INTO files (path, source_hash, splitter) VALUES ('doc.md', ?, 'markdown')",
        )
        .bind(&digest)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        let pool = open(&path).await.unwrap();
        let migrated: (String, bool) =
            sqlx::query_as("SELECT source_hash, allow_crlf FROM files WHERE path='doc.md'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(migrated, (digest, false));
        pool.close().await;
    }

    #[tokio::test]
    async fn migrations_and_extension_apply_to_every_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.sqlite");
        let pool = open(&path).await.unwrap();
        let mut one = pool.acquire().await.unwrap();
        let mut two = pool.acquire().await.unwrap();
        for connection in [&mut one, &mut two] {
            let version: String = sqlx::query_scalar("SELECT vec_version()")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert!(version.starts_with("v0.1.9"));
        }
        drop(one);
        drop(two);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO chunk_vectors(chunk_id, embedding) VALUES (1, ?)")
            .bind(vector_blob(&vec![1.0; 384]).unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM chunk_vectors")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        pool.close().await;
        let reopened = open(&path).await.unwrap();
        let migrations: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(&reopened)
            .await
            .unwrap();
        assert_eq!(migrations, 2);
        reopened.close().await;
    }
}
