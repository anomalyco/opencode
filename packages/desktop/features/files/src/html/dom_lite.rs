//! Bounded, zero-dependency HTML tokenizer and lightweight DOM arena for `wasm32`.
//!
//! Replaces `scraper` (`html5ever` + `selectors` + `cssparser` + `phf`) on `wasm32` for the
//! inert static HTML preview (`parse.rs`), keeping headings, inline styles, lists, quotes,
//! code blocks, entities, and tables intact with linear-time parsing and strict node/depth caps.

const MAX_NODES: usize = 65_536;
const MAX_STACK: usize = 128;
const MAX_ATTRS: usize = 16;

static EMPTY_ELEMENT: ElementData = ElementData {
    name: String::new(),
    attrs: Vec::new(),
};

pub(super) struct Html {
    nodes: Vec<Node>,
}

struct Node {
    data: NodeData,
    children: Vec<usize>,
}

pub(super) enum NodeData {
    Element(ElementData),
    Text(String),
}

impl NodeData {
    pub(super) fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text.as_str()),
            Self::Element(_) => None,
        }
    }
}

pub(super) struct ElementData {
    name: String,
    attrs: Vec<(&'static str, String)>,
}

impl ElementData {
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Copy)]
pub(super) struct NodeRef<'a> {
    doc: &'a Html,
    id: usize,
}

impl<'a> NodeRef<'a> {
    pub(super) fn value(&self) -> &'a NodeData {
        &self.doc.nodes[self.id].data
    }
}

#[derive(Clone, Copy)]
pub(super) struct ElementRef<'a> {
    doc: &'a Html,
    id: usize,
}

impl<'a> ElementRef<'a> {
    pub(super) fn wrap(node: NodeRef<'a>) -> Option<Self> {
        matches!(node.doc.nodes[node.id].data, NodeData::Element(_)).then_some(Self {
            doc: node.doc,
            id: node.id,
        })
    }

    pub(super) fn value(&self) -> &'a ElementData {
        match &self.doc.nodes[self.id].data {
            NodeData::Element(el) => el,
            NodeData::Text(_) => &EMPTY_ELEMENT,
        }
    }

    pub(super) fn children(&self) -> impl Iterator<Item = NodeRef<'a>> + 'a {
        let doc = self.doc;
        doc.nodes[self.id]
            .children
            .iter()
            .map(move |&id| NodeRef { doc, id })
    }
}

impl Html {
    pub(super) fn parse_document(source: &str) -> Self {
        let mut nodes = Vec::with_capacity(64);
        nodes.push(Node {
            data: NodeData::Element(ElementData {
                name: "html".to_owned(),
                attrs: Vec::new(),
            }),
            children: Vec::new(),
        });
        let mut stack = vec![0usize];
        let bytes = source.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            if bytes[i] != b'<' {
                let end = bytes[i..]
                    .iter()
                    .position(|&b| b == b'<')
                    .map_or(len, |off| i + off);
                push_text(&mut nodes, &stack, &decode_entities(&source[i..end]));
                i = end;
                continue;
            }

            // HTML comment: `<!-- ... -->` (including short `<!-->` / `<!--->`).
            if bytes[i..].starts_with(b"<!--") {
                let rest = &bytes[i + 4..];
                if rest.starts_with(b">") {
                    i += 5;
                } else if rest.starts_with(b"->") {
                    i += 6;
                } else if let Some(off) = find_bytes(rest, b"-->") {
                    i = i + 4 + off + 3;
                } else {
                    i = len;
                }
                continue;
            }

            // CDATA section: `<![CDATA[ ... ]]>`.
            if bytes
                .get(i..i + 9)
                .is_some_and(|h| h.eq_ignore_ascii_case(b"<![CDATA["))
            {
                let content_start = i + 9;
                if let Some(off) = find_bytes(&bytes[content_start..], b"]]>") {
                    push_text(
                        &mut nodes,
                        &stack,
                        &source[content_start..content_start + off],
                    );
                    i = content_start + off + 3;
                } else {
                    i = len;
                }
                continue;
            }

            // Doctype, processing instruction, or bogus declaration (`<!...>` / `<?...>`).
            if bytes.get(i + 1).is_some_and(|&b| b == b'!' || b == b'?') {
                i = bytes[i + 2..]
                    .iter()
                    .position(|&b| b == b'>')
                    .map_or(len, |off| i + 2 + off + 1);
                continue;
            }

            // Closing tag: `</tag ...>`.
            if bytes.get(i + 1) == Some(&b'/') {
                let name_start = i + 2;
                if bytes.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
                    let mut name_end = name_start + 1;
                    while bytes.get(name_end).is_some_and(is_tag_name_char) {
                        name_end += 1;
                    }
                    let tag = source[name_start..name_end].to_ascii_lowercase();
                    i = bytes[name_end..]
                        .iter()
                        .position(|&b| b == b'>')
                        .map_or(len, |off| name_end + off + 1);
                    close_matching(&nodes, &mut stack, &tag);
                } else {
                    i = bytes[i + 2..]
                        .iter()
                        .position(|&b| b == b'>')
                        .map_or(len, |off| i + 2 + off + 1);
                }
                continue;
            }

