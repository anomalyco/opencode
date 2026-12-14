//! Bounded, linear-time HTML DOM walker for the static inline preview.

use rune::TextStyle;

use super::dom_lite::{ElementRef, Html};

use super::style::{
    Inline, apply_inline_tag, apply_style_inline, heading_style, is_html_space, is_skipped_tag,
    parse_inline_style,
};
use super::{Item, Run, RunKind, SpanMark, TableCell, TableRow};

const MAX_DEPTH: usize = 96;
const MAX_VISITED: usize = 32_768;
const MAX_RUNS: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_TABLE_ROWS: usize = 512;
const MAX_TABLE_COLS: usize = 32;
const MAX_LIST_DEPTH: usize = 8;
const MAX_QUOTE_DEPTH: usize = 6;

const BODY: TextStyle = TextStyle::new(14.0, 440.0).lh(22.0);
const CODE_BLOCK: TextStyle = TextStyle::new(12.5, 440.0).mono().lh(19.0);
const TABLE_HEAD: TextStyle = TextStyle::new(13.0, 600.0).lh(19.0);
const TABLE_CELL: TextStyle = TextStyle::new(13.0, 440.0).lh(19.0);
const CAPTION: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);

#[derive(Clone, Copy)]
enum ListKind {
    Unordered,
    Ordered { next: usize },
}

#[derive(Default)]
struct TextBuf {
    text: String,
    marks: Vec<SpanMark>,
    space: bool,
    pending_prefix: Option<String>,
    pre_leading_nl: bool,
}

impl TextBuf {
    fn push_str(&mut self, s: &str, budget: &mut usize) -> Option<()> {
        *budget = budget.saturating_add(s.len());
        if *budget > MAX_OUTPUT_BYTES {
            return None;
        }
        self.text.push_str(s);
        Some(())
    }

    fn push_char(&mut self, c: char, budget: &mut usize) -> Option<()> {
        *budget = budget.saturating_add(c.len_utf8());
        if *budget > MAX_OUTPUT_BYTES {
            return None;
        }
        self.text.push(c);
        Some(())
    }

    fn emit_prefix(&mut self, budget: &mut usize) -> Option<()> {
        if let Some(prefix) = self.pending_prefix.take() {
            self.push_str(&prefix, budget)?;
        }
        Some(())
    }

    fn push_mark(&mut self, start: usize, i: Inline) {
        let end = self.text.len();
        if start < end
            && i.has_visual_mark()
            && let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end))
        {
            self.marks.push(SpanMark::from_inline(start, end, i));
        }
    }

    fn trim_trailing_newlines(&mut self) {
        while self.text.ends_with('\n') {
            self.text.pop();
        }
        let len = u32::try_from(self.text.len()).unwrap_or(u32::MAX);
        self.marks.retain_mut(|m| {
            m.end = m.end.min(len);
            m.start < m.end
        });
    }

    fn newline(&mut self, budget: &mut usize) -> Option<()> {
        self.space = false;
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.push_char('\n', budget)?;
        }
        Some(())
    }

    fn words(&mut self, value: &str, i: Inline, budget: &mut usize) -> Option<()> {
        if i.hidden() || value.is_empty() {
            return Some(());
        }
        if i.pre() {
            let mut slice = value;
            if self.pre_leading_nl {
                self.pre_leading_nl = false;
                if let Some(rest) = slice.strip_prefix("\r\n") {
                    slice = rest;
                } else if let Some(rest) = slice.strip_prefix('\n') {
                    slice = rest;
                }
            }
            if slice.is_empty() {
                return Some(());
            }
            self.emit_prefix(budget)?;
            let start = self.text.len();
            let mut chars = slice.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\r' {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    self.push_char('\n', budget)?;
                } else {
                    self.push_char(c, budget)?;
                }
            }
            self.push_mark(start, i);
            return Some(());
        }
        let mut iter = value.chars().peekable();
        while iter.peek().is_some_and(|c| is_html_space(*c)) {
            self.space = true;
            iter.next();
        }
        if iter.peek().is_none() {
            return Some(());
        }
        self.emit_prefix(budget)?;
        if self.space && !self.text.is_empty() && !self.text.ends_with('\n') {
            self.push_char(' ', budget)?;
        }
        self.space = false;
        let start = self.text.len();
        for c in iter {
            if is_html_space(c) {
                self.space = true;
                continue;
            }
            if self.space && !self.text.is_empty() && !self.text.ends_with('\n') {
                self.push_char(' ', budget)?;
            }
            self.space = false;
            self.push_char(c, budget)?;
        }
        self.push_mark(start, i);
        Some(())
    }
}

