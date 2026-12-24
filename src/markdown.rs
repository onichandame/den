use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// Heading context comes only from Markdown syntax, without document conventions.
#[derive(Default)]
pub struct Outline {
    pub title: Option<String>,
    sections: Vec<(Range<usize>, Vec<String>)>,
    tables: Vec<Table>,
}

struct Table {
    range: Range<usize>,
    rows_start: usize,
}

// Extra source used only for short previews. Leave enough lines for a table
// header, separator and several data rows, even in a very long section.
const CONTEXT_BYTES: usize = 4096;

fn context_end(source: &str, start: usize, limit: usize) -> usize {
    let cap = source.floor_char_boundary((start + CONTEXT_BYTES).min(limit));
    source[start..cap]
        .match_indices('\n')
        .nth(5)
        .map_or(cap, |(i, _)| start + i + 1)
}

impl Outline {
    pub fn parse(source: &str) -> Self {
        Self::parse_with(source, Options::empty())
    }

    pub(crate) fn for_preview(source: &str) -> Self {
        Self::parse_with(source, Options::ENABLE_TABLES)
    }

    fn parse_with(source: &str, options: Options) -> Self {
        let mut outline = Self::default();
        let mut stack: Vec<(u8, String)> = Vec::new();
        let mut heading = None;
        let mut text = String::new();
        for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
            match event {
                Event::Start(Tag::Table(_)) => outline.tables.push(Table {
                    rows_start: range.end,
                    range,
                }),
                Event::Start(Tag::TableRow) => {
                    if let Some(table) = outline.tables.last_mut() {
                        table.rows_start = table.rows_start.min(range.start);
                    }
                }
                Event::Start(Tag::Heading { level, .. }) => {
                    heading = Some((range, level as u8));
                    text.clear();
                }
                Event::Text(value) | Event::Code(value) if heading.is_some() => {
                    text.push_str(&value);
                }
                Event::SoftBreak | Event::HardBreak if heading.is_some() => text.push(' '),
                Event::End(TagEnd::Heading(_)) => {
                    if let Some((offset, level)) = heading.take() {
                        let label = text.trim().to_owned();
                        if level == 1 && outline.title.is_none() && !label.is_empty() {
                            outline.title = Some(label.clone());
                        }
                        while stack.last().is_some_and(|(parent, _)| *parent >= level) {
                            stack.pop();
                        }
                        if !label.is_empty() {
                            stack.push((level, label));
                        }
                        outline.sections.push((
                            offset,
                            stack.iter().map(|(_, label)| label.clone()).collect(),
                        ));
                    }
                }
                _ => {}
            }
        }
        outline
    }

    /// Focus a text preview on one section of the best semantic chunk.
    /// Ties (including no literal overlap) keep the first available body.
    pub(crate) fn preview(&self, source: &str, chunk: Range<usize>, query: &str) -> Range<usize> {
        let mut best = None;
        let terms = query.to_lowercase();
        let mut consider = |start: usize, body: usize, end: usize| {
            if body >= end {
                return;
            }
            let trimmed = source[body..end].trim_start();
            if trimmed.is_empty() {
                return;
            }
            let section = source[start..end].to_lowercase();
            let score = terms
                .unicode_words()
                .filter(|word| section.contains(word))
                .map(|word| word.chars().count())
                .sum::<usize>();
            if best.as_ref().is_none_or(|(old, _)| score > *old) {
                best = Some((score, end - trimmed.len()..end));
            }
        };
        let mut start = chunk.start;
        let mut body = start;
        for (heading, _) in &self.sections {
            if heading.start >= chunk.end {
                break;
            }
            if heading.end <= chunk.start {
                continue;
            }
            consider(start, body, heading.start);
            start = heading.start.max(chunk.start);
            body = heading.end;
        }
        consider(start, body, chunk.end);
        let mut focus = if let Some((_, range)) = best {
            range
        } else if body > start {
            // A heading can be a chunk by itself. Never borrow text from a
            // different heading, even when the next heading is a child.
            let end = self
                .sections
                .iter()
                .find(|(h, _)| h.start >= body)
                .map_or(source.len(), |(h, _)| h.start);
            let first = end - source[body..end].trim_start().len();
            if first == end {
                // The breadcrumb already identifies this empty section.
                return start..start;
            }
            first..context_end(source, first, end)
        } else {
            chunk
        };
        if let Some(table) = self.tables.iter().find(|t| t.range.contains(&focus.start)) {
            // A header or delimiter alone is no more useful than a bare heading.
            if focus.start < table.rows_start && table.rows_start < table.range.end {
                if focus.start > table.range.start
                    || table.rows_start - table.range.start > CONTEXT_BYTES
                {
                    focus.start = table.rows_start;
                }
                if focus.end <= table.rows_start {
                    focus.end = context_end(source, table.rows_start, table.range.end);
                }
            }
        }
        focus
    }

    /// Restore the table header and any missing start of the first hit row
    /// for Markdown layout only. Never splice intervening rows into evidence.
    pub(crate) fn table_prefix(&self, source: &str, start: usize) -> Option<String> {
        let table = self
            .tables
            .iter()
            .find(|t| t.rows_start <= start && start < t.range.end)?;
        let header = &source[table.range.start..table.rows_start];
        let partial = source[table.rows_start..start].rsplit('\n').next()?;
        (header.len() + partial.len() <= CONTEXT_BYTES).then(|| format!("{header}{partial}"))
    }

    /// Include the opening context and every heading entered within the excerpt.
    pub fn paths(&self, start: usize, end: usize) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        if let Some((_, path)) = self
            .sections
            .iter()
            .rev()
            .find(|(offset, _)| offset.start <= start)
        {
            if !path.is_empty() {
                paths.push(path.clone());
            }
        }
        for (_, path) in self
            .sections
            .iter()
            .filter(|(offset, _)| offset.start > start && offset.start < end)
        {
            if !path.is_empty() && !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_tracks_real_headings_and_cross_section_excerpts() {
        let source = "# Old **design**\n\n## First\ntext\n```md\n# Fake\n```\n### Deep `code`\nbody\n## Second\nend\n";
        let outline = Outline::parse(source);
        assert_eq!(outline.title.as_deref(), Some("Old design"));
        assert_eq!(
            outline.paths(source.find("body").unwrap(), source.len()),
            vec![
                vec!["Old design", "First", "Deep code"],
                vec!["Old design", "Second"]
            ]
        );
        assert_eq!(
            outline.paths(source.find("text").unwrap(), source.find("###").unwrap()),
            vec![vec!["Old design", "First"]]
        );
    }

    #[test]
    fn setext_skipped_levels_and_unstructured_documents_work() {
        let outline = Outline::parse("Title\n=====\n\n#### Detail\ntext\n");
        assert_eq!(outline.title.as_deref(), Some("Title"));
        assert_eq!(outline.paths(28, 40), vec![vec!["Title", "Detail"]]);
        assert!(Outline::parse("plain text").paths(0, 10).is_empty());
        assert!(Outline::parse("## Section\nbody").title.is_none());
    }

    #[test]
    fn heading_preview_is_bounded_and_never_borrows_another_sections_body() {
        let source = "Title\n=====\n\n小节正文\n\n## Empty\n\n### Child\nchild text\n## End";
        let outline = Outline::parse(source);
        let first = outline.preview(source, 0..11, "Title");
        assert_eq!(source[first].trim(), "小节正文");
        for label in ["## Empty", "## End"] {
            let start = source.find(label).unwrap();
            let focus = outline.preview(source, start..start + label.len(), label);
            assert_eq!(focus, start..start);
            assert_eq!(
                outline.paths(focus.start, focus.end)[0].last().unwrap(),
                &label[3..]
            );
        }
        let source = format!("## Header\n{}", "章".repeat(CONTEXT_BYTES));
        let outline = Outline::parse(&source);
        let focus = outline.preview(&source, 0..9, "Header");
        assert!(!source[focus.clone()].is_empty());
        assert!(focus.len() <= CONTEXT_BYTES);
    }

    #[test]
    fn table_context_comes_from_real_tables_only() {
        let source = "a | b\n--- | ---\nfirst | 1\nsecond | 2\n\nplain | pipe\n\n```\na | b\n--- | ---\ncode | 3\n```\n";
        let outline = Outline::for_preview(source);
        let header = outline.preview(source, 0..15, "b");
        assert!(source[header].contains("first | 1"));
        let second = source.find("second").unwrap();
        let prefix = outline.table_prefix(source, second + 3).unwrap();
        assert_eq!(prefix, "a | b\n--- | ---\nsec");
        for label in ["plain", "code"] {
            assert!(outline
                .table_prefix(source, source.find(label).unwrap())
                .is_none());
        }
    }
}
