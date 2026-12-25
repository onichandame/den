use crate::{
    database::{self, Candidate},
    source::Snapshot,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
pub struct Passage {
    #[serde(flatten)]
    pub candidate: Candidate,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_paths: Vec<Vec<String>>,
    /// Markdown layout context, excluded from source coordinates and hashes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_prefix: Option<String>,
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
    snapshot: &Snapshot,
    query: String,
    vector: &[f32],
    limit: usize,
    max_passages: usize,
    prefix: Option<&str>,
) -> Result<Response> {
    search_with_options(
        pool,
        snapshot,
        query,
        vector,
        SearchOptions {
            limit,
            max_passages,
            prefix,
            preview: false,
        },
    )
    .await
}

pub struct SearchOptions<'a> {
    pub limit: usize,
    pub max_passages: usize,
    pub prefix: Option<&'a str>,
    /// Return the strongest original chunk in each merged span for text previews.
    pub preview: bool,
}

pub async fn search_with_options(
    pool: &SqlitePool,
    snapshot: &Snapshot,
    query: String,
    vector: &[f32],
    options: SearchOptions<'_>,
) -> Result<Response> {
    let SearchOptions {
        limit,
        max_passages,
        prefix,
        preview,
    } = options;
    ensure!((1..=4096).contains(&limit), "file limit must be 1..4096");
    ensure!(max_passages > 0, "max passages must be positive");
    let mut count = limit.saturating_mul(8).clamp(1, 4096);
    loop {
        let candidates = database::nearest(pool, vector, count).await?;
        let exhausted = candidates.len() < count;
        let mut response = aggregate(
            snapshot,
            candidates,
            limit,
            max_passages,
            prefix,
            preview.then_some(&query),
        );
        response.query = query.clone();
        if response.results.len() >= limit || exhausted || count == 4096 {
            response.candidate_limit_reached =
                count == 4096 && !exhausted && response.results.len() < limit;
            return Ok(response);
        }
        count = (count * 2).min(4096);
    }
}

// Keep the actual best hit as well as the merged boundaries. A weaker
// overlapping chunk can move the start far away from the useful text.
struct Span<'a> {
    first: &'a Candidate,
    last: &'a Candidate,
    best: &'a Candidate,
}

impl Span<'_> {
    fn candidate(
        self,
        source: &str,
        outline: &crate::markdown::Outline,
        preview_query: Option<&str>,
    ) -> Candidate {
        let mut hit = self.best.clone();
        if let Some(query) = preview_query {
            let raw = hit.start_byte..hit.end_byte;
            let focus = outline.preview(source, raw.clone(), query);
            let position = |offset| {
                let prefix = &source[raw.start..offset];
                let line = hit.start_line + prefix.matches('\n').count();
                let column = match prefix.rsplit_once('\n') {
                    Some((_, last)) => 1 + last.chars().count(),
                    None => hit.start_column + prefix.chars().count(),
                };
                (line, column)
            };
            let start = position(focus.start);
            let end = position(focus.end);
            (hit.start_line, hit.start_column) = start;
            (hit.end_line, hit.end_column) = end;
            hit.start_byte = focus.start;
            hit.end_byte = focus.end;
        } else {
            hit.start_byte = self.first.start_byte;
            hit.start_line = self.first.start_line;
            hit.start_column = self.first.start_column;
            hit.end_byte = self.last.end_byte;
            hit.end_line = self.last.end_line;
            hit.end_column = self.last.end_column;
        }
        hit
    }
}