struct Flow {
    runs: Vec<Run>,
    marks: Vec<SpanMark>,
    items: Vec<Item>,
    buf: TextBuf,
    font: TextStyle,
    kind: RunKind,
    gap: f32,
    visited: usize,
    output_bytes: usize,
    list_stack: Vec<ListKind>,
    quote_depth: u8,
    extra_indent: f32,
    tables: usize,
}

pub(super) type ParsedDocument = (Box<[Run]>, Box<[SpanMark]>, Box<[Item]>);

pub(super) fn parse_document(source: &str) -> Option<ParsedDocument> {
    let dom = Html::parse_document(source);
    let body = find_body(dom.root_element());
    let mut flow = Flow {
        runs: Vec::new(),
        marks: Vec::new(),
        items: Vec::new(),
        buf: TextBuf::default(),
        font: BODY,
        kind: RunKind::Normal,
        gap: 0.0,
        visited: 0,
        output_bytes: 0,
        list_stack: Vec::new(),
        quote_depth: 0,
        extra_indent: 0.0,
        tables: 0,
    };
    flow.visit(body, Inline::default(), 0)?;
    flow.flush()?;
    Some((
        flow.runs.into_boxed_slice(),
        flow.marks.into_boxed_slice(),
        flow.items.into_boxed_slice(),
    ))
}

fn find_body<'a>(root: ElementRef<'a>) -> ElementRef<'a> {
    if root.value().name().eq_ignore_ascii_case("body") {
        return root;
    }
    for child in root.children() {
        if let Some(el) = ElementRef::wrap(child) {
            if el.value().name().eq_ignore_ascii_case("body") {
                return el;
            }
            for grand in el.children() {
                if let Some(gel) = ElementRef::wrap(grand)
                    && gel.value().name().eq_ignore_ascii_case("body")
                {
                    return gel;
                }
            }
        }
    }
    root
}

fn next_list_marker(stack: &mut [ListKind], li_value: Option<&str>) -> String {
    match stack.last_mut() {
        Some(ListKind::Ordered { next }) => {
            let n = li_value
                .and_then(|s| s.trim().parse::<i64>().ok())
                .map(|n| n.clamp(1, 9999) as usize)
                .unwrap_or(*next);
            *next = n.saturating_add(1);
            format!("{n}. ")
        }
        Some(ListKind::Unordered) | None => match stack.len() {
            0 | 1 => "• ".to_owned(),
            2 => "◦ ".to_owned(),
            _ => "▪ ".to_owned(),
        },
    }
}

impl Flow {
    fn current_indent(&self) -> f32 {
        (self.list_stack.len().min(MAX_LIST_DEPTH) as f32) * 16.0 + self.extra_indent
    }

    fn effective_kind(&self) -> RunKind {
        if self.kind == RunKind::CodeBlock {
            RunKind::CodeBlock
        } else if self.quote_depth > 0 {
            RunKind::Quote { depth: self.quote_depth }
        } else {
            self.kind
        }
    }

    fn flush(&mut self) -> Option<()> {
        if self.kind == RunKind::CodeBlock {
            self.buf.trim_trailing_newlines();
        }
        if !self.buf.text.is_empty() {
            if self.runs.len() >= MAX_RUNS {
                return None;
            }
            let idx = self.runs.len();
            let top = if self.items.is_empty() { 0.0 } else { self.gap };
            let mark_start = u32::try_from(self.marks.len()).ok()?;
            let mark_len = u32::try_from(self.buf.marks.len()).ok()?;
            self.marks.append(&mut self.buf.marks);
            self.runs.push(Run {
                words: std::mem::take(&mut self.buf.text).into_boxed_str(),
                mark_start,
                mark_len,
                top,
                font: self.font,
                indent: self.current_indent(),
                kind: self.effective_kind(),
            });
            self.items.push(Item::Run(idx));
            self.gap = 0.0;
        }
        self.buf.marks.clear();
        self.buf.space = false;
        Some(())
    }

