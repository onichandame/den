use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// Heading context comes only from Markdown syntax, without document conventions.
#[derive(Default)]
pub struct Outline {
    pub title: Option<String>,
    sections: Vec<(Range<usize>, Vec<String>)>,
}

impl Outline {
    pub fn parse(source: &str) -> Self {
        let mut outline = Self::default();
        let mut stack: Vec<(u8, String)> = Vec::new();
        let mut heading = None;
        let mut text = String::new();
        for (event, range) in Parser::new(source).into_offset_iter() {
            match event {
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
        best.map_or(chunk, |(_, range)| range)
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
}
