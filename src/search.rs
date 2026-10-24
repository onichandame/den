use crate::database::{self, Candidate};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Serialize, Deserialize)]
pub struct Passage {
    #[serde(flatten)]
    pub candidate: Candidate,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_paths: Vec<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileResult {
    pub path: String,
    pub distance: f64,
    pub passages: Vec<Passage>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub query: String,
    pub mode: String,
    pub results: Vec<FileResult>,
    pub stale_paths: Vec<String>,
    pub candidate_limit_reached: bool,
}

pub async fn search(
    pool: &SqlitePool,
    root: &Path,
    query: String,
    vector: &[f32],
    limit: usize,
    max_passages: usize,
    prefix: Option<&str>,
) -> Result<Response> {
    ensure!((1..=4096).contains(&limit), "file limit must be 1..4096");
    ensure!(max_passages > 0, "max passages must be positive");
    let mut count = limit.saturating_mul(8).clamp(1, 4096);
    loop {
        let candidates = database::nearest(pool, vector, count).await?;
        let exhausted = candidates.len() < count;
        let mut response = aggregate(root, candidates, limit, max_passages, prefix);
        response.query = query.clone();
        if response.results.len() >= limit || exhausted || count == 4096 {
            response.candidate_limit_reached =
                count == 4096 && !exhausted && response.results.len() < limit;
            return Ok(response);
        }
        count = (count * 2).min(4096);
    }
}

fn aggregate(
    root: &Path,
    candidates: Vec<Candidate>,
    limit: usize,
    max_passages: usize,
    prefix: Option<&str>,
) -> Response {
    let mut groups: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for candidate in candidates {
        if prefix.is_none_or(|prefix| candidate.path.starts_with(prefix)) {
            groups
                .entry(candidate.path.clone())
                .or_default()
                .push(candidate);
        }
    }
    let mut results = Vec::new();
    let mut stale_paths = Vec::new();
    for (path, mut hits) in groups {
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        // Validate the file once, then validate every hit against the same buffer.
        let source = match database::read_source(root, &hits[0]) {
            Ok(source) => source,
            Err(_) => {
                stale_paths.push(path);
                continue;
            }
        };
        let file_hash = hits[0].file_hash.clone();
        let outline = if crate::chunking::route(&path) == "markdown" {
            crate::markdown::Outline::parse(&source)
        } else {
            crate::markdown::Outline::default()
        };
        let mut selected: Vec<Candidate> = Vec::new();
        for hit in hits {
            if hit.file_hash != file_hash || database::extract_candidate(&source, &hit).is_err() {
                if !stale_paths.contains(&path) {
                    stale_paths.push(path.clone());
                }
                continue;
            }
            let overlaps = selected
                .iter()
                .any(|s| hit.start_byte <= s.end_byte && hit.end_byte >= s.start_byte);
            if selected.len() >= max_passages && !overlaps {
                continue;
            }
            selected.push(hit);
            selected.sort_by_key(|s| s.start_byte);
            let mut merged: Vec<Candidate> = Vec::new();
            for next in selected.drain(..) {
                if let Some(last) = merged.last_mut() {
                    if next.start_byte <= last.end_byte {
                        if next.end_byte > last.end_byte {
                            last.end_byte = next.end_byte;
                            last.end_line = next.end_line;
                            last.end_column = next.end_column;
                        }
                        last.distance = last.distance.min(next.distance);
                        continue;
                    }
                }
                merged.push(next);
            }
            selected = merged;
        }
        if selected.is_empty() {
            continue;
        }
        let distance = selected
            .iter()
            .map(|s| s.distance)
            .min_by(f64::total_cmp)
            .unwrap();
        let passages = selected
            .into_iter()
            .map(|mut candidate| {
                let text = source[candidate.start_byte..candidate.end_byte].to_owned();
                candidate.chunk_hash = crate::source::hash(text.as_bytes());
                Passage {
                    document_title: outline.title.clone(),
                    section_paths: outline.paths(candidate.start_byte, candidate.end_byte),
                    candidate,
                    text,
                }
            })
            .collect();
        results.push(FileResult {
            path,
            distance,
            passages,
        });
    }
    results.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| a.path.cmp(&b.path))
    });
    results.truncate(limit);
    Response {
        query: String::new(),
        mode: "semantic".into(),
        results,
        stale_paths,
        candidate_limit_reached: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_decision_excerpt_has_title_and_heading_context() {
        let source = include_str!("../docs/decisions.md");
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let start = source.find("Den may return search results").unwrap();
        let end = source[start..].find("\n\n##").unwrap() + start;
        let mut candidate = hit("docs/decisions.md", source, start, end, 0.1);
        candidate.start_line = source[..start].bytes().filter(|b| *b == b'\n').count() + 1;
        candidate.end_line =
            candidate.start_line + source[start..end].bytes().filter(|b| *b == b'\n').count();
        let response = aggregate(root, vec![candidate], 1, 3, None);
        let passage = &response.results[0].passages[0];
        assert_eq!(passage.document_title.as_deref(), Some("den Decisions"));
        assert_eq!(
            passage.section_paths,
            vec![vec![
                "den Decisions",
                "D-005: Human judgment controls document lifecycle"
            ]]
        );
        assert_eq!(passage.text, &source[start..end]);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json["results"][0]["passages"][0]["section_paths"][0][1],
            "D-005: Human judgment controls document lifecycle"
        );
    }

    #[tokio::test]
    async fn retrieval_expands_past_one_dominating_file() {
        let dir = tempfile::tempdir().unwrap();
        let pool = database::open(&dir.path().join("index.sqlite"))
            .await
            .unwrap();
        let mut query = vec![0.0; 384];
        query[0] = 1.0;
        for (id, path, content) in [(1, "large.md", "a".repeat(40)), (2, "other.md", "b".into())] {
            std::fs::write(dir.path().join(path), &content).unwrap();
            sqlx::query(
                "INSERT INTO files (id, path, source_hash, splitter) VALUES (?, ?, ?, 'text')",
            )
            .bind(id)
            .bind(path)
            .bind(crate::source::hash(content.as_bytes()))
            .execute(&pool)
            .await
            .unwrap();
            let chunks = if id == 1 { 40 } else { 1 };
            for offset in 0..chunks {
                let chunk_id = id * 100 + offset;
                sqlx::query("INSERT INTO chunks (id, file_id, start_byte, end_byte, start_line, end_line, start_column, end_column, source_hash) VALUES (?, ?, ?, ?, 1, 1, ?, ?, ?)")
                    .bind(chunk_id).bind(id).bind(offset).bind(offset + 1).bind(offset + 1).bind(offset + 2)
                    .bind(crate::source::hash(&content.as_bytes()[offset as usize..offset as usize + 1]))
                    .execute(&pool).await.unwrap();
                let mut vector = query.clone();
                if id == 2 {
                    vector[1] = 1.0;
                }
                sqlx::query("INSERT INTO chunk_vectors (chunk_id, embedding) VALUES (?, ?)")
                    .bind(chunk_id)
                    .bind(database::vector_blob(&vector).unwrap())
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        let response = search(&pool, dir.path(), "test".into(), &query, 2, 3, None)
            .await
            .unwrap();
        assert_eq!(response.results.len(), 2);
        assert_eq!(response.results[1].path, "other.md");
        assert!(!response.candidate_limit_reached);
        let response = search(
            &pool,
            dir.path(),
            "test".into(),
            &query,
            1,
            3,
            Some("other"),
        )
        .await
        .unwrap();
        assert_eq!(response.results[0].path, "other.md");
        std::fs::write(dir.path().join("large.md"), "changed").unwrap();
        let response = search(&pool, dir.path(), "test".into(), &query, 1, 3, None)
            .await
            .unwrap();
        assert_eq!(response.results[0].path, "other.md");
        assert_eq!(response.stale_paths, ["large.md"]);
        pool.close().await;
    }

    fn hit(path: &str, source: &str, start: usize, end: usize, distance: f64) -> Candidate {
        Candidate {
            path: path.into(),
            file_hash: crate::source::hash(source.as_bytes()),
            chunk_hash: crate::source::hash(&source.as_bytes()[start..end]),
            start_byte: start,
            end_byte: end,
            start_line: 1,
            end_line: 1,
            start_column: start + 1,
            end_column: end + 1,
            distance,
        }
    }

    #[test]
    fn files_rank_by_best_hit_and_overlapping_passages_merge() {
        let dir = tempfile::tempdir().unwrap();
        let text = "abcdefghijklmnopqrst";
        std::fs::write(dir.path().join("a.md"), text).unwrap();
        std::fs::write(dir.path().join("b.md"), text).unwrap();
        let response = aggregate(
            dir.path(),
            vec![
                hit("a.md", text, 10, 15, 0.1),
                hit("a.md", text, 0, 5, 0.2),
                hit("a.md", text, 3, 8, 0.3),
                hit("a.md", text, 17, 20, 0.4),
                hit("b.md", text, 0, 5, 0.15),
            ],
            2,
            2,
            None,
        );
        assert_eq!(response.results.len(), 2);
        assert_eq!(response.results[0].path, "a.md");
        assert_eq!(response.results[0].distance, 0.1);
        let passages = &response.results[0].passages;
        assert_eq!(passages.len(), 2);
        assert_eq!(passages[0].text, "abcdefgh");
        assert_eq!(passages[1].text, "klmno");
        assert_eq!(
            passages[0].candidate.chunk_hash,
            crate::source::hash(b"abcdefgh")
        );
    }

    #[test]
    fn stale_files_do_not_consume_file_slots_and_prefix_filters() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "changed").unwrap();
        std::fs::write(dir.path().join("b.md"), "valid").unwrap();
        let response = aggregate(
            dir.path(),
            vec![
                hit("a.md", "old", 0, 3, 0.1),
                hit("b.md", "valid", 0, 5, 0.2),
            ],
            1,
            3,
            None,
        );
        assert_eq!(response.results[0].path, "b.md");
        assert_eq!(response.stale_paths, ["a.md"]);
        let response = aggregate(
            dir.path(),
            vec![hit("b.md", "valid", 0, 5, 0.2)],
            1,
            3,
            Some("a"),
        );
        assert!(response.results.is_empty());
    }
}