    fn visit(&mut self, e: ElementRef<'_>, mut i: Inline, depth: usize) -> Option<()> {
        self.visited += 1;
        if depth > MAX_DEPTH || self.visited > MAX_VISITED || self.runs.len() > MAX_RUNS {
            return None;
        }
        let v = e.value();
        let tag = v.name();
        if v.attr("hidden").is_some() || is_skipped_tag(tag) {
            return Some(());
        }
        let hints = parse_inline_style(v.attr("style"));
        if hints.display_none {
            return Some(());
        }
        i = apply_style_inline(i, &hints);

        if tag == "hr" {
            if !i.hidden() {
                self.flush()?;
                let top = if self.items.is_empty() {
                    0.0
                } else {
                    self.gap.max(hints.margin_top.unwrap_or(12.0))
                };
                self.items.push(Item::Rule { top, indent: self.current_indent() });
                self.gap = hints.margin_bottom.unwrap_or(12.0);
            }
            return Some(());
        }
        if tag == "table" {
            self.flush()?;
            self.gap = self.gap.max(hints.margin_top.unwrap_or(12.0));
            self.collect_table(e, i, depth)?;
            self.gap = self.gap.max(hints.margin_bottom.unwrap_or(12.0));
            return Some(());
        }

        let (mut top, mut bottom, mut block, mut is_list, mut is_quote, mut indent_delta) =
            (0.0_f32, 0.0_f32, hints.display_block, false, false, 0.0_f32);
        match tag {
            "html" | "body" | "div" | "section" | "article" | "main" | "header" | "footer"
            | "nav" | "aside" | "address" | "figure" | "figcaption" | "hgroup" | "search"
            | "details" | "dialog" | "center" | "thead" | "tbody" | "tfoot" | "tr" | "caption" => {
                block = true;
            }
            "p" | "pre" => (top, bottom, block) = (10.0, 10.0, true),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let (_, t, b, _) = heading_style(tag);
                (top, bottom, block) = (t, b, true);
            }
            "blockquote" => (top, bottom, block, is_quote) = (10.0, 10.0, true, true),
            "ul" | "ol" | "menu" => {
                let m = if self.list_stack.is_empty() { 8.0 } else { 2.0 };
                (top, bottom, block, is_list) = (m, m, true, true);
            }
            "li" => (top, bottom, block) = (3.0, 3.0, true),
            "dl" => (top, bottom, block) = (8.0, 8.0, true),
            "dt" => (top, bottom, block) = (8.0, 2.0, true),
            "dd" => (top, bottom, block, indent_delta) = (2.0, 6.0, true, 16.0),
            "summary" => (top, bottom, block) = (8.0, 4.0, true),
            _ => {}
        }
        if block {
            top = hints.margin_top.unwrap_or(top);
            bottom = hints.margin_bottom.unwrap_or(bottom);
        }

        let prev = (self.font, self.kind, self.buf.pre_leading_nl);
        let prev_prefix = (tag == "li").then(|| self.buf.pending_prefix.take()).flatten();
        if block {
            self.flush()?;
            self.gap = self.gap.max(top);
        }
        let pushed_list = is_list && self.list_stack.len() < MAX_LIST_DEPTH;
        if pushed_list {
            let kind = if tag == "ol" {
                let start = v
                    .attr("start")
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .map(|n| n.clamp(1, 9999) as usize)
                    .unwrap_or(1);
                ListKind::Ordered { next: start }
            } else {
                ListKind::Unordered
            };
            self.list_stack.push(kind);
        }
        if tag == "li" {
            self.buf.pending_prefix = Some(next_list_marker(&mut self.list_stack, v.attr("value")));
        }
        let pushed_quote = is_quote && usize::from(self.quote_depth) < MAX_QUOTE_DEPTH;
        if pushed_quote {
            self.quote_depth += 1;
        }
        self.extra_indent += indent_delta;

