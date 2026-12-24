mod markdown;

use aho_corasick::AhoCorasick;
use console::{measure_text_width, truncate_str};
use den::search::{Passage, Response};
use std::{
    fmt::Write,
    path::{Component, Path},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use url::Url;

pub fn output_closed(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    if error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_NO_DATA as i32) {
        return true;
    }
    error.kind() == std::io::ErrorKind::BrokenPipe
}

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
    passage: &Passage,
    width: usize,
    markdown: bool,
    matcher: Option<&AhoCorasick>,
) {
    let source = &passage.text;
    let mut lines = if markdown {
        if let Some(prefix) = &passage.table_prefix {
            markdown::lines(&format!("{prefix}{source}"), width)
        } else {
            markdown::lines(source, width)
        }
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
    labeled_location(root, path, &clean(path), line)
}

fn labeled_location(root: Option<&Path>, path: &str, label: &str, line: usize) -> String {
    let Some(root) = root else {
        return format!("{label}:{line}");
    };
    let label = Style::Path.paint(label, true);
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Preview,
    Compact,
    Full,
    Debug,
}

fn label<'a>(path: &'a str, title: Option<&'a str>) -> &'a str {
    title
        .or_else(|| Path::new(path).file_name()?.to_str())
        .unwrap_or(path)
}

/// Keep the top directory and as many trailing components as fit. For a
/// particularly long filename retain the extension and whole graphemes.
fn compact_path(path: &str, width: usize) -> String {
    if measure_text_width(path) <= width {
        return path.to_owned();
    }
    let first = path.split('/').next().unwrap_or_default();
    let mut suffix = path.rsplit('/').next().unwrap_or_default();
    let mut size = measure_text_width(suffix) + 2; // …/
    if size <= width {
        let keep_first = measure_text_width(first) + 1 + size <= width;
        if keep_first {
            size += measure_text_width(first) + 1;
        }
        for (slash, _) in path.rmatch_indices('/').skip(1) {
            let longer = &path[slash + 1..];
            size += measure_text_width(&longer[..longer.len() - suffix.len()]);
            if size > width {
                break;
            }
            suffix = longer;
        }
        return if keep_first {
            format!("{first}/…/{suffix}")
        } else {
            format!("…/{suffix}")
        };
    }
    let mut used = 1;
    let mut start = suffix.len();
    for (offset, grapheme) in suffix.grapheme_indices(true).rev() {
        used += measure_text_width(grapheme);
        if used > width {
            break;
        }
        start = offset;
    }
    format!("…{}", &suffix[start..])
}

fn compact(response: &Response, width: usize, tty: bool, root: Option<&Path>) -> String {
    let color = root.is_some();
    let mut rows = Vec::new();
    let mut title_width = 0;
    let mut path_width = 0;
    for file in &response.results {
        let Some(best) = file
            .passages
            .iter()
            .min_by(|a, b| a.candidate.distance.total_cmp(&b.candidate.distance))
        else {
            continue;
        };
        let title = clean(label(&file.path, best.document_title.as_deref()));
        let line = best.candidate.start_line;
        let size = measure_text_width(&clean(&file.path)) + 1 + line.to_string().len();
        title_width = title_width.max(measure_text_width(&title));
        path_width = path_width.max(size);
        rows.push((title, &file.path, line, size));
    }
    if rows.is_empty() {
        return "No semantic matches.\n".into();
    }
    let rank_width = rows.len().to_string().len().max(2);
    let available = width.saturating_sub(rank_width + 5);
    // Reserve a third for titles when paths are long. Pipes keep full paths.
    let column = title_width.min(available.saturating_sub(path_width).max(available / 3));
    let mut output = String::new();
    for (index, (title, path, line, size)) in rows.into_iter().enumerate() {
        let line_width = 1 + line.to_string().len();
        let room = if tty {
            column.min(available.saturating_sub(line_width + 1))
        } else {
            column.min(available.saturating_sub(size).max(1))
        };
        let location = if tty && room + size > available {
            let budget = available.saturating_sub(room + line_width);
            let short = compact_path(&clean(path), budget);
            labeled_location(root, path, &short, line)
        } else {
            location(root, path, line)
        };
        let title = truncate_str(&title, room, "…");
        let padding = room.saturating_sub(measure_text_width(&title));
        writeln!(
            output,
            " {}  {}{:padding$}  {}",
            Style::Muted.paint(&format!("{:0rank_width$}", index + 1), color),
            Style::Bold.paint(&title, color),
            "",
            location
        )
        .unwrap();
    }
    output
}

// Retain Markdown and indentation, including blank lines, for complete passages.
// Only JSON carries the exact original control characters.
fn complete_body(output: &mut String, text: &str, matcher: Option<&AhoCorasick>) {
    let text = text.replace("\r\n", "\n").replace(
        |ch: char| ch.is_control() && !matches!(ch, '\n' | '\t'),
        " ",
    );
    if let Some(matcher) = matcher {
        let mut line = Line {
            styles: vec![Style::Plain; text.len()],
            text,
        };
        line.highlight(matcher);
        output.push_str(&line.paint(0, &line.text, true));
    } else {
        output.push_str(&text);
    }
    if !output.ends_with('\n') {
        output.push('\n');
    }
}

fn debug_passage(output: &mut String, passage: &Passage, index: usize, color: bool) {
    let hit = &passage.candidate;
    let details = format!(
        "passage={} distance={} bytes={}..{} source={}:{}..{}:{}\n{INDENT}chunk_hash={}",
        index + 1,
        hit.distance,
        hit.start_byte,
        hit.end_byte,
        hit.start_line,
        hit.start_column,
        hit.end_line,
        hit.end_column,
        clean(&hit.chunk_hash)
    );
    writeln!(output, "{INDENT}{}", Style::Muted.paint(&details, color)).unwrap();
}

pub fn render(response: &Response, elapsed: Duration, root: &Path, mode: Mode) -> String {
    let term = console::Term::stdout();
    let width = term.size_checked().map_or(80, |(_, w)| usize::from(w));
    render_with(
        response,
        elapsed,
        width,
        term.is_term(),
        term.features().colors_supported().then_some(root),
        mode,
    )
}

fn render_with(
    response: &Response,
    elapsed: Duration,
    width: usize,
    tty: bool,
    root: Option<&Path>,
    mode: Mode,
) -> String {
    if mode == Mode::Compact {
        return compact(response, width, tty, root);
    }
    let preview = mode == Mode::Preview;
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
        let label = clean(label(&result.path, title));
        let label = if preview {
            truncate_str(&label, body_width, "…")
        } else {
            label.into()
        };
        writeln!(
            output,
            "\n {}  {}",
            Style::Muted.paint(&format!("{:02}", index + 1), color),
            Style::Bold.paint(&label, color)
        )
        .unwrap();
        if mode == Mode::Debug {
            if let Some(first) = passages.first() {
                let details = format!(
                    "file distance={} passages={}\n{INDENT}file_hash={}",
                    result.distance,
                    passages.len(),
                    clean(&first.candidate.file_hash)
                );
                writeln!(output, "{INDENT}{}", Style::Muted.paint(&details, color)).unwrap();
            }
        }
        for (i, passage) in passages.into_iter().enumerate() {
            if i > 0 {
                output.push('\n');
            }
            let hit = &passage.candidate;
            let mut at = location(root, &result.path, hit.start_line);
            if !preview {
                // The end position in the index is exclusive.
                let last = hit
                    .end_line
                    .saturating_sub(usize::from(hit.end_column == 1))
                    .max(hit.start_line);
                if last > hit.start_line {
                    at.push_str(&Style::Muted.paint(&format!("-{last}"), color));
                }
            }
            writeln!(output, "{INDENT}{at}").unwrap();
            for path in &passage.section_paths {
                let parts = if path.first().map(String::as_str) == title {
                    path.get(1..).unwrap_or_default()
                } else {
                    path
                };
                if !parts.is_empty() {
                    let label = clean(&parts.join(" › "));
                    let label = if preview {
                        truncate_str(&label, body_width - 3, "…")
                    } else {
                        label.into()
                    };
                    let nav = format!("└─ {label}");
                    writeln!(output, "{INDENT}{}", Style::Muted.paint(&nav, color)).unwrap();
                }
                if preview {
                    break;
                }
            }
            if !preview {
                if mode == Mode::Debug {
                    debug_passage(&mut output, passage, i, color);
                }
                complete_body(&mut output, &passage.text, matcher.as_ref());
                continue;
            }
            body(
                &mut output,
                passage,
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

    fn preview_with(
        response: &Response,
        elapsed: Duration,
        width: usize,
        tty: bool,
        root: Option<&Path>,
    ) -> String {
        super::render_with(response, elapsed, width, tty, root, Mode::Preview)
    }

    // A redirected stdout keeps the original plain text preview contract.
    fn render(response: &Response, width: usize, elapsed: Duration) -> String {
        preview_with(response, elapsed, width, false, None)
    }

    fn passage(distance: f64, line: usize, text: &str) -> Passage {
        Passage {
            candidate: Candidate {
                allow_crlf: false,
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
            table_prefix: None,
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
    fn compact_keeps_one_aligned_location_per_file() {
        let mut r = response(vec![passage(0.6, 2, "first"), passage(0.1, 17, "best")]);
        let mut other = passage(0.3, 1, "other");
        other.document_title = None;
        r.results.push(FileResult {
            path: "b.txt".into(),
            distance: 0.3,
            passages: vec![other],
        });
        let output = compact(&r, 80, true, None);
        assert_eq!(
            output,
            " 01  行情与数据  docs/a.md:17\n 02  b.txt       b.txt:1\n"
        );
        let narrow = compact(&r, 16, true, None);
        assert!(narrow.contains(":17"));
        assert!(narrow.lines().all(|line| measure_text_width(line) <= 16));
        assert!(narrow.contains('…'));
        assert_eq!(narrow.lines().count(), 2);
        r.results.clear();
        assert_eq!(compact(&r, 80, true, None), "No semantic matches.\n");
    }

    #[test]
    fn compact_elides_only_the_visible_path_in_a_terminal() {
        let path = "model/candidate/model-2026-10-24-0001/parity/account/README.md";
        let mut hit = passage(0.1, 3, "example");
        hit.document_title = Some("Account parity".into());
        let mut r = response(vec![hit]);
        r.results[0].path = path.into();
        let short = "model/…/parity/account/README.md";
        let plain = compact(&r, 60, true, None);
        assert_eq!(plain, format!(" 01  Account parity  {short}:3\n"));
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let styled = compact(&r, 60, true, Some(root));
        assert!(styled.contains(&format!(
            "\x1b]8;;{}\x1b\\",
            Url::from_file_path(root.join(path)).unwrap()
        )));
        assert!(styled.contains(short));
        assert!(compact(&r, 60, false, None).contains(&format!("{path}:3")));
        assert!(compact(&r, 100, true, None).contains(&format!("{path}:3")));
        for path in [
            path,
            "文档/中文很长的目录名/研究/一个很长的文件名.md",
            "very-long-e\u{301}-name.md",
        ] {
            r.results[0].path = path.into();
            for width in 16..100 {
                let output = compact(&r, width, true, None);
                assert!(
                    measure_text_width(output.trim_end()) <= width,
                    "{width}: {output}"
                );
                assert!(output.ends_with(":3\n"));
                assert!(!output.contains("…\u{301}"));
            }
        }
    }

    #[test]
    fn full_and_debug_keep_source_order_within_each_ranked_passage() {
        let text = "## 排查\n\n1. **确认** [链接](../guide.md)\n\t命令\n  缩进\n最后一行\n";
        let mut best = passage(0.1, 12, text);
        best.candidate.end_line = 18;
        best.candidate.file_hash = "a".repeat(64);
        best.candidate.chunk_hash = "b".repeat(64);
        best.section_paths
            .push(vec!["行情与数据".into(), "恢复".into()]);
        let r = response(vec![passage(0.8, 1, "earlier"), best]);
        let json = serde_json::to_value(&r).unwrap();
        for mode in [Mode::Full, Mode::Debug] {
            let output = render_with(&r, Duration::ZERO, 32, false, None, mode);
            assert!(output.contains("docs/a.md:12-17"));
            assert!(output.contains("└─ 超时排查"));
            assert!(output.contains("└─ 恢复"));
            assert!(output.find(text).unwrap() < output.find("earlier").unwrap());
            assert!(!output.contains('\x1b'));
            for key in [
                "file distance=0.1 passages=2",
                "passage=1 distance=0.1",
                "source=12:1..18:1",
                &format!("bytes=0..{}", text.len()),
                &format!("file_hash={}", "a".repeat(64)),
                &format!("chunk_hash={}", "b".repeat(64)),
            ] {
                assert_eq!(output.contains(key), mode == Mode::Debug);
            }
        }
        assert_eq!(json, serde_json::to_value(&r).unwrap());
    }

    #[test]
    fn complete_text_sanitizes_controls_and_only_colors_terminal_output() {
        let r = response(vec![passage(0.1, 2, "超时排查\x1b[31m\x07\nstart\r\nend")]);
        for mode in [Mode::Full, Mode::Debug] {
            let plain = render_with(&r, Duration::ZERO, 80, true, None, mode);
            assert!(!plain.contains(['\x1b', '\x07', '\r']));
            assert!(plain.contains("start\nend"));
            let tty = render_with(&r, Duration::ZERO, 80, true, Some(Path::new("/repo")), mode);
            assert!(tty.contains("\x1b[33m排查\x1b[0m"));
            assert!(!tty.contains("\x1b[31m"));
            assert!(!tty.contains('\x07'));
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
    fn table_prefix_formats_only_the_terminal_preview() {
        let row = "| 币安截面 | [ADR-188](a.md) |";
        let mut p = passage(0.1, 48, row);
        p.table_prefix = Some("| 研究 | 复现 |\n| --- | --- |\n".into());
        let result = response(vec![p]);
        let output = preview_with(&result, Duration::ZERO, 60, true, None);
        assert!(output.contains("docs/a.md:48"));
        assert!(output.contains("研究     │ 复现"), "{output}");
        assert!(output.contains("币安截面 │ ADR-188"));
        let pipe = render(&result, 60, Duration::ZERO);
        assert!(!pipe.contains("复现"));
        assert!(pipe.contains(row));
    }

    #[test]
    fn terminal_renders_labels_and_matches_without_rendering_untrusted_urls() {
        let mut result = response(vec![passage(
            0.1, 143,
            "- [指南](https://example.invalid/foo) **认证** `FileIO`\n> BASIN 连接成功但读取超时，需排查。",
        )]);
        result.query = "Basin 能连上但读文件超时怎么排查".into();
        let output = preview_with(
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
        let plain = preview_with(&result, Duration::ZERO, 80, true, None);
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("• 指南 认证 FileIO\n     ▏ BASIN"));
        let pipe = render(&result, 80, Duration::ZERO);
        assert!(!pipe.contains('\x1b'));
        assert!(pipe.contains("[指南](https://example.invalid/foo)"));
    }

    #[test]
    fn file_links_encode_reserved_bytes_and_reject_external_paths() {
        let root = Some(Path::new(if cfg!(windows) {
            "C:/repo root"
        } else {
            "/repo root"
        }));
        let path = location(root, "指南/100%?#\x1b.md", 42);
        let prefix = if cfg!(windows) {
            "file:///C:"
        } else {
            "file://"
        };
        assert!(path.contains(&format!(
            "{prefix}/repo%20root/%E6%8C%87%E5%8D%97/100%25%3F%23%1B.md"
        )));
        assert_eq!(path.matches("\x1b]8;;").count(), 2);
        assert!(!location(root, "../outside.md", 1).contains("\x1b]"));
        assert!(!location(root, "/outside.md", 1).contains("\x1b]"));
    }

    #[test]
    fn terminal_formats_headings_code_and_numbered_items_with_a_plain_fallback() {
        let text = "### Steps\n\n1. First\n2. Next\n\n```rs\n  run();\n```";
        let mut result = response(vec![passage(0.1, 1, text)]);
        let formatted = preview_with(&result, Duration::ZERO, 80, true, None);
        assert!(formatted.contains("Steps\n     1. First\n     2. Next\n     │   run();"));
        result.results[0].path = "lib.rs".into();
        let literal = preview_with(&result, Duration::ZERO, 80, true, None);
        assert!(literal.contains("### Steps"));
        result.results[0].path = "empty.md".into();
        result.results[0].passages[0].text = "---".into();
        assert!(preview_with(&result, Duration::ZERO, 80, true, None).contains("---"));
    }

    #[test]
    fn terminal_aligns_mixed_width_tables_and_clips_long_cells() {
        let source = format!(
            "| 状态 | 资料 | 验证 |\n|---|---|---|\n| 待确认 | {} | [HTML](very-long-destination) |\n",
            "hello 数据".repeat(40)
        );
        for width in [46, 80, 120, 160] {
            let result = response(vec![passage(0.1, 7, &source)]);
            let output = preview_with(&result, Duration::ZERO, width, true, None);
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
