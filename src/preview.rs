mod markdown;

use aho_corasick::AhoCorasick;
use console::{truncate_str, Term};
use den::search::Response;
use std::{
    fmt::Write,
    path::{Component, Path},
    time::Duration,
};
use url::Url;

const INDENT: &str = "     ";
const ROWS: usize = 4;

// Never echo terminal controls from a repository file or a query.
fn clean(text: &str) -> String {
    text.replace(char::is_control, " ")
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Style {
    #[default]
    Plain,
    Bold,
    Muted,
    Path,
    Link,
    Code,
    Match,
}

impl Style {
    fn paint(self, text: &str, color: bool) -> String {
        if !color || text.is_empty() || self == Self::Plain {
            return text.to_owned();
        }
        let code = match self {
            Self::Bold => "1",
            Self::Muted => "90",
            Self::Path => "36",
            Self::Link => "4",
            Self::Code => "35",
            Self::Match => "33",
            Self::Plain => unreachable!(),
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }
}

// Adjacent Han pairs let a Chinese question match shorter phrases without
// highlighting each isolated character. Merge overlapping hits when painting.
fn keywords(query: &str) -> Option<AhoCorasick> {
    let mut terms = Vec::new();
    let mut previous = None;
    for (i, ch) in query.char_indices() {
        if !"但的了和吗".contains(ch)
            && matches!(ch, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
        {
            if let Some(start) = previous {
                terms.push(&query[start..i + ch.len_utf8()]);
            }
            previous = Some(i);
        } else {
            previous = None;
        }
    }
    terms.extend(
        query
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .filter(|s| s.len() >= 2 || s.len() == query.len() && !s.is_empty()),
    );
    AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .build(terms)
        .ok()
}

#[derive(Default)]
struct Line {
    text: String,
    // One style per UTF-8 byte so textwrap and the matcher share coordinates.
    styles: Vec<Style>,
}

impl Line {
    fn push(&mut self, text: &str, style: Style) {
        self.text.push_str(&clean(text));
        self.styles.resize(self.text.len(), style);
    }

    fn highlight(&mut self, matcher: &AhoCorasick) {
        for hit in matcher.find_overlapping_iter(&self.text) {
            self.styles[hit.range()].fill(Style::Match);
        }
    }

    fn paint(&self, start: usize, text: &str, color: bool) -> String {
        if !color {
            return text.to_owned();
        }
        let mut result = String::new();
        let mut from = 0;
        for (i, _) in text.char_indices().skip(1) {
            if self.styles[start + i] != self.styles[start + from] {
                result.push_str(&self.styles[start + from].paint(&text[from..i], true));
                from = i;
            }
        }
        if !text.is_empty() {
            result.push_str(&self.styles[start + from].paint(&text[from..], true));
        }
        result
    }
}

fn body(
    output: &mut String,
    source: &str,
    width: usize,
    markdown: bool,
    matcher: Option<&AhoCorasick>,
) {
    let mut lines = if markdown {
        markdown::lines(source, width)
    } else {
        Vec::new()
    };
    if lines.is_empty() {
        for text in source.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let mut line = Line::default();
            line.push(text, Style::Plain);
            lines.push(line);
        }
    }
    let mut rows = Vec::new();
    'lines: for line in &mut lines {
        if let Some(matcher) = matcher {
            line.highlight(matcher);
        }
        let mut start = 0;
        for part in textwrap::wrap(&line.text, width) {
            if part.is_empty() {
                continue;
            }
            // Wrapping can drop whitespace between the original slices.
            let Some(offset) = line.text[start..].find(part.as_ref()) else {
                continue;
            };
            start += offset;
            let end = start + part.len();
            rows.push((&*line, start, part));
            if rows.len() > ROWS {
                break 'lines;
            }
            start = end;
        }
    }
    let more = rows.len() > ROWS;
    for (i, (line, start, part)) in rows.into_iter().take(ROWS).enumerate() {
        let truncated = more && i + 1 == ROWS;
        let width = width - usize::from(truncated);
        let part = if truncated && (part.starts_with("```") || part.starts_with("~~~")) {
            ""
        } else {
            &part
        };
        let part = truncate_str(part, width, "");
        let suffix = if truncated { "…" } else { "" };
        writeln!(
            output,
            "{INDENT}{}{suffix}",
            line.paint(start, &part, matcher.is_some())
        )
        .unwrap();
    }
}

fn location(root: Option<&Path>, path: &str, line: usize) -> String {
    let Some(root) = root else {
        return format!("{}:{line}", clean(path));
    };
    let label = Style::Path.paint(&clean(path), true);
    // Link only repository paths. Never use Markdown destinations as terminal commands.
    let label = match Url::from_file_path(root.join(path)) {
        Ok(url)
            if Path::new(path)
                .components()
                .all(|p| matches!(p, Component::Normal(_))) =>
        {
            format!("\x1b]8;;{url}\x1b\\{label}\x1b]8;;\x1b\\")
        }
        _ => label,
    };
    format!("{label}{}", Style::Muted.paint(&format!(":{line}"), true))
}

pub fn render(response: &Response, elapsed: Duration, root: &Path) -> String {
    let term = Term::stdout();
    let width = term.size_checked().map_or(80, |(_, w)| usize::from(w));
    render_with(
        response,
        elapsed,
        width,
        term.is_term(),
        term.features().colors_supported().then_some(root),
    )
}

fn render_with(
    response: &Response,
    elapsed: Duration,
    width: usize,
    tty: bool,
    root: Option<&Path>,
) -> String {
    let width = width.clamp(16, 120);
    let body_width = width - INDENT.len();
    let mut output = String::new();
    let color = root.is_some();
    let matcher = root.and_then(|_| keywords(&response.query));
    let query = clean(&response.query);
    writeln!(
        output,
        " Search  {}",
        Style::Bold.paint(&truncate_str(&query, width - 9, "…"), color)
    )
    .unwrap();
    for (index, result) in response.results.iter().enumerate() {
        let mut passages: Vec<_> = result.passages.iter().collect();
        passages.sort_by(|a, b| a.candidate.distance.total_cmp(&b.candidate.distance));
        let title = passages.first().and_then(|p| p.document_title.as_deref());
        let label = title
            .or_else(|| Path::new(&result.path).file_name()?.to_str())
            .unwrap_or(&result.path);
        writeln!(
            output,
            "\n {}  {}",
            Style::Muted.paint(&format!("{:02}", index + 1), color),
            Style::Bold.paint(&truncate_str(&clean(label), body_width, "…"), color)
        )
        .unwrap();
        for (i, passage) in passages.into_iter().enumerate() {
            if i > 0 {
                output.push('\n');
            }
            writeln!(
                output,
                "{INDENT}{}",
                location(root, &result.path, passage.candidate.start_line)
            )
            .unwrap();
            if let Some(path) = passage.section_paths.first() {
                let parts = if path.first().map(String::as_str) == title {
                    path.get(1..).unwrap_or_default()
                } else {
                    path
                };
                if !parts.is_empty() {
                    let label = clean(&parts.join(" › "));
                    let nav = format!("└─ {}", truncate_str(&label, body_width - 3, "…"));
                    writeln!(output, "{INDENT}{}", Style::Muted.paint(&nav, color)).unwrap();
                }
            }
            body(
                &mut output,
                &passage.text,
                body_width,
                tty && den::chunking::route(&result.path) == "markdown",
                matcher.as_ref(),
            );
        }
    }
    let count = response.results.len();
    if count == 0 {
        output.push_str("\n No semantic matches.\n");
    }
    let noun = if count == 1 { "result" } else { "results" };
    let summary = format!("{count} {noun} · {} ms", elapsed.as_millis());
    writeln!(output, "\n {}", Style::Muted.paint(&summary, color)).unwrap();
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use den::{
        database::Candidate,
        search::{FileResult, Passage},
    };

    // A redirected stdout keeps the original plain text preview contract.
    fn render(response: &Response, width: usize, elapsed: Duration) -> String {
        render_with(response, elapsed, width, false, None)
    }

    fn passage(distance: f64, line: usize, text: &str) -> Passage {
        Passage {
            candidate: Candidate {
                path: "docs/a.md".into(),
                file_hash: String::new(),
                chunk_hash: String::new(),
                start_byte: 0,
                end_byte: text.len(),
                start_line: line,
                end_line: line,
                start_column: 1,
                end_column: 1,
                distance,
            },
            text: text.into(),
            document_title: Some("行情与数据".into()),
            section_paths: vec![vec!["行情与数据".into(), "超时排查".into()]],
        }
    }

    fn response(passages: Vec<Passage>) -> Response {
        Response {
            query: "怎么排查".into(),
            mode: "semantic".into(),
            stale_paths: Vec::new(),
            candidate_limit_reached: false,
            results: vec![FileResult {
                path: "docs/a.md".into(),
                distance: 0.1,
                passages,
            }],
        }
    }

    #[test]
    fn previews_rank_by_distance_without_mutating_json_or_repeating_title() {
        let response = response(vec![passage(0.8, 1, "earlier"), passage(0.1, 143, "best")]);
        let json = serde_json::to_value(&response).unwrap();
        let output = render(&response, 80, Duration::from_millis(42));
        assert!(output.find("best").unwrap() < output.find("earlier").unwrap());
        assert!(output.contains("docs/a.md:143\n     └─ 超时排查\n     best"));
        assert_eq!(output.matches("行情与数据").count(), 1);
        assert!(!output.contains("distance"));
        assert!(output.ends_with("1 result · 42 ms\n"));
        assert_eq!(json, serde_json::to_value(&response).unwrap());
    }

    #[test]
    fn narrow_previews_wrap_cjk_and_mark_omissions() {
        let text = format!(
            "- [读取](a.md){}\nnot visible",
            "连接超时需要重试。".repeat(20)
        );
        let output = render(&response(vec![passage(0.1, 10, &text)]), 32, Duration::ZERO);
        assert!(output.lines().all(|s| console::measure_text_width(s) <= 32));
        assert!(output.contains("- [读取](a.md)连接"));
        assert!(!output.contains("not visible"));
        let body = output
            .split_once("超时排查\n")
            .unwrap()
            .1
            .split_once("\n\n")
            .unwrap()
            .0;
        assert_eq!(body.lines().count(), 4);
        assert!(body.ends_with('…'));
    }

    #[test]
    fn omit_dangling_code_fence_at_truncation() {
        let text = "one\ntwo\nthree\n```bash\necho foo\n```";
        let output = render(&response(vec![passage(0.1, 10, text)]), 80, Duration::ZERO);
        assert!(output.contains("three\n     …\n"));
        assert!(!output.contains("```"));
    }

    #[test]
    fn unstructured_files_and_empty_matches_remain_readable() {
        let mut hit = passage(0.1, 7, "text\x1b[31m");
        hit.document_title = None;
        hit.section_paths.clear();
        let mut response = response(vec![hit]);
        let output = render(&response, 80, Duration::ZERO);
        assert!(output.contains("01  a.md"));
        assert!(!output.contains('\x1b'));
        assert!(!output.contains("└─"));
        response.results.clear();
        assert!(render(&response, 80, Duration::ZERO).contains("No semantic matches."));
    }

    #[test]
    fn terminal_renders_labels_and_matches_without_rendering_untrusted_urls() {
        let mut result = response(vec![passage(
            0.1, 143,
            "- [指南](https://example.invalid/foo) **认证** `FileIO`\n> BASIN 连接成功但读取超时，需排查。",
        )]);
        result.query = "Basin 能连上但读文件超时怎么排查".into();
        let output = render_with(
            &result,
            Duration::ZERO,
            80,
            true,
            Some(Path::new("/tmp/repo")),
        );
        for part in [
            "\x1b[1m行情与数据\x1b[0m",
            "\x1b[90m01\x1b[0m",
            "\x1b[36mdocs/a.md\x1b[0m",
            "\x1b[90m:143\x1b[0m",
            "\x1b[4m指南\x1b[0m",
            "\x1b[1m认证\x1b[0m",
            "\x1b[35mFileIO\x1b[0m",
            "\x1b[33mBASIN\x1b[0m",
            "\x1b[33m超时\x1b[0m",
            "成功但读取",
        ] {
            assert!(output.contains(part), "missing {part:?} in {output:?}");
        }
        assert!(!output.contains("https://"));
        let plain = render_with(&result, Duration::ZERO, 80, true, None);
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("• 指南 认证 FileIO\n     ▏ BASIN"));
        let pipe = render(&result, 80, Duration::ZERO);
        assert!(!pipe.contains('\x1b'));
        assert!(pipe.contains("[指南](https://example.invalid/foo)"));
    }

    #[test]
    fn file_links_encode_reserved_bytes_and_reject_external_paths() {
        let root = Some(Path::new("/repo root"));
        let path = location(root, "指南/100%?#\x1b.md", 42);
        assert!(path.contains("file:///repo%20root/%E6%8C%87%E5%8D%97/100%25%3F%23%1B.md"));
        assert_eq!(path.matches("\x1b]8;;").count(), 2);
        assert!(!location(root, "../outside.md", 1).contains("\x1b]"));
        assert!(!location(root, "/outside.md", 1).contains("\x1b]"));
    }

    #[test]
    fn terminal_formats_headings_code_and_numbered_items_with_a_plain_fallback() {
        let text = "### Steps\n\n1. First\n2. Next\n\n```rs\n  run();\n```";
        let mut result = response(vec![passage(0.1, 1, text)]);
        let formatted = render_with(&result, Duration::ZERO, 80, true, None);
        assert!(formatted.contains("Steps\n     1. First\n     2. Next\n     │   run();"));
        result.results[0].path = "lib.rs".into();
        let literal = render_with(&result, Duration::ZERO, 80, true, None);
        assert!(literal.contains("### Steps"));
        result.results[0].path = "empty.md".into();
        result.results[0].passages[0].text = "---".into();
        assert!(render_with(&result, Duration::ZERO, 80, true, None).contains("---"));
    }

    #[test]
    fn terminal_aligns_mixed_width_tables_and_clips_long_cells() {
        let source = format!(
            "| 状态 | 资料 | 验证 |\n|---|---|---|\n| 待确认 | {} | [HTML](very-long-destination) |\n",
            "hello 数据".repeat(40)
        );
        for width in [46, 80, 120, 160] {
            let result = response(vec![passage(0.1, 7, &source)]);
            let output = render_with(&result, Duration::ZERO, width, true, None);
            let rows = output
                .lines()
                .filter(|r| r.contains(" │ "))
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 2);
            assert!(rows[1].ends_with("│ HTML"));
            assert!(rows[1].contains('…'));
            assert!(rows.iter().all(|s| console::measure_text_width(s) <= width));
            let offsets = |row: &str| {
                row.match_indices('│')
                    .map(|(i, _)| console::measure_text_width(&row[..i]))
                    .collect::<Vec<_>>()
            };
            assert_eq!(offsets(rows[0]), offsets(rows[1]));
        }
    }
}