        i = apply_inline_tag(i, tag, v.attr("href").is_some());
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let (font, _, _, kind) = heading_style(tag);
                self.font = font;
                self.kind = kind;
            }
            "pre" => {
                i.set_pre(true);
                self.font = CODE_BLOCK;
                self.kind = RunKind::CodeBlock;
                self.buf.pre_leading_nl = true;
            }
            "figcaption" => self.kind = RunKind::Muted,
            "br" if !i.hidden() => {
                self.buf.space = false;
                self.buf.pre_leading_nl = false;
                self.buf.emit_prefix(&mut self.output_bytes)?;
                self.buf.push_char('\n', &mut self.output_bytes)?;
            }
            _ => {}
        }

        for child in e.children() {
            if let Some(el) = ElementRef::wrap(child) {
                self.visit(el, i, depth + 1)?;
            } else if let Some(t) = child.value().as_text() {
                self.buf.words(t, i, &mut self.output_bytes)?;
            }
        }

        if block {
            self.flush()?;
            self.gap = self.gap.max(bottom);
            (self.font, self.kind, self.buf.pre_leading_nl) = prev;
        }
        if pushed_list {
            self.list_stack.pop();
        }
        if tag == "li" {
            self.buf.pending_prefix = prev_prefix;
        }
        if pushed_quote {
            self.quote_depth -= 1;
        }
        self.extra_indent -= indent_delta;
        Some(())
    }

    fn collect_table(&mut self, table: ElementRef<'_>, i: Inline, depth: usize) -> Option<()> {
        let mut rows = Vec::new();
        let mut col_chars = Vec::new();

        for child in table.children() {
            let Some(el) = ElementRef::wrap(child) else { continue };
            self.visited += 1;
            if self.visited > MAX_VISITED {
                return None;
            }
            let v = el.value();
            let tag = v.name();
            if v.attr("hidden").is_some() || is_skipped_tag(tag) {
                continue;
            }
            let hints = parse_inline_style(v.attr("style"));
            if hints.display_none {
                continue;
            }
            let ci = apply_style_inline(i, &hints);
            match tag {
                "caption" => {
                    let prev = (self.font, self.kind);
                    (self.font, self.kind) = (CAPTION, RunKind::Muted);
                    for c in el.children() {
                        if let Some(cel) = ElementRef::wrap(c) {
                            self.visit(cel, ci, depth + 1)?;
                        } else if let Some(t) = c.value().as_text() {
                            self.buf.words(t, ci, &mut self.output_bytes)?;
                        }
                    }
                    self.flush()?;
                    (self.font, self.kind) = prev;
                    self.gap = self.gap.max(6.0);
                }
                "thead" | "tbody" | "tfoot" => {
                    let in_thead = tag == "thead";
                    for row_node in el.children() {
                        let Some(row_el) = ElementRef::wrap(row_node) else { continue };
                        if row_el.value().name() == "tr" {
                            if rows.len() >= MAX_TABLE_ROWS {
                                return None;
                            }
                            self.collect_table_row(
                                row_el,
                                ci,
                                in_thead,
                                depth + 2,
                                &mut rows,
                                &mut col_chars,
                            )?;
                        }
                    }
                }
                "tr" => {
                    if rows.len() >= MAX_TABLE_ROWS {
                        return None;
                    }
                    self.collect_table_row(el, ci, false, depth + 1, &mut rows, &mut col_chars)?;
                }
                _ => {}
            }
        }

        if col_chars.is_empty() || !rows.iter().any(|r| r.cells.iter().any(|c| c.run.is_some())) {
            return Some(());
        }
        let col_weights: Box<[f32]> = col_chars
            .into_iter()
            .map(|c| c.clamp(6, 36) as f32)
            .collect();
        let top = if self.items.is_empty() { 0.0 } else { self.gap };
        let id = self.tables;
        self.tables += 1;
        self.items.push(Item::Table {
            id,
            top,
            indent: self.current_indent(),
            col_weights,
            rows: rows.into_boxed_slice(),
        });
        self.gap = 0.0;
        Some(())
    }

    fn collect_table_row(
        &mut self,
        row_el: ElementRef<'_>,
        i: Inline,
        in_thead: bool,
        depth: usize,
        rows: &mut Vec<TableRow>,
        col_chars: &mut Vec<usize>,
    ) -> Option<()> {
        self.visited += 1;
        if depth > MAX_DEPTH || self.visited > MAX_VISITED {
            return None;
        }
        let rv = row_el.value();
        if rv.attr("hidden").is_some() {
            return Some(());
        }
        let rhints = parse_inline_style(rv.attr("style"));
        if rhints.display_none {
            return Some(());
        }
        let row_inline = apply_style_inline(i, &rhints);

        let mut cells = Vec::new();
        let mut col_idx = 0usize;
        let mut all_th = true;
        for cell_node in row_el.children() {
            let Some(cell_el) = ElementRef::wrap(cell_node) else { continue };
            let cv = cell_el.value();
            let ctag = cv.name();
            if ctag != "td" && ctag != "th" {
                continue;
            }
            self.visited += 1;
            if self.visited > MAX_VISITED || col_idx >= MAX_TABLE_COLS {
                return None;
            }
            if cv.attr("hidden").is_some() {
                continue;
            }
            let chints = parse_inline_style(cv.attr("style"));
            if chints.display_none {
                continue;
            }
            let span = cv
                .attr("colspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_TABLE_COLS - col_idx);
            let is_th = ctag == "th";
            all_th &= is_th;

            let mut ci = apply_style_inline(row_inline, &chints);
            if is_th {
                ci.set_bold(true);
            }
            let mut buf = TextBuf::default();
            let mut lists = Vec::new();
            self.collect_cell(cell_el, ci, depth + 1, &mut buf, &mut lists)?;
            buf.trim_trailing_newlines();

            if col_chars.len() < col_idx + span {
                col_chars.resize(col_idx + span, 0);
            }
            let run = if buf.text.is_empty() {
                None
            } else {
                if self.runs.len() >= MAX_RUNS {
                    return None;
                }
                let per_col = (buf.text.chars().count() / span).max(1);
                for w in &mut col_chars[col_idx..col_idx + span] {
                    *w = (*w).max(per_col);
                }
                let idx = self.runs.len();
                let mark_start = u32::try_from(self.marks.len()).ok()?;
                let mark_len = u32::try_from(buf.marks.len()).ok()?;
                self.marks.append(&mut buf.marks);
                self.runs.push(Run {
                    words: buf.text.into_boxed_str(),
                    mark_start,
                    mark_len,
                    top: 0.0,
                    font: if is_th || in_thead { TABLE_HEAD } else { TABLE_CELL },
                    indent: 0.0,
                    kind: RunKind::TableCell,
                });
                Some(idx)
            };
            cells.push(TableCell { run, span, header: is_th || in_thead });
            col_idx += span;
        }
        if !cells.is_empty() {
            rows.push(TableRow {
                header: in_thead || all_th,
                cells: cells.into_boxed_slice(),
            });
        }
        Some(())
    }

    fn collect_cell(
        &mut self,
        parent: ElementRef<'_>,
        i: Inline,
        depth: usize,
        buf: &mut TextBuf,
        lists: &mut Vec<ListKind>,
    ) -> Option<()> {
        if depth > MAX_DEPTH || self.visited > MAX_VISITED {
            return None;
        }
        for child in parent.children() {
            if let Some(el) = ElementRef::wrap(child) {
                self.visited += 1;
                if self.visited > MAX_VISITED {
                    return None;
                }
                let v = el.value();
                let tag = v.name();
                if v.attr("hidden").is_some() || is_skipped_tag(tag) {
                    continue;
                }
                let hints = parse_inline_style(v.attr("style"));
                if hints.display_none {
                    continue;
                }
                let mut ci =
                    apply_inline_tag(apply_style_inline(i, &hints), tag, v.attr("href").is_some());
                if matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    ci.set_bold(true);
                } else if tag == "pre" {
                    ci.set_mono(true);
                }
                let is_block = hints.display_block
                    || matches!(
                        tag,
                        "div" | "p" | "pre" | "blockquote" | "ul" | "ol" | "li" | "section"
                            | "article" | "tr" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5"
                            | "h6"
                    );
                if is_block {
                    buf.newline(&mut self.output_bytes)?;
                }
                let pushed_list = matches!(tag, "ul" | "ol" | "menu") && lists.len() < MAX_LIST_DEPTH;
                if pushed_list {
                    lists.push(if tag == "ol" {
                        ListKind::Ordered { next: 1 }
                    } else {
                        ListKind::Unordered
                    });
                }
                let prev_prefix = (tag == "li").then(|| buf.pending_prefix.take()).flatten();
                if tag == "li" {
                    buf.pending_prefix = Some(next_list_marker(lists, v.attr("value")));
                }
                if tag == "br" && !ci.hidden() {
                    buf.newline(&mut self.output_bytes)?;
                }
                self.collect_cell(el, ci, depth + 1, buf, lists)?;
                if is_block {
                    buf.newline(&mut self.output_bytes)?;
                } else if matches!(tag, "td" | "th") {
                    buf.space = true;
                }
                if pushed_list {
                    lists.pop();
                }
                if tag == "li" {
                    buf.pending_prefix = prev_prefix;
                }
            } else if let Some(t) = child.value().as_text() {
                buf.words(t, i, &mut self.output_bytes)?;
            }
        }
        Some(())
    }
}