            // Opening tag: `<tag attr="val" ...>` or `<tag ... />`.
            if bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
                let name_start = i + 1;
                let mut name_end = name_start + 1;
                while bytes.get(name_end).is_some_and(is_tag_name_char) {
                    name_end += 1;
                }
                let tag = source[name_start..name_end].to_ascii_lowercase();
                let (attrs, self_closing, next_i) = parse_tag_attrs(source, name_end);
                i = next_i;

                if is_raw_text_tag(&tag) {
                    // HTML5 never treats raw-text elements (`script`, `style`, etc.) as
                    // self-closing in HTML context; always scan to the matching end tag.
                    i = find_raw_text_end(bytes, i, &tag);
                    continue;
                }

                implicit_close(&nodes, &mut stack, &tag);

                if nodes.len() < MAX_NODES {
                    let parent = *stack.last().unwrap_or(&0);
                    let id = nodes.len();
                    let is_void = self_closing || is_void_tag(&tag);
                    nodes.push(Node {
                        data: NodeData::Element(ElementData { name: tag, attrs }),
                        children: Vec::new(),
                    });
                    nodes[parent].children.push(id);
                    if !is_void && stack.len() < MAX_STACK {
                        stack.push(id);
                    }
                }
                continue;
            }

            // Stray `<` in text (e.g. `a < b`).
            push_text(&mut nodes, &stack, "<");
            i += 1;
        }

        Self { nodes }
    }

    pub(super) fn root_element(&self) -> ElementRef<'_> {
        ElementRef { doc: self, id: 0 }
    }
}

fn push_text(nodes: &mut Vec<Node>, stack: &[usize], text: &str) {
    if text.is_empty() {
        return;
    }
    let parent = *stack.last().unwrap_or(&0);
    if let Some(&last_child) = nodes[parent].children.last()
        && let NodeData::Text(existing) = &mut nodes[last_child].data
    {
        existing.push_str(text);
        return;
    }
    if nodes.len() >= MAX_NODES {
        return;
    }
    let id = nodes.len();
    nodes.push(Node {
        data: NodeData::Text(text.to_owned()),
        children: Vec::new(),
    });
    nodes[parent].children.push(id);
}

fn is_tag_name_char(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b':')
}

fn kept_attr_name(raw: &str) -> Option<&'static str> {
    if raw.eq_ignore_ascii_case("hidden") {
        Some("hidden")
    } else if raw.eq_ignore_ascii_case("style") {
        Some("style")
    } else if raw.eq_ignore_ascii_case("href") {
        Some("href")
    } else if raw.eq_ignore_ascii_case("start") {
        Some("start")
    } else if raw.eq_ignore_ascii_case("value") {
        Some("value")
    } else if raw.eq_ignore_ascii_case("colspan") {
        Some("colspan")
    } else {
        None
    }
}

