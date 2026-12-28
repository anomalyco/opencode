use rune_markdown::{Event, Options, Parser, Tag, TagEnd};

pub enum MarkdownPart<'a> {
    Text { source: &'a str, offset: usize },
    Task { checked: bool },
    EndTask,
}

pub fn markdown_parts(src: &str) -> Vec<MarkdownPart<'_>> {
    if !src.contains('[') {
        return Vec::new();
    }
    let options =
        Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut parts = Vec::new();
    let mut items = Vec::new();
    let mut depth = 0;
    let mut quotes = 0;
    let mut cursor = 0;
    let text = |parts: &mut Vec<_>, start: usize, end: usize| {
        let source = src[start..end].trim_end();
        if !source.is_empty() {
            parts.push(MarkdownPart::Text {
                source,
                offset: start,
            });
        }
    };
    let parser = Parser::new_ext_with_max_block_depth(src, options, 1024);
    if !parser.reference_definitions().is_empty() {
        return Vec::new();
    }
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::BlockQuote(_)) => quotes += 1,
            Event::End(TagEnd::BlockQuote(_)) => quotes -= 1,
            Event::Start(Tag::Item) => items.push(range.start),
            Event::TaskListMarker(checked) if quotes == 0 && items.len() == depth + 1 => {
                text(&mut parts, cursor, items[depth]);
                parts.push(MarkdownPart::Task { checked });
                depth += 1;
                cursor = range.end;
                while matches!(src.as_bytes().get(cursor), Some(b' ' | b'\t')) {
                    cursor += 1;
                }
            }
            Event::End(TagEnd::Item) => {
                if depth == items.len() && depth > 0 {
                    text(&mut parts, cursor, range.end);
                    parts.push(MarkdownPart::EndTask);
                    cursor = range.end;
                    depth -= 1;
                }
                items.pop();
            }
            _ => {}
        }
    }
    if !parts.is_empty() {
        text(&mut parts, cursor, src.len());
    }
    parts
}
