//! Rewrites JSX component elements in TypeScript/JavaScript TUI plugins into Solid universal
//! `createComponent` calls with lazy prop and children getters.
//!
//! Bun's built-in JSX transform evaluates every prop and child eagerly before calling `jsx()`.
//! That breaks Solid control-flow components such as `<Show>`, `<Switch>`, `<Match>`, and `<For>`,
//! whose branches must run only when read. Rewriting component tags while leaving intrinsic TUI
//! elements (`<box>`, `<text>`, ...) and TypeScript syntax to Bun fixes this without bundling a
//! JavaScript compiler into the binary.

use std::borrow::Cow;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Expression, JSXAttributeItem, JSXAttributeName, JSXAttributeValue, JSXChild, JSXElement, JSXElementName,
    JSXExpression, JSXFragment, JSXMemberExpression, JSXMemberExpressionObject,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

/// Transforms component JSX elements in `source` so dynamic props and children are passed as
/// getters to `createComponent` (and `mergeProps` when spreads are present).
///
/// Returns `Cow::Borrowed(source)` when the file uses a custom classic JSX pragma, fails to parse,
/// or contains no component JSX elements.
pub(crate) fn transform(source: &str, tsx: bool) -> Cow<'_, str> {
    if !source.contains('<') {
        return Cow::Borrowed(source);
    }
    let allocator = Allocator::default();
    let source_type = if tsx { SourceType::tsx() } else { SourceType::jsx() };
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty()
        || has_foreign_pragma(source, &parsed.program.comments, parsed.program.body.first().map(|s| s.span().start))
    {
        return Cow::Borrowed(source);
    }

    let cc = fresh_name(source, "__opencode_create_component");
    let mp = fresh_name(source, "__opencode_merge_props");
    let mut state = State { source, cc: &cc, mp: &mp, used_cc: false, used_mp: false };
    let mut rewriter = Rewriter::new(&mut state, 0, source.len());
    rewriter.visit_program(&parsed.program);
    let body = rewriter.finish();
    if !state.used_cc {
        return Cow::Borrowed(source);
    }

    let import = if state.used_mp {
        format!("import {{ createComponent as {cc}, mergeProps as {mp} }} from \"@opentui/solid\";")
    } else {
        format!("import {{ createComponent as {cc} }} from \"@opentui/solid\";")
    };

    // Insert before the first non-directive statement so shebangs, `"use strict"`, and leading
    // `@jsxImportSource` pragma comments stay ahead of the import, with no extra newline so line
    // numbers in stack traces stay unchanged.
    let insert_at = parsed.program.body.first().map_or(0, |stmt| stmt.span().start as usize);
    let mut out = String::with_capacity(body.len() + import.len());
    out.push_str(&body[..insert_at]);
    out.push_str(&import);
    out.push_str(&body[insert_at..]);
    Cow::Owned(out)
}

struct State<'a> {
    source: &'a str,
    cc: &'a str,
    mp: &'a str,
    used_cc: bool,
    used_mp: bool,
}

struct Rewriter<'s, 'c> {
    state: &'c mut State<'s>,
    at: usize,
    end: usize,
    out: String,
}

impl<'s, 'c> Rewriter<'s, 'c> {
    fn new(state: &'c mut State<'s>, start: usize, end: usize) -> Self {
        Self { state, at: start, end, out: String::with_capacity(end.saturating_sub(start)) }
    }

    fn finish(mut self) -> String {
        self.out.push_str(&self.state.source[self.at..self.end]);
        self.out
    }
}

impl<'a> Visit<'a> for Rewriter<'_, '_> {
    fn visit_jsx_child(&mut self, it: &JSXChild<'a>) {
        if let JSXChild::Element(el) = it
            && is_component(&el.opening_element.name)
        {
            self.replace_component(el, true);
            return;
        }
        walk::walk_jsx_child(self, it);
    }

    fn visit_jsx_attribute_value(&mut self, it: &JSXAttributeValue<'a>) {
        if let JSXAttributeValue::Element(el) = it
            && is_component(&el.opening_element.name)
        {
            self.replace_component(el, true);
            return;
        }
        walk::walk_jsx_attribute_value(self, it);
    }

    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        if is_component(&it.opening_element.name) {
            self.replace_component(it, false);
            return;
        }
        walk::walk_jsx_element(self, it);
    }
}

impl<'s, 'c> Rewriter<'s, 'c> {
    fn replace_component(&mut self, el: &JSXElement<'_>, braced: bool) {
        let start = el.span.start as usize;
        let end = el.span.end as usize;
        self.out.push_str(&self.state.source[self.at..start]);
        if braced {
            self.out.push('{');
        }
        self.out.push_str(&rewrite_component(self.state, el));
        if braced {
            self.out.push('}');
        }
        self.at = end;
    }
}