fn aggregate(
    snapshot: &Snapshot,
    candidates: Vec<Candidate>,
    limit: usize,
    max_passages: usize,
    prefix: Option<&str>,
    preview_query: Option<&str>,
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
    // BTreeMap gives stable path order on ties. Load only the strongest
    // groups needed to fill the requested number of valid results.
    let mut groups: Vec<_> = groups.into_iter().collect();
    for (_, hits) in &mut groups {
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
    }
    groups.sort_by(|a, b| a.1[0].distance.total_cmp(&b.1[0].distance));
    let mut results = Vec::new();
    let mut stale_paths = Vec::new();
    let mut rank_changed = false;
    for (path, hits) in groups {
        if results.len() >= limit && !rank_changed {
            break;
        }
        let Some((file_hash, source)) = snapshot.document(&path) else {
            stale_paths.push(path);
            continue;
        };
        let outline = if crate::chunking::route(&path) != "markdown" {
            crate::markdown::Outline::default()
        } else if preview_query.is_some() {
            crate::markdown::Outline::for_preview(source)
        } else {
            crate::markdown::Outline::parse(source)
        };
        let mut selected: Vec<Span> = Vec::new();
        for hit in &hits {
            if hit.file_hash != file_hash || database::extract_candidate(source, hit).is_err() {
                if !stale_paths.contains(&path) {
                    stale_paths.push(path.clone());
                }
                continue;
            }
            let overlaps = selected
                .iter()
                .any(|s| hit.start_byte <= s.last.end_byte && hit.end_byte >= s.first.start_byte);
            if selected.len() >= max_passages && !overlaps {
                continue;
            }
            selected.push(Span {
                first: hit,
                last: hit,
                best: hit,
            });
            selected.sort_by_key(|s| s.first.start_byte);
            let mut merged: Vec<Span> = Vec::new();
            for next in selected.drain(..) {
                if let Some(previous) = merged.last_mut() {
                    if next.first.start_byte <= previous.last.end_byte {
                        if next.last.end_byte > previous.last.end_byte {
                            previous.last = next.last;
                        }
                        if next.best.distance < previous.best.distance {
                            previous.best = next.best;
                        }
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
            .map(|s| s.best.distance)
            .min_by(f64::total_cmp)
            .unwrap();
        // A bad leading chunk can demote a file. In that exceptional case
        // consider the remaining groups before applying the final cutoff.
        rank_changed |= distance != hits[0].distance;
        let passages = selected
            .into_iter()
            .map(|span| {
                let mut candidate = span.candidate(source, &outline, preview_query);
                let text = source[candidate.start_byte..candidate.end_byte].to_owned();
                candidate.chunk_hash = crate::source::hash(text.as_bytes());
                Passage {
                    document_title: outline.title.clone(),
                    section_paths: outline.paths(candidate.start_byte, candidate.end_byte),
                    table_prefix: preview_query
                        .and_then(|_| outline.table_prefix(source, candidate.start_byte)),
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

    fn sources(files: &[(&str, &str)]) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for &(path, text) in files {
            snapshot
                .files
                .insert(path.to_owned(), crate::source::SourceFile::from_text(text));
        }
        snapshot
    }

    #[test]
    fn repository_decision_excerpt_has_title_and_heading_context() {
        let source = include_str!("../docs/decisions.md");
        let snapshot = sources(&[("docs/decisions.md", source)]);
        let start = source.find("Den may return search results").unwrap();
        let end = source.find("## D-006").unwrap();
        let mut candidate = hit("docs/decisions.md", source, start, end, 0.1);
        candidate.start_line = source[..start].bytes().filter(|b| *b == b'\n').count() + 1;
        candidate.end_line =
            candidate.start_line + source[start..end].bytes().filter(|b| *b == b'\n').count();
        let response = aggregate(&snapshot, vec![candidate], 1, 3, None, None);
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
        let snapshot = sources(&[("large.md", &"a".repeat(40)), ("other.md", "b")]);
        let response = search(&pool, &snapshot, "test".into(), &query, 2, 3, None)
            .await
            .unwrap();
        assert_eq!(response.results.len(), 2);
        assert_eq!(response.results[1].path, "other.md");
        assert!(!response.candidate_limit_reached);
        let response = search(&pool, &snapshot, "test".into(), &query, 1, 3, Some("other"))
            .await
            .unwrap();
        assert_eq!(response.results[0].path, "other.md");
        let snapshot = sources(&[("large.md", "changed"), ("other.md", "b")]);
        let response = search(&pool, &snapshot, "test".into(), &query, 1, 3, None)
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
        let text = "abcdefghijklmnopqrst";
        let snapshot = sources(&[("a.md", text), ("b.md", text)]);
        let response = aggregate(
            &snapshot,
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
    fn preview_locates_matching_section_in_a_multi_section_chunk() {
        let source = include_str!("../docs/decisions.md");
        let snapshot = sources(&[("docs/decisions.md", source)]);
        let end = source.find("## D-004").unwrap();
        let candidate = hit("docs/decisions.md", source, 0, end, 0.1);
        let response = aggregate(&snapshot, vec![candidate], 1, 1, None, Some("staged blob"));
        let passage = &response.results[0].passages[0];
        assert!(passage.text.starts_with("The pre-commit integration"));
        assert_eq!(
            source.lines().nth(passage.candidate.start_line - 1),
            passage.text.lines().next()
        );
        assert!(passage.section_paths[0][1].starts_with("D-003"));
    }

    #[test]
    fn heading_and_table_previews_preserve_evidence_and_source_coordinates() {
        let path = "index.md";
        let heading = "## NDQ 与 BTC 组合研究";
        let header = "| 类型 | 记录 |\r\n| --- | --- |\r\n";
        let row = "| 币安截面 | ADR-188 复现 |";
        let source = format!(
            "{heading}\r\n\r\n{header}| 旧条目 | ADR-187 |\r\n{row}\r\n\r\n## Other\r\n不要显示"
        );
        let snapshot = sources(&[(path, &source)]);
        let run = |end, query| {
            let start = if end == heading.len() {
                0
            } else {
                source.find(row).unwrap()
            };
            let mut candidate = hit(path, &source, start, end, 0.1);
            candidate.start_line = if start == 0 { 1 } else { 6 };
            candidate.start_column = 1;
            aggregate(&snapshot, vec![candidate], 1, 1, None, query)
        };
        let query = Some("BTC_ENABLED NDQ_ENABLED");
        let preview = run(heading.len(), query);
        let p = &preview.results[0].passages[0];
        assert!(p.text.starts_with(header));
        assert!(p.text.contains(row));
        assert!(!p.text.contains("Other"));
        assert_eq!(p.candidate.start_line, 3);
        assert_eq!(p.candidate.start_column, 1);
        assert_eq!(p.section_paths[0], ["NDQ 与 BTC 组合研究"]);
        assert_eq!(
            database::extract_candidate(&source, &p.candidate).unwrap(),
            p.text
        );
        let full = run(heading.len(), None);
        assert_eq!(full.results[0].passages[0].text, heading);

        let end = source.find(row).unwrap() + row.len();
        let preview = run(end, query);
        let p = &preview.results[0].passages[0];
        assert_eq!(p.text, row);
        assert_eq!(p.candidate.start_line, 6);
        assert_eq!(p.candidate.end_column, 1 + row.chars().count());
        assert_eq!(p.table_prefix.as_deref(), Some(header));
        assert_eq!(
            database::extract_candidate(&source, &p.candidate).unwrap(),
            row
        );
        let json = serde_json::to_value(run(end, None)).unwrap();
        assert!(json["results"][0]["passages"][0]
            .get("table_prefix")
            .is_none());
    }

    #[test]
    fn merged_preview_starts_at_best_chunk_and_json_keeps_full_span() {
        let text = "# Manual\n## Intro\nOld context.\n## Reading\nBest answer.";
        let snapshot = sources(&[("manual.md", text)]);
        let start = text.find("Best answer").unwrap();
        let run = |preview| {
            let mut best = hit("manual.md", text, start, text.len(), 0.1);
            best.start_line = 5;
            let earlier = hit("manual.md", text, 0, start + 4, 0.4);
            aggregate(&snapshot, vec![earlier, best], 1, 1, None, preview)
        };
        let response = run(Some("best"));
        let preview = &response.results[0].passages[0];
        assert_eq!(preview.text, "Best answer.");
        assert_eq!(preview.candidate.start_line, 5);
        assert_eq!(preview.section_paths[0], ["Manual", "Reading"]);
        let json = run(None);
        let full = &json.results[0].passages[0];
        assert_eq!(full.text, text);
        assert_eq!(full.candidate.start_line, 1);
        assert_eq!(full.candidate.distance, 0.1);
    }

    #[test]
    fn stop_loading_after_enough_valid_groups_in_score_then_path_order() {
        // Missing paths would be reported stale if we tried to load them.
        let snapshot = sources(&[("b.md", "valid")]);
        let response = aggregate(
            &snapshot,
            vec![
                hit("a.md", "worse", 0, 5, 0.8),
                hit("c.md", "equal", 0, 5, 0.2),
                hit("b.md", "valid", 0, 5, 0.2),
                hit("missing.md", "stale", 0, 5, 0.1),
            ],
            1,
            1,
            None,
            None,
        );
        assert_eq!(response.results[0].path, "b.md");
        assert_eq!(response.stale_paths, ["missing.md"]);
    }

    #[test]
    fn stale_files_do_not_consume_file_slots_and_prefix_filters() {
        let snapshot = sources(&[("a.md", "changed"), ("b.md", "valid")]);
        let response = aggregate(
            &snapshot,
            vec![
                hit("a.md", "old", 0, 3, 0.1),
                hit("b.md", "valid", 0, 5, 0.2),
            ],
            1,
            3,
            None,
            None,
        );
        assert_eq!(response.results[0].path, "b.md");
        assert_eq!(response.stale_paths, ["a.md"]);
        let response = aggregate(
            &snapshot,
            vec![hit("b.md", "valid", 0, 5, 0.2)],
            1,
            3,
            Some("a"),
            None,
        );
        assert!(response.results.is_empty());
    }
}