fn parse_tag_attrs(source: &str, start: usize) -> (Vec<(&'static str, String)>, bool, usize) {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut p = start;
    let mut attrs: Vec<(&'static str, String)> = Vec::new();
    let mut self_closing = false;

    while p < len {
        while p < len && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= len {
            break;
        }
        if bytes[p] == b'>' {
            p += 1;
            break;
        }
        if bytes[p] == b'/' {
            if bytes.get(p + 1) == Some(&b'>') {
                self_closing = true;
                p += 2;
                break;
            }
            p += 1;
            continue;
        }
        let attr_start = p;
        while p < len && !bytes[p].is_ascii_whitespace() && !matches!(bytes[p], b'=' | b'>' | b'/')
        {
            p += 1;
        }
        if p == attr_start {
            p += 1;
            continue;
        }
        let attr_name = &source[attr_start..p];
        while p < len && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        let raw_val = if bytes.get(p) == Some(&b'=') {
            p += 1;
            while p < len && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if let Some(&q) = bytes.get(p)
                && (q == b'"' || q == b'\'')
            {
                p += 1;
                let val_start = p;
                let val_end = bytes[p..]
                    .iter()
                    .position(|&b| b == q)
                    .map_or(len, |off| p + off);
                let val = &source[val_start..val_end];
                p = if val_end < len { val_end + 1 } else { len };
                val
            } else {
                let val_start = p;
                while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' {
                    p += 1;
                }
                &source[val_start..p]
            }
        } else {
            ""
        };
        if attrs.len() < MAX_ATTRS
            && let Some(key) = kept_attr_name(attr_name)
            && !attrs.iter().any(|(k, _)| *k == key)
        {
            attrs.push((key, decode_entities(raw_val)));
        }
    }
    (attrs, self_closing, p)
}

fn elem_name(nodes: &[Node], id: usize) -> &str {
    match &nodes[id].data {
        NodeData::Element(el) => &el.name,
        NodeData::Text(_) => "",
    }
}

fn close_matching(nodes: &[Node], stack: &mut Vec<usize>, tag: &str) {
    for idx in (1..stack.len()).rev() {
        if elem_name(nodes, stack[idx]) == tag {
            stack.truncate(idx);
            return;
        }
    }
}

fn close_open_in_scope(nodes: &[Node], stack: &mut Vec<usize>, targets: &[&str], scope: &[&str]) {
    let mut best = None;
    for idx in (1..stack.len()).rev() {
        let name = elem_name(nodes, stack[idx]);
        if targets.contains(&name) {
            best = Some(idx);
        }
        if scope.contains(&name) {
            break;
        }
    }
    if let Some(idx) = best {
        stack.truncate(idx);
    }
}

fn is_head_tag(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "head"
            | "base"
            | "basefont"
            | "bgsound"
            | "link"
            | "meta"
            | "noframes"
            | "noscript"
            | "script"
            | "style"
            | "template"
            | "title"
    )
}

fn implicit_close(nodes: &[Node], stack: &mut Vec<usize>, tag: &str) {
    if tag == "body" || !is_head_tag(tag) {
        close_open_in_scope(nodes, stack, &["head"], &["html"]);
    }
    if is_p_closing_tag(tag) {
        close_open_in_scope(
            nodes,
            stack,
            &["p"],
            &[
                "table",
                "td",
                "th",
                "caption",
                "ul",
                "ol",
                "li",
                "blockquote",
                "div",
                "section",
                "article",
                "main",
                "body",
                "html",
            ],
        );
    }
    match tag {
        "li" => close_open_in_scope(
            nodes,
            stack,
            &["li"],
            &["ul", "ol", "menu", "table", "body"],
        ),
        "dt" | "dd" => close_open_in_scope(nodes, stack, &["dt", "dd"], &["dl", "table", "body"]),
        "td" | "th" => {
            close_open_in_scope(
                nodes,
                stack,
                &["td", "th"],
                &["tr", "table", "tbody", "thead", "tfoot"],
            );
        }
        "tr" => {
            close_open_in_scope(
                nodes,
                stack,
                &["tr", "td", "th"],
                &["table", "tbody", "thead", "tfoot"],
            );
        }
        "thead" | "tbody" | "tfoot" => {
            close_open_in_scope(
                nodes,
                stack,
                &["thead", "tbody", "tfoot", "tr", "td", "th", "caption"],
                &["table"],
            );
        }
        _ => {}
    }
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_raw_text_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title" | "noscript")
}

