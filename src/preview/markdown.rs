//! Render only visible Markdown content. Keep escape sequences out of the
//! layout pass, including any URLs and HTML supplied by the document.
use super::{Line, Style};
use console::{measure_text_width, truncate_str};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

pub(super) fn lines(source: &str, width: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut line = Line::default();
    let finish = |line: &mut Line, lines: &mut Vec<Line>| {
        if !line.text.trim().is_empty() {
            lines.push(std::mem::take(line));
        }
    };
    let mut styles = Vec::new();
    let mut lists = Vec::new();
    let mut quotes = 0usize;
    let mut code = false;
    let mut table = Vec::new();
    for event in Parser::new_ext(source, Options::ENABLE_TABLES) {
        let style = styles.last().copied().unwrap_or_default();
        match event {
            Event::Start(Tag::Strong | Tag::Heading { .. }) => styles.push(Style::Bold),
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) => styles.push(Style::Link),
            Event::End(
                end @ (TagEnd::Strong
                | TagEnd::Heading(_)
                | TagEnd::TableHead
                | TagEnd::Link
                | TagEnd::Image),
            ) => {
                styles.pop();
                if matches!(end, TagEnd::TableHead | TagEnd::Heading(_)) {
                    finish(&mut line, &mut lines);
                }
            }
            Event::Start(Tag::BlockQuote(_)) => quotes += 1,
            Event::End(TagEnd::BlockQuote(_)) => quotes -= 1,
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                finish(&mut line, &mut lines);
                if let Some(Some(index)) = lists.last_mut() {
                    line.push(&format!("{index}. "), Style::Muted);
                    *index += 1;
                } else {
                    line.push("• ", Style::Muted);
                }
            }
            Event::Start(Tag::TableHead) => {
                styles.push(Style::Bold);
                table.push(Vec::new());
            }
            Event::Start(Tag::TableRow) => table.push(Vec::new()),
            Event::End(TagEnd::TableCell) => {
                if let Some(row) = table.last_mut() {
                    row.push(std::mem::take(&mut line));
                }
            }
            Event::End(TagEnd::Table) => {
                lines.extend(format_table(std::mem::take(&mut table), width));
            }
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Text(text) if code => {
                for row in text.lines().filter(|s| !s.trim().is_empty()) {
                    line.push("│ ", Style::Muted);
                    line.push(row, Style::Code);
                    finish(&mut line, &mut lines);
                }
            }
            Event::Code(text) => line.push(&text, Style::Code),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                if quotes > 0 && line.text.is_empty() {
                    line.push("▏ ", Style::Muted);
                }
                line.push(&text, style);
            }
            Event::HardBreak
            | Event::SoftBreak
            | Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableRow) => {
                finish(&mut line, &mut lines)
            }
            _ => {}
        }
    }
    finish(&mut line, &mut lines);
    lines
}

// Short columns keep their natural width. Cap wide columns equally. When
// even four cells of text per column won't fit, use normal line wrapping.
fn format_table(table: Vec<Vec<Line>>, width: usize) -> Vec<Line> {
    let columns = table.iter().map(Vec::len).max().unwrap_or_default();
    let mut widths = vec![0; columns];
    for row in &table {
        for (cell, max) in row.iter().zip(&mut widths) {
            *max = (*max).max(measure_text_width(&cell.text));
        }
    }
    let separators = 3 * columns.saturating_sub(1);
    let cap = (4..=width)
        .rev()
        .find(|cap| separators + widths.iter().map(|w| w.min(cap)).sum::<usize>() <= width);
    table
        .into_iter()
        .map(|row| {
            let mut line = Line::default();
            for (i, cell) in row.into_iter().enumerate() {
                let available = widths[i].min(cap.unwrap_or(widths[i]));
                let clipped = measure_text_width(&cell.text) > available;
                let value = truncate_str(&cell.text, available - usize::from(clipped), "");
                line.text.push_str(&value);
                line.styles.extend_from_slice(&cell.styles[..value.len()]);
                if clipped {
                    line.push("…", Style::Muted);
                }
                if i + 1 < columns {
                    if cap.is_some() {
                        let padding = available - measure_text_width(&value) - usize::from(clipped);
                        line.push(&" ".repeat(padding), Style::Plain);
                    }
                    line.push(" │ ", Style::Muted);
                }
            }
            line
        })
        .collect()
}