fn fresh_name(source: &str, base: &str) -> String {
    if !source.contains(base) {
        return base.to_owned();
    }
    let mut index = 1usize;
    loop {
        let candidate = format!("{base}_{index}");
        if !source.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn has_foreign_pragma(source: &str, comments: &[oxc_ast::Comment], before: Option<u32>) -> bool {
    let limit = before.unwrap_or(u32::MAX);
    for comment in comments {
        if comment.span.start >= limit {
            break;
        }
        let text = comment.content_span().source_text(source);
        for line in text.lines() {
            let trimmed = line.trim().trim_start_matches('*').trim();
            if trimmed.starts_with("@jsx ") || trimmed.starts_with("@jsxFrag ") {
                return true;
            }
            if let Some(rest) = trimmed.strip_prefix("@jsxImportSource ") {
                let target = rest.split_whitespace().next().unwrap_or("");
                if !matches!(target, "@opentui/solid" | "solid-js") {
                    return true;
                }
            }
        }
    }
    false
}

fn is_component(name: &JSXElementName<'_>) -> bool {
    match name {
        JSXElementName::IdentifierReference(_)
        | JSXElementName::MemberExpression(_)
        | JSXElementName::ThisExpression(_) => true,
        JSXElementName::Identifier(_) | JSXElementName::NamespacedName(_) => false,
    }
}

fn rewrite_expr(state: &mut State<'_>, expr: &Expression<'_>) -> String {
    let span = expr.span();
    let mut rewriter = Rewriter::new(state, span.start as usize, span.end as usize);
    rewriter.visit_expression(expr);
    rewriter.finish()
}

fn rewrite_jsx_expr(state: &mut State<'_>, expr: &JSXExpression<'_>) -> String {
    let span = expr.span();
    let mut rewriter = Rewriter::new(state, span.start as usize, span.end as usize);
    rewriter.visit_jsx_expression(expr);
    rewriter.finish()
}

fn rewrite_element(state: &mut State<'_>, el: &JSXElement<'_>) -> String {
    if is_component(&el.opening_element.name) {
        return rewrite_component(state, el);
    }
    let mut rewriter = Rewriter::new(state, el.span.start as usize, el.span.end as usize);
    rewriter.visit_jsx_element(el);
    rewriter.finish()
}

fn rewrite_fragment(state: &mut State<'_>, frag: &JSXFragment<'_>) -> String {
    let mut rewriter = Rewriter::new(state, frag.span.start as usize, frag.span.end as usize);
    rewriter.visit_jsx_fragment(frag);
    rewriter.finish()
}

fn tag_expr(name: &JSXElementName<'_>) -> String {
    match name {
        JSXElementName::IdentifierReference(id) => id.name.to_string(),
        JSXElementName::Identifier(id) => id.name.to_string(),
        JSXElementName::ThisExpression(_) => "this".to_owned(),
        JSXElementName::MemberExpression(member) => member_expr(member),
        JSXElementName::NamespacedName(ns) => format!("{}:{}", ns.namespace.name, ns.name.name),
    }
}

fn member_expr(member: &JSXMemberExpression<'_>) -> String {
    let object = match &member.object {
        JSXMemberExpressionObject::IdentifierReference(id) => id.name.to_string(),
        JSXMemberExpressionObject::MemberExpression(inner) => member_expr(inner),
        JSXMemberExpressionObject::ThisExpression(_) => "this".to_owned(),
    };
    format!("{object}.{}", member.property.name)
}

fn attr_key(name: &JSXAttributeName<'_>) -> (String, bool) {
    match name {
        JSXAttributeName::Identifier(id) => {
            let raw = id.name.as_str();
            let valid_ident = !raw.is_empty()
                && raw.chars().enumerate().all(|(i, ch)| {
                    if i == 0 {
                        ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
                    } else {
                        ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
                    }
                });
            let key = if valid_ident {
                raw.to_owned()
            } else {
                serde_json::to_string(raw).unwrap_or_else(|_| format!("\"{raw}\""))
            };
            (key, raw == "key")
        }
        JSXAttributeName::NamespacedName(ns) => {
            let raw = format!("{}:{}", ns.namespace.name, ns.name.name);
            (serde_json::to_string(&raw).unwrap_or_else(|_| format!("\"{raw}\"")), false)
        }
    }
}

fn is_static_jsx_expr(expr: &JSXExpression<'_>) -> bool {
    matches!(
        expr,
        JSXExpression::StringLiteral(_)
            | JSXExpression::NumericLiteral(_)
            | JSXExpression::BooleanLiteral(_)
            | JSXExpression::NullLiteral(_)
            | JSXExpression::BigIntLiteral(_)
    )
}

fn rewrite_component(state: &mut State<'_>, el: &JSXElement<'_>) -> String {
    state.used_cc = true;
    let tag = tag_expr(&el.opening_element.name);

    let mut parts: Vec<String> = Vec::new();
    let mut current_props: Vec<String> = Vec::new();
    let mut has_spread = false;

    for item in &el.opening_element.attributes {
        match item {
            JSXAttributeItem::SpreadAttribute(spread) => {
                has_spread = true;
                if !current_props.is_empty() {
                    parts.push(format!("{{ {} }}", current_props.join(", ")));
                    current_props.clear();
                }
                parts.push(rewrite_expr(state, &spread.argument));
            }
            JSXAttributeItem::Attribute(attr) => {
                let (key, is_key) = attr_key(&attr.name);
                if is_key {
                    // Match compat/jsx.ts, which drops `key` on components.
                    continue;
                }
                let prop = match &attr.value {
                    None => format!("{key}: true"),
                    Some(JSXAttributeValue::StringLiteral(s)) => {
                        let value = match s.value.as_str() {
                            Some(raw) => {
                                serde_json::to_string(&decode_entities(raw)).unwrap_or_else(|_| "\"\"".to_owned())
                            }
                            None => s.span.source_text(state.source).to_owned(),
                        };
                        format!("{key}: {value}")
                    }
                    Some(JSXAttributeValue::ExpressionContainer(container)) => {
                        if matches!(container.expression, JSXExpression::EmptyExpression(_)) {
                            continue;
                        }
                        let expr = rewrite_jsx_expr(state, &container.expression);
                        if key == "ref" || is_static_jsx_expr(&container.expression) {
                            format!("{key}: ({expr})")
                        } else {
                            format!("get {key}() {{ return ({expr}) }}")
                        }
                    }
                    Some(JSXAttributeValue::Element(child_el)) => {
                        let expr = rewrite_element(state, child_el);
                        format!("get {key}() {{ return ({expr}) }}")
                    }
                    Some(JSXAttributeValue::Fragment(frag)) => {
                        let expr = rewrite_fragment(state, frag);
                        format!("get {key}() {{ return ({expr}) }}")
                    }
                };
                current_props.push(prop);
            }
        }
    }

    let mut children: Vec<(String, bool)> = Vec::new();
    for child in &el.children {
        match child {
            JSXChild::Text(text) => {
                if let Some(cleaned) = clean_jsx_text(text.value.as_str()) {
                    let decoded = decode_entities(&cleaned);
                    let value = serde_json::to_string(&decoded).unwrap_or_else(|_| "\"\"".to_owned());
                    children.push((value, true));
                }
            }
            JSXChild::ExpressionContainer(container) => {
                if matches!(container.expression, JSXExpression::EmptyExpression(_)) {
                    continue;
                }
                let expr = rewrite_jsx_expr(state, &container.expression);
                children.push((expr, is_static_jsx_expr(&container.expression)));
            }
            JSXChild::Element(child_el) => {
                children.push((rewrite_element(state, child_el), false));
            }
            JSXChild::Fragment(frag) => {
                children.push((rewrite_fragment(state, frag), false));
            }
            JSXChild::Spread(spread) => {
                let expr = rewrite_expr(state, &spread.expression);
                children.push((format!("...({expr})"), false));
            }
        }
    }

    if !children.is_empty() {
        let child_prop = if children.len() == 1 {
            let (value, is_static) = &children[0];
            if *is_static { format!("children: {value}") } else { format!("get children() {{ return ({value}) }}") }
        } else {
            let items = children.iter().map(|(value, _)| value.as_str()).collect::<Vec<_>>().join(", ");
            format!("get children() {{ return ([{items}]) }}")
        };
        current_props.push(child_prop);
    }

    if !current_props.is_empty() {
        parts.push(format!("{{ {} }}", current_props.join(", ")));
    }

    let props_expr = if has_spread {
        state.used_mp = true;
        format!("{}({})", state.mp, parts.join(", "))
    } else if let Some(only) = parts.into_iter().next() {
        only
    } else {
        "{}".to_owned()
    };

    format!("{}({tag}, {props_expr})", state.cc)
}

/// Normalizes JSX text whitespace using standard React/Solid line-trimming rules.
fn clean_jsx_text(raw: &str) -> Option<String> {
    let lines: Vec<&str> = raw.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    if lines.len() == 1 {
        let replaced = raw.replace('\t', " ");
        return (!replaced.is_empty()).then_some(replaced);
    }
    let last_non_empty = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let mut cleaned = String::new();
    for (index, line) in lines.iter().enumerate() {
        let mut text = line.replace('\t', " ");
        if index > 0 {
            text = text.trim_start_matches(' ').to_owned();
        }
        if index < lines.len() - 1 {
            text = text.trim_end_matches(' ').to_owned();
        }
        if text.is_empty() {
            continue;
        }
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        cleaned.push_str(&text);
        if index == last_non_empty {
            break;
        }
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Decodes common XML/HTML entities preserved verbatim by `oxc_parser` in JSX text and strings.
fn decode_entities(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[amp..]);
            return Cow::Owned(out);
        };
        let entity = &after[..semi];
        let decoded = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse::<u32>().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::transform;

    #[test]
    fn rewrites_show_with_lazy_fallback_and_children() {
        let source = r#"/** @jsxImportSource @opentui/solid */
import { Show } from "solid-js"
export const view = (result: any) => (
  <Show when={result().status !== "loading"} fallback={<text>Loading</text>}>
    {(() => {
      const r = result() as { output: { found: boolean } }
      return <text>{r.output.found ? "found" : "not found"}</text>
    })()}
  </Show>
)
"#;
        let out = transform(source, true);
        assert!(out.starts_with("/** @jsxImportSource @opentui/solid */\nimport { createComponent as __opencode_create_component } from \"@opentui/solid\";import { Show }"), "{out}");
        assert!(out.contains("__opencode_create_component(Show, { get when() { return (result().status !== \"loading\") }, get fallback() { return (<text>Loading</text>) }, get children() { return ((() => {"), "{out}");
        assert!(out.contains("return <text>{r.output.found ? \"found\" : \"not found\"}</text>"), "{out}");
    }

    #[test]
    fn leaves_intrinsic_only_and_foreign_pragma_alone() {
        let intrinsic = r#"export const view = () => <box><text>hi</text></box>"#;
        assert!(matches!(transform(intrinsic, true), std::borrow::Cow::Borrowed(_)));

        let foreign = "/** @jsxImportSource react */\nexport const view = () => <App />";
        assert!(matches!(transform(foreign, true), std::borrow::Cow::Borrowed(_)));

        let classic = "/** @jsx h */\nexport const view = () => <App />";
        assert!(matches!(transform(classic, true), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn handles_spreads_member_tags_and_nested_components() {
        let source = r#"export const view = (props: any) => (
  <box>
    <UI.Switch {...props} label="a &amp; b" aria-label={props.x} disabled key="ignored" ref={props.r}>
      <Match when={props.a}><text>A</text></Match>
      <Match when={props.b}><text>B</text></Match>
    </UI.Switch>
  </box>
)"#;
        let out = transform(source, true);
        assert!(out.contains("mergeProps as __opencode_merge_props"), "{out}");
        assert!(out.contains("__opencode_create_component(UI.Switch, __opencode_merge_props(props, { label: \"a & b\", get \"aria-label\"() { return (props.x) }, disabled: true, ref: (props.r), get children() { return ([__opencode_create_component(Match,"), "{out}");
        assert!(!out.contains("ignored"), "{out}");
    }

    #[test]
    fn handles_collision_and_keeps_directives_first() {
        let source = r#""use strict"
const __opencode_create_component = 1
export const view = () => <Show when={true}><text>ok</text></Show>"#;
        let out = transform(source, true);
        assert!(out.starts_with("\"use strict\"\nimport { createComponent as __opencode_create_component_1 } from \"@opentui/solid\";const __opencode_create_component = 1"), "{out}");
        assert!(out.contains("__opencode_create_component_1(Show,"), "{out}");
    }

    #[test]
    fn leaves_invalid_syntax_unchanged() {
        let source = "export const broken = () => <Show when={";
        assert!(matches!(transform(source, true), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn wraps_components_inside_intrinsic_children_and_attributes() {
        let source = r#"export const view = () => (
  <box prop=<Inner />>
    <Commands />
    {<Inline />}
  </box>
)"#;
        let out = transform(source, true);
        assert!(out.contains("prop={__opencode_create_component(Inner, {})}"), "{out}");
        assert!(out.contains("{__opencode_create_component(Commands, {})}"), "{out}");
        assert!(!out.contains("{{__opencode_create_component(Inline, {})}}"), "{out}");
        assert!(out.contains("{__opencode_create_component(Inline, {})}"), "{out}");
    }
}