fn is_p_closing_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "table"
            | "ul"
    )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_raw_text_end(bytes: &[u8], start: usize, tag: &str) -> usize {
    let tag_bytes = tag.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        let Some(off) = bytes[pos..].iter().position(|&b| b == b'<') else {
            return bytes.len();
        };
        let lt = pos + off;
        let name_start = lt + 2;
        let name_end = name_start + tag_bytes.len();
        if bytes.get(lt + 1) == Some(&b'/')
            && bytes
                .get(name_start..name_end)
                .is_some_and(|s| s.eq_ignore_ascii_case(tag_bytes))
            && bytes
                .get(name_end)
                .is_none_or(|b| *b == b'>' || *b == b'/' || b.is_ascii_whitespace())
        {
            return bytes[name_end..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(bytes.len(), |end| name_end + end + 1);
        }
        pos = lt + 1;
    }
    bytes.len()
}

fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(off) = bytes[i..].iter().position(|&b| b == b'&') else {
            out.push_str(&raw[i..]);
            break;
        };
        let amp = i + off;
        out.push_str(&raw[i..amp]);
        let search_end = (amp + 16).min(bytes.len());
        if let Some(semi_off) = bytes[amp + 1..search_end].iter().position(|&b| b == b';')
            && let Some(ch) = decode_entity(&raw[amp + 1..amp + 1 + semi_off])
        {
            out.push(ch);
            i = amp + 1 + semi_off + 1;
            continue;
        }
        out.push('&');
        i = amp + 1;
    }
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        return match code {
            0 => Some('\u{FFFD}'),
            0x80 => Some('\u{20AC}'),
            0x85 => Some('\u{2026}'),
            0x91 => Some('\u{2018}'),
            0x92 => Some('\u{2019}'),
            0x93 => Some('\u{201C}'),
            0x94 => Some('\u{201D}'),
            0x95 => Some('\u{2022}'),
            0x96 => Some('\u{2013}'),
            0x97 => Some('\u{2014}'),
            0x99 => Some('\u{2122}'),
            _ => char::from_u32(code),
        };
    }
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{00A0}'),
        "ensp" => Some('\u{2002}'),
        "emsp" => Some('\u{2003}'),
        "thinsp" => Some('\u{2009}'),
        "ndash" => Some('\u{2013}'),
        "mdash" => Some('\u{2014}'),
        "hellip" => Some('\u{2026}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "bull" => Some('\u{2022}'),
        "middot" => Some('\u{00B7}'),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "trade" => Some('\u{2122}'),
        "times" => Some('\u{00D7}'),
        "divide" => Some('\u{00F7}'),
        "plusmn" => Some('\u{00B1}'),
        "minus" => Some('\u{2212}'),
        "deg" => Some('\u{00B0}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        "larr" => Some('\u{2190}'),
        "rarr" => Some('\u{2192}'),
        "uarr" => Some('\u{2191}'),
        "darr" => Some('\u{2193}'),
        "harr" => Some('\u{2194}'),
        "sect" => Some('\u{00A7}'),
        "para" => Some('\u{00B6}'),
        "euro" => Some('\u{20AC}'),
        "pound" => Some('\u{00A3}'),
        "yen" => Some('\u{00A5}'),
        "cent" => Some('\u{00A2}'),
        "frac12" => Some('\u{00BD}'),
        "frac14" => Some('\u{00BC}'),
        "frac34" => Some('\u{00BE}'),
        "le" => Some('\u{2264}'),
        "ge" => Some('\u{2265}'),
        "ne" => Some('\u{2260}'),
        "asymp" => Some('\u{2248}'),
        "infin" => Some('\u{221E}'),
        _ => None,
    }
}
