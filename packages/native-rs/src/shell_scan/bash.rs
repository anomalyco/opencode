use std::collections::HashSet;

use super::{
    Command, Dialect, MAX_INPUT_LENGTH, MAX_SUBSTITUTION_DEPTH, OpaqueReason, ScanResult, byte_to_utf16,
    is_js_whitespace, utf16_len,
};

const BASH_REDIRECTS: &[&str] = &[
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">&", ">|", ">>", ">", "<",
];
const BASH_LIST_OPERATORS: &[&str] = &["&&", "||", "|&"];
const ZSH_LIST_OPERATORS: &[&str] = &["&&", "||", "|&", "&!", "&|"];
const BASH_CASE_OPERATORS: &[&str] = &[";;&", ";;", ";&", ";|", "&&", "||", "|&"];
const ZSH_CASE_OPERATORS: &[&str] = &[";;&", ";;", ";&", ";|", "&&", "||", "|&", "&!", "&|"];

fn is_bash_binding_builtin(s: &str) -> bool {
    matches!(
        s,
        "declare"
            | "typeset"
            | "local"
            | "export"
            | "readonly"
            | "private"
            | "unset"
            | "read"
            | "getln"
            | "vared"
            | "getopts"
            | "mapfile"
            | "readarray"
            | "compgen"
            | "zparseopts"
            | "zregexparse"
            | "zformat"
            | "zstyle"
            | "zstat"
            | "stat"
    )
}

fn is_bash_arithmetic_comparison(s: &str) -> bool {
    matches!(s, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge")
}

fn is_bash_assignment_declaration(s: &str) -> bool {
    matches!(s, "declare" | "typeset" | "export" | "readonly" | "local")
}

fn is_bash_declaration(s: &str) -> bool {
    is_bash_assignment_declaration(s) || matches!(s, "unset" | "unsetenv")
}

fn is_bash_precommand(s: &str) -> bool {
    matches!(s, "builtin" | "command" | "time" | "coproc" | "!")
}

fn is_zsh_precommand(s: &str) -> bool {
    matches!(s, "noglob" | "nocorrect" | "exec" | "-")
}

fn is_zsh_arithmetic_builtin(s: &str) -> bool {
    matches!(
        s,
        "integer" | "float" | "exit" | "return" | "shift" | "break" | "continue" | "bye" | "logout"
    )
}

fn is_bash_non_function_keyword(s: &str) -> bool {
    matches!(
        s,
        "if" | "for" | "select" | "case" | "then" | "elif" | "else" | "fi" | "do" | "done" | "in" | "esac"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BashEval {
    Arithmetic,
    Binding,
    Deferred,
}

#[derive(Default)]
struct BashContext {
    remaining: isize,
    dialect: Option<Dialect>,
    bound_dollar: bool,
    bound_open: bool,
    bound_bracket: bool,
    sink_bracket: bool,
    variable_sink: bool,
    eval_sink: bool,
}

impl BashContext {
    fn dialect(&self) -> Dialect {
        self.dialect.unwrap_or(Dialect::Posix)
    }
}

#[derive(Clone)]
struct BashHeredoc {
    delimiter: String,
    dash_delimiter: Option<String>,
    quoted: bool,
    tabs: bool,
    binding: bool,
    owned: bool,
    command_idx: Option<usize>,
    start: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StructKind {
    If,
    While,
    Until,
    For,
    Case,
    Repeat,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StructPhase {
    Header,
    Condition,
    Pattern,
    Body,
    Do,
}

struct Structure {
    kind: StructKind,
    phase: StructPhase,
    count: usize,
    saw_else: bool,
    saw_in: bool,
    pattern_started: bool,
    parenthesized: bool,
}

#[derive(Default, Clone)]
struct BashText {
    word: String,
    literal: String,
    output: String,
}

impl BashText {
    fn append(&mut self, val: &str) {
        self.word.push_str(val);
        self.literal.push_str(val);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextMode {
    Word,
    Quoted,
    Arithmetic,
}

#[derive(Clone, Copy)]
struct BashSpan {
    open: Option<u8>,
    close: Option<u8>,
    reject: &'static str,
    mode: TextMode,
}

const SPAN_DOUBLE: BashSpan = BashSpan { open: None, close: Some(b'"'), reject: "", mode: TextMode::Quoted };
const SPAN_HEREDOC: BashSpan = BashSpan { open: None, close: None, reject: "", mode: TextMode::Quoted };
const SPAN_ARITHMETIC: BashSpan = BashSpan { open: Some(b'('), close: Some(b')'), reject: ";#}", mode: TextMode::Arithmetic };
const SPAN_FOR_ARITHMETIC: BashSpan = BashSpan { open: Some(b'('), close: Some(b')'), reject: "#}", mode: TextMode::Arithmetic };
const SPAN_BRACKET_ARITHMETIC: BashSpan = BashSpan { open: None, close: Some(b']'), reject: ";|&<>()[\n'\"\\#", mode: TextMode::Arithmetic };
const SPAN_SUBSCRIPT: BashSpan = BashSpan { open: Some(b'['), close: Some(b']'), reject: "\"}", mode: TextMode::Arithmetic };
const SPAN_QUOTED_SUBSCRIPT: BashSpan = BashSpan { open: Some(b'['), close: Some(b']'), reject: "\"", mode: TextMode::Quoted };
const SPAN_ASSIGNMENT_SUBSCRIPT: BashSpan = BashSpan { open: Some(b'['), close: Some(b']'), reject: " \t\n\r\x0b\x0c;&|<>()", mode: TextMode::Arithmetic };
const SPAN_ARITHMETIC_QUOTE: BashSpan = BashSpan { open: None, close: Some(b'\''), reject: "()[];\"}", mode: TextMode::Quoted };
const SPAN_ARITHMETIC_DOUBLE: BashSpan = BashSpan { open: None, close: Some(b'"'), reject: "()[];}", mode: TextMode::Quoted };
const SPAN_PARAMETER_QUOTE: BashSpan = BashSpan { open: None, close: Some(b'\''), reject: "\"}[]", mode: TextMode::Quoted };

struct BashState<'a> {
    input: &'a str,
    commands: Vec<Command>,
    nested_commands: Vec<Command>,
    words: Vec<String>,
    raw_words: Vec<String>,
    heredocs: Vec<BashHeredoc>,
    structures: Vec<Structure>,
    word: String,
    literal: String,
    output: String,
    word_started: bool,
    word_start: usize,
    word_end: usize,
    command_start: Option<usize>,
    redirect_word_count: Option<usize>,
    redirect_prefix_end: Option<usize>,
    ampersand_redirect_words: Option<usize>,
    command_word_index: Option<usize>,
    assignment_word: bool,
    assignment_head_unsafe: bool,
    invalid: Option<OpaqueReason>,
    redirect_target: bool,
    dup_redirect: bool,
    here_string: bool,
    has_redirect: bool,
    has_file_redirect: bool,
    compound_end: bool,
    dangling: bool,
    has_outer: bool,
}

enum BashOutcome {
    Scanned { commands: Vec<Command>, end: usize },
    Opaque(OpaqueReason),
}

pub fn scan(input: &str, dialect: Dialect) -> ScanResult {
    if utf16_len(input) > MAX_INPUT_LENGTH {
        return ScanResult::Opaque { reason: OpaqueReason::InvalidStructure };
    }
    let mut ctx = BashContext {
        remaining: (MAX_INPUT_LENGTH * MAX_SUBSTITUTION_DEPTH) as isize,
        dialect: Some(dialect),
        ..Default::default()
    };
    let mut heredocs = Vec::new();
    let mut outer: Option<BashText> = None;
    match scan_bash(input, 0, 0, &mut ctx, None, &mut heredocs, &mut outer) {
        BashOutcome::Opaque(reason) => ScanResult::Opaque { reason },
        BashOutcome::Scanned { commands, .. } => {
            if ctx.bound_dollar
                && ctx.bound_open
                && (ctx.eval_sink || ((ctx.bound_bracket || ctx.sink_bracket) && ctx.variable_sink))
            {
                return ScanResult::Opaque { reason: OpaqueReason::DynamicExecution };
            }
            ScanResult::Scanned { commands }
        }
    }
}

#[inline]
fn skip_continuations(bytes: &[u8], mut idx: usize) -> usize {
    while idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
        idx += 2;
    }
    idx
}

#[inline]
fn brace_close_ahead(bytes: &[u8], idx: usize) -> bool {
    let p = skip_continuations(bytes, idx);
    p >= bytes.len() || matches!(bytes[p], b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>')
}

#[inline]
fn space_continuation_ahead(bytes: &[u8], idx: usize) -> bool {
    let p = skip_continuations(bytes, idx);
    p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\n')
}

#[inline]
fn negation_ahead(bytes: &[u8], idx: usize) -> bool {
    let p = skip_continuations(bytes, idx);
    p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'(')
}

#[inline]
fn match_token(bytes: &[u8], start: usize) -> Option<&[u8]> {
    if start >= bytes.len() || !(bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
        return None;
    }
    let mut end = start + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    let after = skip_continuations(bytes, end);
    if after >= bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>') {
        Some(&bytes[start..end])
    } else {
        None
    }
}

fn match_compound_ahead(bytes: &[u8], mut idx: usize) -> bool {
    loop {
        if idx < bytes.len() && bytes[idx] == b'!' {
            idx += 1;
            loop {
                if idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
                    idx += 1;
                } else if idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
                    idx += 2;
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    if idx >= bytes.len() {
        return false;
    }
    if matches!(bytes[idx], b'{' | b'(') {
        return true;
    }
    if bytes[idx..].starts_with(b"[[") {
        let after = skip_continuations(bytes, idx + 2);
        return after < bytes.len() && matches!(bytes[after], b' ' | b'\t' | b'\n');
    }
    for kw in [b"if".as_slice(), b"while", b"until", b"for", b"select", b"case", b"repeat"] {
        if bytes[idx..].starts_with(kw) {
            let after = idx + kw.len();
            if after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_') {
                return true;
            }
        }
    }
    false
}

fn match_coproc_or_time_ahead(bytes: &[u8], start: usize, kw: &[u8]) -> Option<usize> {
    if !bytes[start..].starts_with(kw) {
        return None;
    }
    let mut idx = start + kw.len();
    let consume_sep = |bytes: &[u8], mut pos: usize| -> Option<usize> {
        let begin = pos;
        loop {
            if pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
                pos += 1;
            } else if pos + 1 < bytes.len() && bytes[pos] == b'\\' && bytes[pos + 1] == b'\n' {
                pos += 2;
            } else {
                break;
            }
        }
        (pos > begin).then_some(pos)
    };
    idx = consume_sep(bytes, idx)?;
    if kw == b"time" && bytes[idx..].starts_with(b"-p") {
        if let Some(next) = consume_sep(bytes, idx + 2) {
            idx = next;
        }
    }
    if bytes[idx..].starts_with(b"--") {
        if let Some(next) = consume_sep(bytes, idx + 2) {
            idx = next;
        }
    }
    if kw == b"coproc" && idx < bytes.len() && (bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_') {
        let mut end = idx + 1;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        if let Some(next) = consume_sep(bytes, end) {
            if match_compound_ahead(bytes, next) {
                idx = next;
            }
        }
    }
    if match_compound_ahead(bytes, idx) {
        Some(idx - start)
    } else {
        None
    }
}

fn bash_function_head_length(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut idx = start;
    let mut has_kw = false;
    if bytes[idx..].starts_with(b"function") && idx + 8 < bytes.len() && matches!(bytes[idx + 8], b' ' | b'\t') {
        has_kw = true;
        idx += 9;
        loop {
            if idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
                idx += 1;
            } else if idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
                idx += 2;
            } else {
                break;
            }
        }
    }
    let name_start = idx;
    if idx < bytes.len() && (bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_') {
        idx += 1;
        while idx < bytes.len()
            && (bytes[idx].is_ascii_alphanumeric() || matches!(bytes[idx], b'_' | b'.' | b':' | b'+' | b'@' | b'%' | b'-'))
        {
            idx += 1;
        }
    }
    let name = &input[name_start..idx];
    loop {
        if idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
            idx += 1;
        } else if idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
            idx += 2;
        } else {
            break;
        }
    }
    let mut has_parens = false;
    if idx < bytes.len() && bytes[idx] == b'(' {
        let mut p = idx + 1;
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p < bytes.len() && bytes[p] == b')' {
            has_parens = true;
            idx = p + 1;
        }
    }
    let head_end = idx;
    loop {
        if idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t' | b'\n') {
            idx += 1;
        } else if idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
            idx += 2;
        } else if idx < bytes.len() && bytes[idx] == b'#' {
            if let Some(nl) = memchr::memchr(b'\n', &bytes[idx..]) {
                idx += nl + 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    if has_kw {
        if name.is_empty() {
            return 0;
        }
    } else if !has_parens || is_bash_non_function_keyword(name) {
        return 0;
    }

    // FUNCTION_BODY_RE check at `idx`
    let body_ok = if idx >= bytes.len() {
        false
    } else if matches!(bytes[idx], b'{' | b'(') {
        true
    } else if bytes[idx..].starts_with(b"[[") {
        let p = skip_continuations(bytes, idx + 2);
        p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\n')
    } else {
        [b"if".as_slice(), b"while", b"until", b"for", b"select", b"case", b"repeat"]
            .iter()
            .any(|kw| {
                bytes[idx..].starts_with(kw) && {
                    let p = skip_continuations(bytes, idx + kw.len());
                    p >= bytes.len() || matches!(bytes[p], b' ' | b'\t' | b'\n' | b'(')
                }
            })
    };
    if body_ok { head_end - start } else { 0 }
}

fn do_ahead(bytes: &[u8], mut idx: usize) -> bool {
    loop {
        if idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t' | b'\n' | b';') {
            idx += 1;
        } else if idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
            idx += 2;
        } else if idx < bytes.len() && bytes[idx] == b'#' {
            if let Some(nl) = memchr::memchr(b'\n', &bytes[idx..]) {
                idx += nl + 1;
            } else {
                idx = bytes.len();
            }
        } else {
            break;
        }
    }
    if bytes[idx..].starts_with(b"do") {
        let p = skip_continuations(bytes, idx + 2);
        return p >= bytes.len() || matches!(bytes[p], b' ' | b'\t' | b'\n' | b';' | b'{' | b'(');
    }
    if idx < bytes.len() && bytes[idx] == b'{' {
        let p = skip_continuations(bytes, idx + 1);
        return p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\n');
    }
    false
}

fn match_nofork_open(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes[start..].starts_with(b"${") {
        return None;
    }
    let p = skip_continuations(bytes, start + 2);
    if p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'|') {
        Some(p + 1 - start)
    } else {
        None
    }
}

/// Parses `ZSH_SAFE_FLAGS_RE` at `index` (where `bytes[index..] == "${("...`).
/// Returns `Some((end_after_close_paren, has_p_flag))`.
fn match_zsh_safe_flags(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    if !bytes[start..].starts_with(b"${(") {
        return None;
    }
    let mut i = start + 3;
    let mut has_p = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b')' {
            return Some((i + 1, has_p));
        }
        if matches!(
            b,
            b'@' | b'A' | b'a' | b'B' | b'b' | b'C' | b'c' | b'D' | b'E' | b'f' | b'F' | b'i' | b'k'
                | b'L' | b'M' | b'm' | b'N' | b'n' | b'O' | b'o' | b'p' | b'P' | b'Q' | b'S' | b't'
                | b'U' | b'u' | b'V' | b'v' | b'W' | b'w' | b'X' | b'Z' | b'z' | b'0' | b'-'
        ) {
            if b == b'P' {
                has_p = true;
            }
            i += 1;
            continue;
        }
        if b == b'q' && i + 1 < bytes.len() && bytes[i + 1] == b'+' {
            i += 2;
            continue;
        }
        if b == b'q' {
            i += 1;
            continue;
        }
        if (b == b'j' || b == b's') && i + 1 < bytes.len() {
            let delim = bytes[i + 1];
            if matches!(delim, b'(' | b'{' | b'[' | b'<' | b'\\') {
                return None;
            }
            let mut j = i + 2;
            while j < bytes.len() {
                if bytes[j] == delim {
                    i = j + 1;
                    break;
                }
                if bytes[j] == b')' {
                    return None;
                }
                j += 1;
            }
            if j >= bytes.len() {
                return None;
            }
            continue;
        }
        return None;
    }
    None
}

fn zsh_glob_modifier_ahead(bytes: &[u8], mut idx: usize) -> bool {
    loop {
        if idx < bytes.len() && matches!(bytes[idx], b'^' | b'=' | b'~' | b'#' | b'+') {
            idx += 1;
        } else if idx + 1 < bytes.len() && bytes[idx] == b'\\' && bytes[idx + 1] == b'\n' {
            idx += 2;
        } else {
            break;
        }
    }
    idx < bytes.len() && bytes[idx] == b'~'
}

fn match_zsh_subscript(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'$' {
        return None;
    }
    let mut i = start + 1;
    loop {
        if i < bytes.len() && matches!(bytes[i], b'^' | b'=' | b'+' | b'~' | b'#') {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\n' {
            i += 2;
        } else {
            break;
        }
    }
    if i >= bytes.len() {
        return None;
    }
    if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
        i += 1;
        loop {
            if i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            } else if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                break;
            }
        }
    } else if matches!(bytes[i], b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'0'..=b'9' | b'-') {
        i += 1;
    } else {
        return None;
    }
    i = skip_continuations(bytes, i);
    if i < bytes.len() && bytes[i] == b'[' {
        Some(i + 1)
    } else {
        None
    }
}

fn match_parameter_prefix(bytes: &[u8], start: usize) -> usize {
    let mut i = skip_continuations(bytes, start);
    if i < bytes.len() && bytes[i] == b'(' {
        if let Some(close) = memchr::memchr(b')', &bytes[i + 1..]) {
            i = i + 1 + close + 1;
        }
    }
    loop {
        if i < bytes.len() && matches!(bytes[i], b'!' | b'#' | b'^' | b'=' | b'+' | b'~') {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\n' {
            i += 2;
        } else {
            break;
        }
    }
    i
}

fn match_parameter_name(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() {
        return None;
    }
    let mut i = start;
    if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
        i += 1;
        loop {
            if i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            } else if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                break;
            }
        }
    } else if bytes[i].is_ascii_digit() {
        i += 1;
        loop {
            if i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            } else if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                break;
            }
        }
    } else if matches!(bytes[i], b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-') {
        i += 1;
    } else {
        return None;
    }
    Some(skip_continuations(bytes, i))
}

fn match_parameter_prompt(bytes: &[u8], start: usize) -> bool {
    if start >= bytes.len() || bytes[start] != b'@' {
        return false;
    }
    let p = skip_continuations(bytes, start + 1);
    if p >= bytes.len() || !matches!(bytes[p], b'E' | b'P') {
        return false;
    }
    let q = skip_continuations(bytes, p + 1);
    q < bytes.len() && bytes[q] == b'}'
}

fn has_bash_expansion(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'`' {
            return true;
        }
        if b == b'$' {
            let mut j = i + 1;
            while j + 1 < bytes.len() && bytes[j] == b'\\' {
                j += 2;
            }
            if j < bytes.len() && matches!(bytes[j], b'(' | b'{') {
                return true;
            }
        }
    }
    false
}

fn has_bash_escape(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\\' {
            let next = bytes[i + 1];
            match next {
                b'x' => {
                    if i + 2 < bytes.len() && bytes[i + 2].is_ascii_hexdigit() {
                        return true;
                    }
                }
                b'0'..=b'7' => return true,
                b'u' => {
                    if i + 2 < bytes.len() && bytes[i + 2].is_ascii_hexdigit() {
                        return true;
                    }
                }
                b'U' => {
                    if i + 2 < bytes.len() && bytes[i + 2].is_ascii_hexdigit() {
                        return true;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    false
}

fn bash_evaluates_expansion(text: &BashText, eval: BashEval, ctx: &mut BashContext) -> bool {
    let combined = format!("{} {}", text.literal, text.output);
    let has_exp = has_bash_expansion(&combined);
    let has_esc = has_bash_escape(&combined);
    if has_exp || has_esc || text.literal.contains(['$', '`']) {
        ctx.bound_dollar = true;
    }
    if has_exp || has_esc || text.literal.contains(['(', '{', '`']) {
        ctx.bound_open = true;
    }
    if has_exp || has_esc || !text.output.trim().is_empty() || combined.contains('[') {
        ctx.bound_bracket = true;
    }
    if eval == BashEval::Deferred {
        return false;
    }
    if text.word.contains('[') || combined.contains('[') {
        ctx.sink_bracket = true;
    }
    let var_sink = if eval == BashEval::Arithmetic {
        let bytes = text.word.as_bytes();
        bytes.iter().enumerate().any(|(i, &b)| {
            b.is_ascii_alphabetic()
                || b == b'_'
                || (b == b'$' && {
                    let next = bytes.get(i + 1).copied();
                    match next {
                        Some(b'?') | Some(b'#') | Some(b'!') | Some(b'-') => false,
                        Some(b'$') => bytes.get(i + 2) == Some(&b'['),
                        _ => true,
                    }
                })
        })
    } else {
        text.word.contains('$') || combined.contains('[')
    };
    if var_sink {
        ctx.variable_sink = true;
    }
    if eval == BashEval::Arithmetic {
        has_exp
    } else {
        combined.contains('[') && has_exp
    }
}

impl<'a> BashState<'a> {
    fn new(input: &'a str, start: usize, heredocs: Vec<BashHeredoc>, has_outer: bool) -> Self {
        Self {
            input,
            commands: Vec::new(),
            nested_commands: Vec::new(),
            words: Vec::new(),
            raw_words: Vec::new(),
            heredocs,
            structures: Vec::new(),
            word: String::new(),
            literal: String::new(),
            output: String::new(),
            word_started: false,
            word_start: start,
            word_end: start,
            command_start: None,
            redirect_word_count: None,
            redirect_prefix_end: None,
            ampersand_redirect_words: None,
            command_word_index: None,
            assignment_word: false,
            assignment_head_unsafe: false,
            invalid: None,
            redirect_target: false,
            dup_redirect: false,
            here_string: false,
            has_redirect: false,
            has_file_redirect: false,
            compound_end: false,
            dangling: false,
            has_outer,
        }
    }

    fn bash_statement(&mut self) {
        if let Some(s) = self.structures.last_mut() {
            s.count += 1;
        }
    }

    fn in_header(&self) -> bool {
        matches!(
            self.structures.last().map(|s| s.phase),
            Some(StructPhase::Header | StructPhase::Pattern | StructPhase::Do)
        )
    }

    fn at_command_start(&self) -> bool {
        self.words.is_empty() && !self.has_redirect && !self.compound_end && !self.in_header()
    }

    fn pending(&self) -> bool {
        self.word_started || !self.words.is_empty() || self.has_redirect || self.compound_end
    }

    fn append(&mut self, s: &str) {
        self.word.push_str(s);
        self.literal.push_str(s);
    }

    fn builtin_index(&self, ctx: &BashContext) -> usize {
        let mut name = self.command_word_index.unwrap_or(0);
        while name < self.words.len()
            && (is_bash_precommand(&self.words[name])
                || (ctx.dialect() != Dialect::Bash && is_zsh_precommand(&self.words[name])))
        {
            let pre = self.words[name].as_str();
            name += 1;
            while pre != "-" && self.words.get(name).is_some_and(|w| w.starts_with('-')) {
                if pre == "exec" && is_exec_a_flag(&self.words[name]) {
                    name += 1;
                }
                name += 1;
            }
        }
        name
    }

    fn word_evaluation(&self, ctx: &BashContext) -> Option<BashEval> {
        if self.redirect_target {
            return self.here_string.then_some(BashEval::Deferred);
        }
        if let Some(s) = self.structures.last() {
            if s.kind == StructKind::Repeat && s.phase == StructPhase::Header {
                return Some(BashEval::Arithmetic);
            }
            if s.kind == StructKind::For && s.phase == StructPhase::Header && s.saw_in {
                return Some(BashEval::Deferred);
            }
        }
        if self.command_word_index.is_none() {
            return self.assignment_word.then_some(BashEval::Deferred);
        }
        let name = self.builtin_index(ctx);
        let command = self.words.get(name)?.as_str();
        if command == "let" || (ctx.dialect() != Dialect::Bash && is_zsh_arithmetic_builtin(command)) {
            return Some(BashEval::Arithmetic);
        }
        if command == "set" {
            let has_a = self.words[name + 1..].iter().any(|w| {
                let b = w.as_bytes();
                b.len() >= 2 && matches!(b[0], b'-' | b'+') && {
                    let mut i = 1;
                    while i < b.len() && b[i].is_ascii_alphanumeric() {
                        i += 1;
                    }
                    b.get(i) == Some(&b'A')
                }
            });
            return Some(if has_a { BashEval::Binding } else { BashEval::Deferred });
        }
        if is_bash_binding_builtin(command) {
            let options = &self.words[name + 1..];
            if options.iter().any(|w| w.starts_with('-') && w.contains(['E', 'F', 'i', 'n'])) {
                return Some(BashEval::Arithmetic);
            }
            if self.assignment_word
                && is_bash_assignment_declaration(command)
                && options.iter().all(|w| !w.starts_with('-'))
                && (command == "export"
                    || command == "readonly"
                    || ctx.dialect() == Dialect::Zsh
                    || !has_compound_assign(&self.word))
            {
                return Some(BashEval::Deferred);
            }
            return Some(BashEval::Binding);
        }
        if command == "printf" || command == "print" {
            let check = |w: &str| {
                if command == "print" {
                    let b = w.as_bytes();
                    b.len() >= 2 && b[0] == b'-' && {
                        let mut i = 1;
                        while i < b.len() && b[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        b.get(i) == Some(&b'v')
                    }
                } else {
                    w.starts_with("-v")
                }
            };
            if self.words[name + 1..].iter().any(|w| check(w)) || check(&self.word) {
                return Some(BashEval::Binding);
            }
            return None;
        }
        if command == "wait" {
            let matches_wait_p = |w: &str, exact: bool| {
                let b = w.as_bytes();
                if b.len() < 2 || b[0] != b'-' {
                    return false;
                }
                let mut i = 1;
                while i < b.len() && matches!(b[i], b'n' | b'f') {
                    i += 1;
                }
                if exact {
                    i + 1 == b.len() && b[i] == b'p'
                } else {
                    i < b.len() && b[i] == b'p'
                }
            };
            if matches_wait_p(&self.word, false)
                || self.words.last().is_some_and(|w| matches_wait_p(w, true))
            {
                return Some(BashEval::Binding);
            }
            return None;
        }
        if command == "test" || command == "[" {
            if self.words.last().map(String::as_str) == Some("-v") {
                return Some(BashEval::Binding);
            }
            if ctx.dialect() != Dialect::Bash && self.words.last().map(String::as_str) == Some("-t") {
                return Some(BashEval::Arithmetic);
            }
        }
        None
    }

    fn finish_word(&mut self, ctx: &mut BashContext, outer: &mut Option<BashText>) {
        if !self.word_started {
            return;
        }
        if self.word.contains("PS4") {
            ctx.eval_sink = true;
        }
        let evaluation = self.word_evaluation(ctx);
        if ctx.dialect() != Dialect::Bash
            && (self.word.contains("NULLCMD")
                || ((self.assignment_word || evaluation == Some(BashEval::Binding))
                    && is_zsh_special_param_assign(&self.word)))
        {
            self.invalid.get_or_insert(OpaqueReason::DynamicExecution);
        }
        if let Some(eval) = evaluation {
            let text = BashText {
                word: self.word.clone(),
                literal: self.literal.clone(),
                output: self.output.clone(),
            };
            if bash_evaluates_expansion(&text, eval, ctx) {
                self.invalid.get_or_insert(OpaqueReason::DynamicExecution);
            }
        }
        if self.word != self.literal && self.command_word_index.is_some() {
            let builtin_idx = self.builtin_index(ctx);
            if let Some(b) = self.words.get(builtin_idx) {
                if matches!(b.as_str(), "declare" | "typeset" | "local") {
                    ctx.eval_sink = true;
                }
            }
        }
        if self.has_outer {
            if let Some(out) = outer.as_mut() {
                out.output.push(' ');
                out.output.push_str(&self.literal);
                out.output.push(' ');
                out.output.push_str(&self.output);
            }
        }
        let repeat_header = self
            .structures
            .last()
            .is_some_and(|s| s.kind == StructKind::Repeat && s.phase == StructPhase::Header);
        if !self.redirect_target && repeat_header {
            if let Some(s) = self.structures.last_mut() {
                s.phase = StructPhase::Do;
            }
        }
        if !self.redirect_target && !repeat_header {
            if !self.assignment_word && self.command_word_index.is_none() {
                self.command_word_index = Some(self.words.len());
            }
            self.command_start.get_or_insert(self.word_start);
            self.words.push(std::mem::take(&mut self.word));
            self.raw_words.push(self.input[self.word_start..self.word_end].to_owned());
        }
        if self.redirect_target {
            let raw = &self.input[self.word_start..self.word_end];
            if !self.dup_redirect || !is_dup_fd_target(raw) {
                self.has_file_redirect = true;
            }
            self.redirect_prefix_end.get_or_insert(self.word_end);
        }
        self.redirect_target = false;
        self.dup_redirect = false;
        self.here_string = false;
        self.word.clear();
        self.literal.clear();
        self.output.clear();
        self.word_started = false;
        self.assignment_word = false;
        self.assignment_head_unsafe = false;
    }

    fn finish_command(&mut self, ctx: &mut BashContext, outer: &mut Option<BashText>, boundary: bool, newline: bool) {
        self.finish_word(ctx, outer);
        if self.redirect_target {
            self.invalid.get_or_insert(OpaqueReason::InvalidRedirect);
        }
        self.redirect_target = false;
        if self.compound_end && !self.words.is_empty() {
            self.invalid.get_or_insert(OpaqueReason::InvalidStructure);
        }
        let name = self.command_word_index;
        let in_header = self.in_header();
        if let Some(n) = name {
            if self.words.get(n).is_none_or(|w| w.is_empty()) {
                self.invalid.get_or_insert(OpaqueReason::InvalidStructure);
            }
        }
        let mut owner_idx: Option<usize> = None;
        if let (Some(n), false) = (name, in_header) {
            let cmd_start = self.command_start.unwrap_or(0);
            let raw_slice = &self.input[cmd_start..self.word_end];
            let resource = raw_slice.trim_matches(|c| matches!(c, ' ' | '\t' | '\n')).to_owned();
            let is_decl = n == 0
                && !self.has_redirect
                && self.raw_words.first().is_some_and(|w| is_bash_declaration(w) && resource.starts_with(w));
            let redir_wc = self
                .redirect_word_count
                .filter(|&c| c < self.words.len())
                .map(|c| c - n);
            let cmd = Command {
                resource,
                words: self.words[n..].to_vec(),
                raw_words: self.raw_words[n..].to_vec(),
                word_ends: None,
                statement_head: None,
                declaration: is_decl.then_some(true),
                redirect_word_count: redir_wc,
                redirect_prefix_end: None,
            };
            owner_idx = Some(self.commands.len());
            self.commands.push(cmd);

            let builtin = self.builtin_index(ctx);
            let builtin_name = self.words.get(builtin).map(String::as_str);
            let builtin_args = if builtin + 1 <= self.words.len() {
                &self.words[builtin + 1..]
            } else {
                &[]
            };
            if builtin_name == Some("eval") {
                ctx.eval_sink = true;
            }
            if builtin_name == Some("set")
                && builtin_args.iter().any(|w| has_short_flag(w, b'k') || w == "keyword")
            {
                self.invalid.get_or_insert(OpaqueReason::DynamicExecution);
            }
            if builtin_name == Some("alias") && builtin_args.iter().any(|w| w.contains('=')) {
                self.invalid.get_or_insert(OpaqueReason::DynamicExecution);
            }
            if ctx.dialect() != Dialect::Bash
                && (builtin_name == Some("emulate")
                    || ((builtin_name == Some("setopt")
                        || builtin_name == Some("unsetopt")
                        || (builtin_name == Some("set") && builtin_args.iter().any(|w| has_flag_o(w))))
                        && builtin_args.iter().any(|w| is_zsh_unsafe_option(w))))
            {
                self.invalid.get_or_insert(OpaqueReason::DynamicExecution);
            }
            if ctx.dialect() != Dialect::Zsh
                && builtin_name == Some("compgen")
                && builtin_args.iter().any(|w| w.starts_with('-') && w.contains(['C', 'F']))
            {
                self.invalid.get_or_insert(OpaqueReason::DynamicExecution);
            }
            if builtin_name.is_some_and(is_bash_binding_builtin) {
                for hd in &mut self.heredocs {
                    hd.binding = true;
                }
            }
        } else if name.is_none()
            && !in_header
            && self.command_start.is_some()
            && (self.has_file_redirect || (self.has_redirect && !self.compound_end))
        {
            let cmd_start = self.command_start.unwrap();
            let raw_span = &self.input[cmd_start..self.word_end];
            let leading = raw_span.bytes().take_while(|b| matches!(b, b' ' | b'\t' | b'\n')).count();
            let resource = raw_span[leading..].trim_end_matches([' ', '\t', '\n']).to_owned();
            if !resource.is_empty() {
                let res_utf16_len = utf16_len(&resource);
                let prefix_end_utf16 = match self.redirect_prefix_end {
                    Some(rpe) => {
                        let byte_off = rpe.saturating_sub(cmd_start + leading).min(resource.len());
                        byte_to_utf16(&resource, byte_off).max(1).min(res_utf16_len)
                    }
                    None => res_utf16_len,
                };
                // Find byte end corresponding to prefix_end_utf16
                let byte_end = utf16_prefix_byte_len(&resource, prefix_end_utf16);
                let prefix_token = resource[..byte_end].to_owned();
                owner_idx = Some(self.commands.len());
                self.commands.push(Command {
                    resource,
                    words: vec![prefix_token.clone()],
                    raw_words: vec![prefix_token],
                    word_ends: None,
                    statement_head: None,
                    declaration: None,
                    redirect_word_count: None,
                    redirect_prefix_end: Some(prefix_end_utf16),
                });
            }
        }

        for hd in &mut self.heredocs {
            if let (Some(idx), true, false) = (owner_idx, newline, hd.owned) {
                hd.command_idx = Some(idx);
                hd.start = self.command_start;
            }
            hd.owned = true;
        }
        if boundary && self.words.is_empty() && !self.has_redirect && !self.compound_end && !in_header {
            self.invalid.get_or_insert(OpaqueReason::InvalidStructure);
        }
        if let Some(limit) = self.ampersand_redirect_words {
            if self.words.len() > limit {
                self.invalid.get_or_insert(OpaqueReason::InvalidRedirect);
            }
        }
        self.commands.append(&mut self.nested_commands);
        if !in_header && (!self.words.is_empty() || self.has_redirect) {
            self.bash_statement();
        }
        self.words.clear();
        self.raw_words.clear();
        self.command_word_index = None;
        self.command_start = None;
        self.dup_redirect = false;
        self.has_redirect = false;
        self.has_file_redirect = false;
        self.redirect_word_count = None;
        self.redirect_prefix_end = None;
        self.ampersand_redirect_words = None;
        self.compound_end = false;
        self.dangling = false;
    }

    fn end_list(&mut self, ctx: &mut BashContext, outer: &mut Option<BashText>) -> bool {
        if self.pending() {
            self.finish_command(ctx, outer, false, true);
        }
        !self.dangling
    }

    fn close_list(mut self, ctx: &mut BashContext, outer: &mut Option<BashText>, end: usize) -> BashOutcome {
        if !self.end_list(ctx, outer) {
            return BashOutcome::Opaque(OpaqueReason::InvalidStructure);
        }
        if let Some(reason) = self.invalid {
            return BashOutcome::Opaque(reason);
        }
        if !self.structures.is_empty() {
            return BashOutcome::Opaque(OpaqueReason::CompoundCommand);
        }
        BashOutcome::Scanned { commands: self.commands, end }
    }
}

fn utf16_prefix_byte_len(s: &str, units: usize) -> usize {
    if s.is_ascii() {
        return units.min(s.len());
    }
    let mut u = 0;
    for (idx, ch) in s.char_indices() {
        if u >= units {
            return idx;
        }
        u += ch.len_utf16();
    }
    s.len()
}

fn is_exec_a_flag(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 2 && b[0] == b'-' && b[1..b.len() - 1].iter().all(|c| matches!(c, b'c' | b'l')) && b[b.len() - 1] == b'a'
}

fn has_compound_assign(w: &str) -> bool {
    let bytes = w.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let eq_pos = if b == b'+' && bytes.get(i + 1) == Some(&b'=') {
            Some(i + 2)
        } else if b == b'=' {
            Some(i + 1)
        } else {
            None
        };
        if let Some(p) = eq_pos {
            if matches!(bytes.get(p), Some(b'(') | Some(b'$') | Some(b'`')) {
                return true;
            }
        }
    }
    false
}

fn is_dup_fd_target(s: &str) -> bool {
    if s == "-" {
        return true;
    }
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let end = if b[b.len() - 1] == b'-' { b.len() - 1 } else { b.len() };
    end > 0 && b[..end].iter().all(|c| c.is_ascii_digit())
}

fn has_short_flag(w: &str, target: u8) -> bool {
    let b = w.as_bytes();
    b.len() >= 2 && b[0] == b'-' && b[1..].iter().all(|c| c.is_ascii_alphanumeric()) && b[1..].contains(&target)
}

fn has_flag_o(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 2 && matches!(b[0], b'-' | b'+') && {
        let mut i = 1;
        while i < b.len() && b[i].is_ascii_alphanumeric() {
            if b[i] == b'o' {
                return true;
            }
            i += 1;
        }
        false
    }
}

fn is_zsh_unsafe_option(w: &str) -> bool {
    let b = w.as_bytes();
    if b.len() >= 2 && b[0] == b'-' && b[1..].iter().all(|c| c.is_ascii_alphanumeric()) && b[1..].contains(&b'm') {
        return true;
    }
    let stripped = if b.len() >= 2 && matches!(b[0], b'-' | b'+') {
        let mut i = 1;
        let mut found = None;
        while i < b.len() && b[i].is_ascii_alphanumeric() {
            if matches!(b[i], b'o' | b'O') {
                found = Some(&w[i + 1..]);
                break;
            }
            i += 1;
        }
        found.unwrap_or(w)
    } else {
        w
    };
    let norm: String = stripped
        .chars()
        .filter(|&c| c != '_' && c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let rest = norm.strip_prefix("no").unwrap_or(&norm);
    matches!(rest, "globsubst" | "kshglob" | "promptsubst" | "promptvars" | "aliases")
}

fn is_zsh_special_param_assign(w: &str) -> bool {
    let mut s = w;
    if let Some(rest) = s.strip_prefix('-') {
        let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        if let Some(after_v) = trimmed.strip_prefix('v') {
            s = after_v;
        }
    }
    let prefixes = [
        "dis_functions",
        "functions",
        "dis_galiases",
        "galiases",
        "dis_saliases",
        "saliases",
        "dis_aliases",
        "aliases",
        "options",
        "commands",
    ];
    for p in prefixes {
        if let Some(rest) = s.strip_prefix(p) {
            return rest.is_empty() || rest.starts_with('=') || rest.starts_with("+=") || rest.starts_with('[');
        }
    }
    false
}

fn is_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && (b[0].is_ascii_alphabetic() || b[0] == b'_') && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn is_ident_plus(s: &str) -> bool {
    let core = s.strip_suffix('+').unwrap_or(s);
    is_ident(core)
}

fn is_fd_prefix(s: &str) -> bool {
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
        return true;
    }
    s.starts_with('{') && s.ends_with('}') && s.len() >= 3 && is_ident(&s[1..s.len() - 1])
}

#[inline]
fn char_at(s: &str, idx: usize) -> Option<(char, usize)> {
    s.get(idx..)?.chars().next().map(|c| (c, c.len_utf8()))
}

fn scan_bash(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    close: Option<&str>,
    shared_heredocs: &mut Vec<BashHeredoc>,
    outer: &mut Option<BashText>,
) -> BashOutcome {
    if depth > MAX_SUBSTITUTION_DEPTH || ctx.remaining < 0 {
        return BashOutcome::Opaque(OpaqueReason::InvalidStructure);
    }
    let has_shared_heredocs = close.is_some() && !shared_heredocs.is_empty() || close == Some("}") || close == Some(")");
    let initial_heredocs = if close.is_some() {
        std::mem::take(shared_heredocs)
    } else {
        Vec::new()
    };
    let mut state = BashState::new(input, start, initial_heredocs, outer.is_some());
    let bytes = input.as_bytes();
    let mut index = start;

    let restore_heredocs = |state: &mut BashState<'_>, shared: &mut Vec<BashHeredoc>, is_group: bool| {
        if is_group {
            *shared = std::mem::take(&mut state.heredocs);
        }
    };
    let _ = has_shared_heredocs;
    let is_group = close == Some("}") || close == Some(")");

    while index < bytes.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return BashOutcome::Opaque(OpaqueReason::InvalidStructure);
        }
        let b = bytes[index];
        if b == b'\\' && bytes.get(index + 1) == Some(&b'\n') {
            index += 2;
            continue;
        }
        if !state.word_started {
            state.word_start = index;
            if b == b' ' || b == b'\t' {
                index += 1;
                continue;
            }
            if b == b'}'
                && state.words.is_empty()
                && !state.redirect_target
                && matches!(close, Some("}") | Some("nofork"))
                && state.structures.is_empty()
                && (is_group || state.heredocs.is_empty())
                && (close == Some("nofork") || brace_close_ahead(bytes, index + 1))
            {
                let mut hds = std::mem::take(&mut state.heredocs);
                let out = state.close_list(ctx, outer, index);
                if is_group {
                    *shared_heredocs = hds;
                } else {
                    hds.clear();
                }
                return out;
            }
            if b == b'}' {
                return BashOutcome::Opaque(if state.structures.is_empty() {
                    OpaqueReason::InvalidStructure
                } else {
                    OpaqueReason::CompoundCommand
                });
            }
            match scan_bash_command_start(&mut state, index, depth, ctx) {
                Ok(Some(end_idx)) => {
                    index = end_idx + 1;
                    continue;
                }
                Ok(None) => {}
                Err(reason) => return BashOutcome::Opaque(reason),
            }
        }
        if b == b'\\' && index + 1 >= bytes.len() {
            return BashOutcome::Opaque(OpaqueReason::UnterminatedEscape);
        }
        if !state.assignment_word
            && (matches!(b, b'\'' | b'"' | b'\\')
                || (b == b'$' && matches!(bytes.get(index + 1), Some(b'\'') | Some(b'"'))))
        {
            state.assignment_head_unsafe = true;
        }
        let in_case_pattern = state.structures.last().is_some_and(|s| s.phase == StructPhase::Pattern);
        let array = (b == b'=' || b == b'(')
            && state.assignment_word
            && state.word.len() > 1
            && state.word.ends_with('=')
            && !state.word.ends_with("==")
            && (state.command_word_index.is_none()
                || self_raw_at_cmd(&state).is_some_and(is_bash_assignment_declaration));
        if b == b'=' && (!state.word_started || array) && bytes.get(index + 1) == Some(&b'(') {
            let mut nested = std::mem::take(&mut state.nested_commands);
            let res = scan_bash_nested(input, index + 2, depth, ctx, &mut nested, ")", None);
            state.nested_commands = nested;
            let end = match res {
                Ok(e) => e,
                Err(r) => return BashOutcome::Opaque(r),
            };
            state.word_started = true;
            state.word.push_str(&input[index..end + 1]);
            index = end + 1;
            state.word_end = index;
            continue;
        }
        if matches!(b, b'\\' | b'$' | b'\'' | b'"' | b'`' | b'<' | b'>') {
            let allow_bracket = !state.assignment_word
                && state.command_word_index.is_some()
                && !state.raw_words.first().is_some_and(|w| is_bash_declaration(w));
            let mut text = BashText {
                word: std::mem::take(&mut state.word),
                literal: std::mem::take(&mut state.literal),
                output: std::mem::take(&mut state.output),
            };
            let mut nested = std::mem::take(&mut state.nested_commands);
            let unit = scan_bash_unit(
                input,
                index,
                depth,
                ctx,
                &mut nested,
                TextMode::Word,
                allow_bracket,
                Some(&mut text),
            );
            state.word = text.word;
            state.literal = text.literal;
            state.output = text.output;
            state.nested_commands = nested;
            match unit {
                Ok(Some(u)) => {
                    state.word_started = true;
                    index = u + 1;
                    state.word_end = index;
                    continue;
                }
                Ok(None) => {}
                Err(r) => return BashOutcome::Opaque(r),
            }
        }
        if b == b'['
            && !in_case_pattern
            && !state.assignment_word
            && !state.assignment_head_unsafe
            && state.command_word_index.is_none()
            && is_ident(&state.word)
        {
            let mut subscript = Vec::new();
            let end = match scan_bash_subscript(input, index + 1, depth, ctx, &mut subscript, SPAN_ASSIGNMENT_SUBSCRIPT, None) {
                Ok(e) => e,
                Err(r) => return BashOutcome::Opaque(r),
            };
            let assign = match bash_operator(input, end + 1, &["+=", "="]) {
                Ok(op) => op,
                Err(r) => return BashOutcome::Opaque(r),
            };
            if assign.is_some() {
                if ctx.dialect() == Dialect::Posix && input[index + 1..end].contains(['$', '`']) {
                    return BashOutcome::Opaque(OpaqueReason::InvalidStructure);
                }
                state.nested_commands.extend(subscript);
                state.assignment_word = true;
                state.word.push_str(&input[index..end + 1]);
                index = end + 1;
                state.word_end = index;
                continue;
            }
        }
        if b == b'('
            && (array
                || ((in_case_pattern || ctx.dialect() == Dialect::Bash)
                    && state.word.as_bytes().last().is_some_and(|c| matches!(c, b'?' | b'*' | b'+' | b'@' | b'!'))))
        {
            let mode_array = array;
            let mut nested = std::mem::take(&mut state.nested_commands);
            let end = match scan_bash_array_or_pattern(input, index, depth + 1, ctx, &mut nested, mode_array) {
                Ok(e) => e,
                Err(r) => return BashOutcome::Opaque(r),
            };
            state.nested_commands = nested;
            if bash_crosses_heredoc(&state, index, end) {
                return BashOutcome::Opaque(OpaqueReason::Heredoc);
            }
            if array && end + 1 < bytes.len() && !matches!(bytes[end + 1], b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b')') {
                return BashOutcome::Opaque(OpaqueReason::InvalidStructure);
            }
            state.word_started = true;
            state.word.push_str(&input[index..end + 1]);
            index = end + 1;
            state.word_end = index;
            continue;
        }
        if b == b'#' && !state.word_started {
            if let Some(nl) = memchr::memchr(b'\n', &bytes[index..]) {
                index += nl;
                continue;
            } else {
                break;
            }
        }
        if matches!(b, b'<' | b'>' | b'&' | b'|' | b';' | b'\n') {
            match scan_bash_operator_or_separator(&mut state, index, depth, ctx, outer) {
                Ok(next_idx) => {
                    index = next_idx;
                    continue;
                }
                Err(r) => return BashOutcome::Opaque(r),
            }
        }
        if in_case_pattern && b == b')' {
            state.finish_word(ctx, outer);
            continue;
        }
        if b == b')' {
            if close != Some(")") || !state.structures.is_empty() || (!is_group && !state.heredocs.is_empty()) {
                return BashOutcome::Opaque(OpaqueReason::CompoundCommand);
            }
            restore_heredocs(&mut state, shared_heredocs, is_group);
            return state.close_list(ctx, outer, index);
        }
        if b == b'('
            && ctx.dialect() == Dialect::Zsh
            && state.word_started
            && !in_case_pattern
        {
            if let Some(end) = match_zsh_glob_qualifier(bytes, index) {
                state.append(&input[index..end + 1]);
                index = end + 1;
                state.word_end = index;
                continue;
            }
        }
        if b == b'(' {
            return BashOutcome::Opaque(if state.word_started {
                OpaqueReason::DynamicExecution
            } else {
                OpaqueReason::CompoundCommand
            });
        }
        let (ch, ch_len) = match char_at(input, index) {
            Some(v) => v,
            None => break,
        };
        if is_js_whitespace(ch) && !matches!(b, b' ' | b'\t' | b'\n') {
            return BashOutcome::Opaque(OpaqueReason::InvalidStructure);
        }
        if b == b' ' || b == b'\t' {
            state.finish_word(ctx, outer);
            index += 1;
            continue;
        }
        state.word_started = true;
        if b == b'=' && !state.assignment_word && !state.assignment_head_unsafe && is_ident_plus(&state.word) {
            state.assignment_word = true;
        }
        state.append(&input[index..index + ch_len]);
        index += ch_len;
        state.word_end = index;
    }

    if let Some(c) = close {
        return BashOutcome::Opaque(if c == ")" {
            OpaqueReason::CommandSubstitution
        } else {
            OpaqueReason::InvalidStructure
        });
    }
    if !state.heredocs.is_empty() {
        return BashOutcome::Opaque(OpaqueReason::Heredoc);
    }
    state.close_list(ctx, outer, input.len())
}

fn self_raw_at_cmd<'a>(state: &'a BashState<'a>) -> Option<&'a str> {
    let idx = state.command_word_index?;
    state.raw_words.get(idx).map(String::as_str)
}

fn match_zsh_glob_qualifier(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'(' {
        return None;
    }
    let mut i = start + 1;
    let mut count = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b')' {
            if count == 0 {
                return None;
            }
            let after = skip_continuations(bytes, i + 1);
            if after >= bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b')') {
                return Some(i);
            }
            return None;
        }
        count += 1;
        if matches!(
            b,
            b'/' | b'F' | b'.' | b'@' | b'=' | b'*' | b'r' | b'w' | b'x' | b'A' | b'I' | b'E' | b'R'
                | b'W' | b's' | b'S' | b't' | b'U' | b'G' | b'^' | b'M' | b'T' | b'N' | b'D' | b'n' | b'-' | b','
        ) {
            i += 1;
        } else if matches!(b, b'o' | b'O') && i + 1 < bytes.len() && matches!(bytes[i + 1], b'n' | b'L' | b'l' | b'a' | b'm' | b'c' | b'd' | b'N') {
            i += 2;
        } else if matches!(b, b'a' | b'm' | b'c') {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b'M' | b'w' | b'h' | b'm' | b's' | b'd') {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'-' | b'+') {
                i += 1;
            }
            let d = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == d {
                return None;
            }
        } else if b == b'L' {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b'k' | b'K' | b'm' | b'M' | b'p' | b'P' | b'g' | b'G' | b't' | b'T') {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'-' | b'+') {
                i += 1;
            }
            let d = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == d {
                return None;
            }
        } else if matches!(b, b'l' | b'Y') {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b'-' | b'+') {
                i += 1;
            }
            let d = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == d {
                return None;
            }
        } else if b == b'[' {
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b'-' | b'+') {
                i += 1;
            }
            let d = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == d {
                return None;
            }
            if i < bytes.len() && bytes[i] == b',' {
                i += 1;
                if i < bytes.len() && matches!(bytes[i], b'-' | b'+') {
                    i += 1;
                }
                let d2 = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == d2 {
                    return None;
                }
            }
            if i >= bytes.len() || bytes[i] != b']' {
                return None;
            }
            i += 1;
        } else {
            return None;
        }
    }
    None
}

/// Returns the NEXT loop index (caller assigns `index = next_idx` without adding 1).
fn scan_bash_operator_or_separator(
    state: &mut BashState<'_>,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
    outer: &mut Option<BashText>,
) -> Result<usize, OpaqueReason> {
    let input = state.input;
    let bytes = input.as_bytes();
    let ch = bytes[index];
    let redirect = if matches!(ch, b'<' | b'>' | b'&') {
        bash_operator(input, index, BASH_REDIRECTS)?
    } else {
        None
    };
    if let Some(redir) = redirect {
        if state.structures.last().is_some_and(|s| s.kind == StructKind::Case && s.phase != StructPhase::Body) {
            return Err(OpaqueReason::InvalidRedirect);
        }
        state.has_redirect = true;
        state.command_start.get_or_insert(state.word_start);
        if state.redirect_target {
            state.invalid.get_or_insert(OpaqueReason::InvalidRedirect);
        }
        let fd_prefix = state.word_started && !state.assignment_head_unsafe && is_fd_prefix(&state.word);
        if fd_prefix {
            state.word.clear();
            state.literal.clear();
            state.output.clear();
            state.word_started = false;
        } else {
            state.finish_word(ctx, outer);
        }
        if redir.starts_with('&') && ctx.dialect() == Dialect::Posix {
            state.ampersand_redirect_words.get_or_insert(state.words.len());
        }
        if state.redirect_word_count.is_none() && state.command_word_index.is_some() {
            state.redirect_word_count = Some(state.words.len());
        }
        if redir == "<<" || redir == "<<-" {
            let (delim, delim_end) = bash_heredoc_delimiter(input, index + redir.len(), redir == "<<-", ctx.dialect())
                .ok_or(OpaqueReason::InvalidRedirect)?;
            state.has_file_redirect = true;
            let next_b = bytes.get(index + redir.len()).copied();
            let pref = if matches!(next_b, Some(b' ') | Some(b'\t')) {
                index + redir.len()
            } else {
                delim_end + 1
            };
            state.redirect_prefix_end.get_or_insert(pref);
            state.heredocs.push(delim);
            state.word_end = delim_end + 1;
            state.redirect_target = false;
            state.dup_redirect = false;
            return Ok(delim_end + 1);
        }
        if matches!(bytes.get(index + redir.len()), Some(b' ') | Some(b'\t') | Some(b'\n')) {
            state.redirect_prefix_end.get_or_insert(index + redir.len());
        }
        state.redirect_target = true;
        state.dup_redirect = redir == "<&" || redir == ">&";
        state.here_string = redir == "<<<";
        return Ok(index + redir.len());
    }

    if state.structures.last().is_some_and(|s| s.phase == StructPhase::Pattern) && ch == b'|' {
        state.finish_word(ctx, outer);
        return Ok(index);
    }

    let case_body = state.structures.last().is_some_and(|s| s.kind == StructKind::Case && s.phase == StructPhase::Body);
    let ops = match (ctx.dialect(), case_body) {
        (Dialect::Zsh, true) => ZSH_CASE_OPERATORS,
        (Dialect::Zsh, false) => ZSH_LIST_OPERATORS,
        (_, true) => BASH_CASE_OPERATORS,
        (_, false) => BASH_LIST_OPERATORS,
    };
    let op = bash_operator(input, index, ops)?;
    let sep = op.unwrap_or(&input[index..index + 1]);
    if case_body && sep.starts_with(';') && sep.len() > 1 {
        if !state.end_list(ctx, outer) {
            return Err(OpaqueReason::InvalidStructure);
        }
        if let Some(s) = state.structures.last_mut() {
            s.phase = StructPhase::Pattern;
            s.pattern_started = false;
        }
        return Ok(index + sep.len());
    }
    if let Some(s) = state.structures.last() {
        if s.kind == StructKind::Case && matches!(s.phase, StructPhase::Header | StructPhase::Pattern) {
            if sep != "\n" {
                return Err(OpaqueReason::CompoundCommand);
            }
            if s.phase == StructPhase::Pattern && (state.word_started || !state.words.is_empty()) {
                return Err(OpaqueReason::CompoundCommand);
            }
            state.finish_word(ctx, outer);
            let end = read_bash_heredocs(state, index, depth, ctx)?;
            return Ok(end + 1);
        }
        if matches!(s.kind, StructKind::For | StructKind::Repeat)
            && matches!(s.phase, StructPhase::Header | StructPhase::Do)
        {
            if sep != ";" && sep != "\n" {
                return Err(OpaqueReason::CompoundCommand);
            }
            if s.phase == StructPhase::Header && !s.saw_in && !state.word_started && state.words.is_empty() {
                return Err(OpaqueReason::CompoundCommand);
            }
        }
    }
    if sep == "\n" && !state.pending() {
        let end = read_bash_heredocs(state, index, depth, ctx)?;
        return Ok(end + 1);
    }
    if sep == ";" && ctx.dialect() == Dialect::Zsh && !state.pending() && !state.dangling {
        return Ok(index + 1);
    }
    state.finish_command(ctx, outer, true, sep == "\n");
    if let Some(s) = state.structures.last_mut() {
        if s.kind == StructKind::For && s.phase == StructPhase::Header {
            s.phase = StructPhase::Do;
        }
    }
    state.dangling = !(sep == ";" || sep == "\n" || (sep.starts_with('&') && sep != "&&"));
    if sep == "\n" && !state.heredocs.is_empty() {
        return Ok(index);
    }
    Ok(index + sep.len())
}

fn read_bash_heredocs(state: &mut BashState<'_>, index: usize, depth: usize, ctx: &mut BashContext) -> Result<usize, OpaqueReason> {
    let mut end = index;
    let heredocs = std::mem::take(&mut state.heredocs);
    for hd in heredocs {
        let (source, body_end) = bash_heredoc(state.input, end + 1, &hd).ok_or(OpaqueReason::Heredoc)?;
        if let (Some(cmd_idx), Some(start)) = (hd.command_idx, hd.start) {
            if let Some(cmd) = state.commands.get_mut(cmd_idx) {
                cmd.resource = state.input[start..body_end].trim().to_owned();
            }
        }
        let mut text = if hd.quoted {
            BashText { word: source.clone(), literal: source.clone(), output: String::new() }
        } else {
            BashText::default()
        };
        if !hd.quoted {
            scan_bash_span(&source, 0, depth, ctx, &mut state.commands, SPAN_HEREDOC, true, Some(&mut text))?;
        }
        if hd.binding {
            bash_evaluates_expansion(&text, BashEval::Deferred, ctx);
        }
        end = body_end;
    }
    Ok(end)
}

fn bash_crosses_heredoc(state: &BashState<'_>, start: usize, end: usize) -> bool {
    !state.heredocs.is_empty() && state.input[start..end].contains('\n')
}

fn scan_bash_command_start(
    state: &mut BashState<'_>,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> Result<Option<usize>, OpaqueReason> {
    let input = state.input;
    let bytes = input.as_bytes();
    let ch = bytes[index];
    if let Some(s) = state.structures.last_mut() {
        if s.phase == StructPhase::Pattern && !s.pattern_started && state.words.is_empty() && ch == b'(' {
            s.pattern_started = true;
            return Ok(Some(index));
        }
        if s.phase == StructPhase::Pattern && ch == b'|' {
            if state.words.is_empty() {
                return Err(OpaqueReason::CompoundCommand);
            }
            let mut dummy = None;
            state.finish_word(ctx, &mut dummy);
            if let Some(s) = state.structures.last_mut() {
                s.pattern_started = true;
            }
            return Ok(Some(index));
        }
        if s.phase == StructPhase::Pattern && ch == b')' {
            if state.words.is_empty() {
                return Err(OpaqueReason::CompoundCommand);
            }
            let mut dummy = None;
            state.finish_command(ctx, &mut dummy, false, false);
            if let Some(s) = state.structures.last_mut() {
                s.phase = StructPhase::Body;
                s.count = 0;
            }
            return Ok(Some(index));
        }
        if s.kind == StructKind::For && s.phase == StructPhase::Header && ch == b'(' && bytes.get(index + 1) != Some(&b'(') {
            let mut nested = std::mem::take(&mut state.nested_commands);
            let end = scan_bash_array_or_pattern(input, index, depth + 1, ctx, &mut nested, true)?;
            state.nested_commands = nested;
            if bash_crosses_heredoc(state, index, end) {
                return Err(OpaqueReason::Heredoc);
            }
            let mut dummy = None;
            state.finish_command(ctx, &mut dummy, false, false);
            if let Some(s) = state.structures.last_mut() {
                s.phase = StructPhase::Do;
                s.parenthesized = true;
            }
            if !do_ahead(bytes, end + 1) {
                state.structures.pop();
            }
            return Ok(Some(end));
        }
        if s.kind == StructKind::Repeat && s.phase == StructPhase::Do && !matches!(ch, b'\n' | b'#' | b';') {
            if match_token(bytes, index) != Some(b"do") {
                state.structures.pop();
            }
        }
    }

    if let Some(kw_step) = scan_bash_keyword(state, index, depth, ctx)? {
        return Ok(Some(kw_step));
    }
    if state.structures.last().is_some_and(|s| s.kind == StructKind::For && s.phase == StructPhase::Do)
        && !matches!(ch, b'\n' | b'#' | b';')
    {
        if ch != b'{' || !space_continuation_ahead(bytes, index + 1) {
            return Err(OpaqueReason::CompoundCommand);
        }
        state.structures.pop();
    }

    let at_start = state.at_command_start();
    let fn_len = if at_start && ch == b'(' { bash_function_head_length(input, index) } else { 0 };
    if fn_len > 0 {
        return Ok(Some(index + fn_len - 1));
    }
    if at_start && ch == b'!' && negation_ahead(bytes, index + 1) {
        return Ok(Some(index));
    }
    let for_header = state.structures.last().is_some_and(|s| s.kind == StructKind::For && s.phase == StructPhase::Header);
    let compound_open = if (at_start || for_header) && matches!(ch, b'(' | b'[') {
        bash_operator(input, index, &["((", "[["])?
    } else {
        None
    };
    if compound_open == Some("((") {
        if for_header && !state.words.is_empty() {
            return Err(OpaqueReason::CompoundCommand);
        }
        let span = if for_header { SPAN_FOR_ARITHMETIC } else { SPAN_ARITHMETIC };
        let mut cmds = std::mem::take(&mut state.commands);
        let arith_res = scan_bash_arithmetic(input, index + 2, depth, ctx, &mut cmds, span);
        state.commands = cmds;
        match arith_res {
            Ok(Some(end)) => {
                if bash_crosses_heredoc(state, index, end) {
                    return Err(OpaqueReason::Heredoc);
                }
                if !for_header && ctx.dialect() == Dialect::Posix {
                    let mut dummy_hd = Vec::new();
                    let mut dummy_out = None;
                    match scan_bash(input, index + 1, depth + 1, ctx, Some(")"), &mut dummy_hd, &mut dummy_out) {
                        BashOutcome::Opaque(r) => return Err(r),
                        BashOutcome::Scanned { commands, end: sub_end } => {
                            if sub_end != end {
                                return Err(OpaqueReason::CompoundCommand);
                            }
                            let seen: HashSet<String> = state.commands.iter().map(bash_command_key).collect();
                            for c in commands {
                                if !seen.contains(&bash_command_key(&c)) {
                                    state.commands.push(c);
                                }
                            }
                        }
                    }
                }
                if for_header {
                    if let Some(s) = state.structures.last_mut() {
                        s.phase = StructPhase::Do;
                        s.saw_in = true;
                    }
                } else {
                    state.bash_statement();
                    state.compound_end = true;
                }
                return Ok(Some(end));
            }
            Ok(None) => {
                if for_header {
                    return Err(OpaqueReason::InvalidStructure);
                }
            }
            Err(r) => return Err(r),
        }
    }
    if at_start && (ch == b'(' || (ch == b'{' && space_continuation_ahead(bytes, index + 1))) {
        let close_tok = if ch == b'{' { "}" } else { ")" };
        let mut hds = std::mem::take(&mut state.heredocs);
        let mut dummy = None;
        let group = scan_bash(input, index + 1, depth + 1, ctx, Some(close_tok), &mut hds, &mut dummy);
        state.heredocs = hds;
        match group {
            BashOutcome::Opaque(r) => return Err(r),
            BashOutcome::Scanned { commands, end } => {
                if input[index + 1..end].trim().is_empty() {
                    return Err(OpaqueReason::InvalidStructure);
                }
                state.commands.extend(commands);
                state.bash_statement();
                state.compound_end = true;
                return Ok(Some(end));
            }
        }
    }
    if at_start && compound_open == Some("[[") && space_continuation_ahead(bytes, index + 2) {
        let mut cmds = std::mem::take(&mut state.commands);
        let end = scan_bash_conditional(input, index + 2, depth, ctx, &mut cmds)?;
        state.commands = cmds;
        if bash_crosses_heredoc(state, index, end) {
            return Err(OpaqueReason::Heredoc);
        }
        state.bash_statement();
        state.compound_end = true;
        return Ok(Some(end));
    }
    Ok(None)
}

fn bash_command_key(cmd: &Command) -> String {
    serde_json::to_string(&(&cmd.resource, &cmd.words)).unwrap_or_default()
}

fn scan_bash_keyword(
    state: &mut BashState<'_>,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> Result<Option<usize>, OpaqueReason> {
    let input = state.input;
    let bytes = input.as_bytes();
    let ch = bytes[index];
    if !(ch.is_ascii_alphabetic() || ch == b'_') {
        return Ok(None);
    }
    let token = match_token(bytes, index)
        .and_then(|t| std::str::from_utf8(t).ok())
        .unwrap_or("");
    let end = index + token.len().saturating_sub(1);
    if !token.is_empty() {
        if let Some(s) = state.structures.last() {
            if s.kind == StructKind::Case && s.phase == StructPhase::Header && token == "in" {
                if state.words.len() != 1 || state.has_redirect {
                    return Err(OpaqueReason::CompoundCommand);
                }
                let mut dummy = None;
                state.finish_command(ctx, &mut dummy, false, false);
                if let Some(s) = state.structures.last_mut() {
                    s.phase = StructPhase::Pattern;
                    s.pattern_started = false;
                }
                return Ok(Some(end));
            }
            if s.kind == StructKind::For
                && matches!(s.phase, StructPhase::Header | StructPhase::Do)
                && !s.saw_in
                && !s.parenthesized
                && token == "in"
                && (s.phase == StructPhase::Do || !state.words.is_empty())
            {
                if let Some(s) = state.structures.last_mut() {
                    s.saw_in = true;
                    s.phase = StructPhase::Header;
                }
                return Ok(Some(end));
            }
            if s.phase == StructPhase::Pattern && !s.pattern_started && state.words.is_empty() && token == "esac" {
                state.structures.pop();
                state.bash_statement();
                state.compound_end = true;
                return Ok(Some(end));
            }
            if s.kind == StructKind::For
                && s.phase == StructPhase::Header
                && !s.saw_in
                && state.words.len() == 1
                && !state.has_redirect
                && token == "do"
            {
                let mut dummy = None;
                state.finish_command(ctx, &mut dummy, false, false);
                if let Some(s) = state.structures.last_mut() {
                    s.phase = StructPhase::Do;
                }
            }
        }

        let in_header = state.in_header();
        if matches!(token, "then" | "elif" | "else" | "fi" | "do" | "done" | "esac")
            && state.words.is_empty()
            && !state.redirect_target
            && (!in_header || (token == "do" && state.structures.last().is_some_and(|s| s.phase == StructPhase::Do)))
        {
            let mut dummy = None;
            if (state.has_redirect && ctx.dialect() != Dialect::Zsh)
                || !state.end_list(ctx, &mut dummy)
                || state.structures.is_empty()
            {
                return Err(OpaqueReason::CompoundCommand);
            }
            let s = state.structures.last_mut().unwrap();
            match token {
                "then" => {
                    if s.kind != StructKind::If || s.phase != StructPhase::Condition || s.count == 0 {
                        return Err(OpaqueReason::CompoundCommand);
                    }
                    s.phase = StructPhase::Body;
                    s.count = 0;
                    return Ok(Some(end));
                }
                "elif" | "else" => {
                    if s.kind != StructKind::If || s.phase != StructPhase::Body || s.count == 0 || s.saw_else {
                        return Err(OpaqueReason::CompoundCommand);
                    }
                    s.phase = if token == "elif" { StructPhase::Condition } else { StructPhase::Body };
                    s.saw_else = token == "else";
                    s.count = 0;
                    return Ok(Some(end));
                }
                "do" => {
                    if !matches!(s.kind, StructKind::For | StructKind::While | StructKind::Until | StructKind::Repeat)
                        || !matches!(s.phase, StructPhase::Condition | StructPhase::Do)
                        || (!matches!(s.kind, StructKind::For | StructKind::Repeat) && s.count == 0)
                    {
                        return Err(OpaqueReason::CompoundCommand);
                    }
                    s.phase = StructPhase::Body;
                    s.count = 0;
                    return Ok(Some(end));
                }
                _ => {
                    let bad = (token == "fi"
                        && (s.kind != StructKind::If || s.phase != StructPhase::Body || s.count == 0))
                        || (token == "done"
                            && (!matches!(
                                s.kind,
                                StructKind::For | StructKind::While | StructKind::Until | StructKind::Repeat
                            ) || s.phase != StructPhase::Body
                                || s.count == 0))
                        || (token == "esac" && (s.kind != StructKind::Case || s.phase == StructPhase::Header));
                    if bad {
                        return Err(OpaqueReason::CompoundCommand);
                    }
                    state.structures.pop();
                    state.bash_statement();
                    state.compound_end = true;
                    return Ok(Some(end));
                }
            }
        }
    }

    if !state.at_command_start() {
        return Ok(None);
    }
    let def_len = bash_function_head_length(input, index);
    if def_len > 0 {
        return Ok(Some(index + def_len - 1));
    }
    let kind = match token {
        "if" => Some(StructKind::If),
        "while" => Some(StructKind::While),
        "until" => Some(StructKind::Until),
        "for" | "select" => Some(StructKind::For),
        "case" => Some(StructKind::Case),
        "repeat" if ctx.dialect() != Dialect::Bash => Some(StructKind::Repeat),
        _ => None,
    };
    if let Some(k) = kind {
        if depth + state.structures.len() >= MAX_SUBSTITUTION_DEPTH {
            return Err(OpaqueReason::CompoundCommand);
        }
        let phase = if matches!(token, "for" | "select" | "case" | "repeat") {
            StructPhase::Header
        } else {
            StructPhase::Condition
        };
        state.structures.push(Structure {
            kind: k,
            phase,
            count: 0,
            saw_else: false,
            saw_in: false,
            pattern_started: false,
            parenthesized: false,
        });
        state.dangling = false;
        return Ok(Some(end));
    }
    if token == "coproc" {
        if let Some(len) = match_coproc_or_time_ahead(bytes, index, b"coproc") {
            return Ok(Some(index + len - 1));
        }
    } else if token == "time" {
        if let Some(len) = match_coproc_or_time_ahead(bytes, index, b"time") {
            return Ok(Some(index + len - 1));
        }
    }
    Ok(None)
}

fn scan_bash_unit(
    input: &str,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    mode: TextMode,
    allow_bracket: bool,
    mut text: Option<&mut BashText>,
) -> Result<Option<usize>, OpaqueReason> {
    let bytes = input.as_bytes();
    let ch = bytes[index];
    let next = bytes.get(index + 1).copied().unwrap_or(0);
    if ch == b'\\' {
        if mode == TextMode::Quoted && !matches!(next, b'$' | b'`' | b'"' | b'\\' | b'\n') {
            return Ok(None);
        }
        if let Some(t) = text.as_deref_mut() {
            if next != b'\n' && index + 1 < bytes.len() {
                let (_, nlen) = char_at(input, index + 1).unwrap_or((' ', 1));
                t.append(&input[index + 1..index + 1 + nlen]);
                return Ok(Some(index + nlen));
            }
        }
        if next != b'\n' && index + 1 < bytes.len() {
            let (_, nlen) = char_at(input, index + 1).unwrap_or((' ', 1));
            return Ok(Some(index + nlen));
        }
        return Ok(Some(index + 1));
    }
    if ch == b'$' && ctx.dialect() != Dialect::Bash && zsh_evaluates(bytes, index) {
        return Err(OpaqueReason::DynamicExecution);
    }
    if ch == b'$' && ctx.dialect() != Dialect::Bash && matches!(mode, TextMode::Word | TextMode::Quoted) {
        if let Some(bracket) = match_zsh_subscript(bytes, index) {
            let mut sub = BashText::default();
            let span = if mode == TextMode::Quoted { SPAN_QUOTED_SUBSCRIPT } else { SPAN_SUBSCRIPT };
            let end = scan_bash_subscript(input, bracket, depth, ctx, commands, span, Some(&mut sub))?;
            if let Some(t) = text.as_deref_mut() {
                t.word.push_str(&input[index..bracket]);
                t.word.push_str(&sub.word);
                t.word.push(']');
            }
            return Ok(Some(end));
        }
    }
    let opener = if ch == b'$' {
        bash_operator(input, index, &["$$", "$((", "$(", "${", "$[", "$'", "$\""])?
    } else if mode == TextMode::Word && (ch == b'<' || ch == b'>') {
        let two = if ch == b'<' { ["<("] } else { [">("] };
        bash_operator(input, index, &two)?
    } else {
        None
    };

    if opener == Some("$$") {
        let qstart = skip_continuations(bytes, index + 2);
        if bytes.get(qstart) == Some(&b'\'') {
            let next_q = memchr::memchr(b'\'', &bytes[qstart + 1..]).map(|p| qstart + 1 + p);
            let Some(nq) = next_q else {
                return Err(OpaqueReason::UnterminatedQuote);
            };
            if bytes[qstart + 1..nq].contains(&b'\\') && bytes[nq + 1..].contains(&b'\'') {
                return Err(OpaqueReason::UnterminatedQuote);
            }
        }
        if let Some(t) = text.as_deref_mut() {
            t.word.push_str("$$");
        }
        return Ok(Some(index + 1));
    }
    if mode == TextMode::Word && opener == Some("$'") {
        let (val, end) = bash_ansi_quote(input, index + 1, ctx.dialect(), true)?;
        let first_q = memchr::memchr(b'\'', &bytes[index + 2..]).map(|p| index + 2 + p);
        if let Some(fq) = first_q {
            if end != fq
                && ((ctx.dialect() != Dialect::Bash && index >= 2 && bytes[index - 2] == b'$')
                    || (ctx.dialect() == Dialect::Posix
                        && (memchr::memchr(b'\'', &bytes[fq + 1..]).is_some_and(|p| fq + 1 + p < end)
                            || input[fq + 1..].contains(['#', '"', '\n'])
                            || input[fq + 1..].contains("\\'"))))
            {
                return Err(OpaqueReason::UnterminatedQuote);
            }
        }
        if let Some(t) = text.as_deref_mut() {
            t.append(&val);
        }
        return Ok(Some(end));
    }
    if mode == TextMode::Arithmetic && opener == Some("$'") {
        let (val, end) = bash_ansi_quote(input, index + 1, ctx.dialect(), true)?;
        let first_q = memchr::memchr(b'\'', &bytes[index + 2..]).map(|p| index + 2 + p);
        if first_q != Some(end) || val.contains(['(', ')', '[', ']', ';', '"', '}']) {
            return Err(OpaqueReason::InvalidStructure);
        }
        if let Some(t) = text.as_deref_mut() {
            t.append(&val);
        }
        return scan_bash_span(input, index + 2, depth, ctx, commands, SPAN_ARITHMETIC_QUOTE, allow_bracket, text).map(Some);
    }
    if mode == TextMode::Word && ch == b'\'' {
        let end = memchr::memchr(b'\'', &bytes[index + 1..])
            .map(|p| index + 1 + p)
            .ok_or(OpaqueReason::UnterminatedQuote)?;
        if let Some(t) = text.as_deref_mut() {
            t.append(&input[index + 1..end]);
        }
        return Ok(Some(end));
    }
    if mode == TextMode::Arithmetic && ch == b'\'' {
        return scan_bash_span(input, index + 1, depth, ctx, commands, SPAN_ARITHMETIC_QUOTE, allow_bracket, text).map(Some);
    }
    if mode == TextMode::Word && opener == Some("$\"") {
        return scan_bash_span(input, index + 2, depth, ctx, commands, SPAN_DOUBLE, allow_bracket, text).map(Some);
    }
    if mode != TextMode::Quoted && ch == b'"' {
        let span = if mode == TextMode::Arithmetic { SPAN_ARITHMETIC_DOUBLE } else { SPAN_DOUBLE };
        return scan_bash_span(input, index + 1, depth, ctx, commands, span, allow_bracket, text).map(Some);
    }

    let end = if opener == Some("<(") || opener == Some(">(") {
        Some(scan_bash_nested(input, index + 2, depth, ctx, commands, ")", None)?)
    } else if (opener.is_some() && opener != Some("$'") && opener != Some("$\"")) || ch == b'`' {
        let mut t_opt = text.as_deref_mut();
        Some(scan_bash_dollar_or_backtick(
            input,
            index,
            depth,
            ctx,
            commands,
            mode != TextMode::Word,
            allow_bracket,
            t_opt.as_deref_mut(),
        )?)
    } else {
        None
    };

    if end.is_none()
        && ch == b'$'
        && (next.is_ascii_alphanumeric() || matches!(next, b'_' | b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-'))
    {
        if let Some(t) = text.as_deref_mut() {
            t.word.push('$');
        }
        return Ok(Some(index));
    }
    if let (Some(t), Some(e)) = (text, end) {
        t.word.push_str(&input[index..e + 1]);
    }
    Ok(end)
}

fn zsh_evaluates(bytes: &[u8], index: usize) -> bool {
    let mut at = index + 1;
    if bytes[at..].starts_with(b"{\\\n") {
        return true;
    }
    if bytes.get(at) == Some(&b'{') && bytes.get(at + 1) == Some(&b'(') {
        match match_zsh_safe_flags(bytes, index) {
            Some((next_at, _)) => at = next_at,
            None => return true,
        }
    }
    if bytes.get(at) == Some(&b'{') {
        at += 1;
    }
    zsh_glob_modifier_ahead(bytes, at)
}

fn scan_bash_subscript(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    span: BashSpan,
    text_out: Option<&mut BashText>,
) -> Result<usize, OpaqueReason> {
    let mut local_text = BashText::default();
    let end = scan_bash_span(input, start, depth, ctx, commands, span, false, Some(&mut local_text))?;
    ctx.sink_bracket = true;
    if bash_evaluates_expansion(&local_text, BashEval::Arithmetic, ctx) {
        return Err(OpaqueReason::DynamicExecution);
    }
    if let Some(out) = text_out {
        *out = local_text;
    }
    Ok(end)
}

fn scan_bash_span(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    span: BashSpan,
    allow_bracket: bool,
    mut text: Option<&mut BashText>,
) -> Result<usize, OpaqueReason> {
    let bytes = input.as_bytes();
    let mut nesting = 0usize;
    let mut index = start;
    while index < bytes.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        let b = bytes[index];
        if span.close == Some(b) && nesting == 0 {
            return Ok(index);
        }
        if span.reject.as_bytes().contains(&b)
            && !(b == b'#' && index > 0 && (bytes[index - 1].is_ascii_digit() || bytes[index - 1] == b'$'))
        {
            return Err(OpaqueReason::InvalidStructure);
        }
        if span.open == Some(b) {
            nesting += 1;
            if nesting + depth > MAX_SUBSTITUTION_DEPTH {
                return Err(OpaqueReason::InvalidStructure);
            }
        }
        if span.close == Some(b) {
            nesting -= 1;
        }
        let unit = if span.open == Some(b) || span.close == Some(b) {
            None
        } else {
            scan_bash_unit(input, index, depth, ctx, commands, span.mode, allow_bracket, text.as_deref_mut())?
        };
        if let Some(u) = unit {
            index = u + 1;
            continue;
        }
        if b == b'\\' && (bytes.get(index + 1).copied() == span.open || bytes.get(index + 1).copied() == span.close) && index + 1 < bytes.len() {
            if let Some(t) = text.as_deref_mut() {
                t.append(&input[index..index + 2]);
            }
            index += 2;
            continue;
        }
        let (_, ch_len) = char_at(input, index).unwrap_or((' ', 1));
        if let Some(t) = text.as_deref_mut() {
            t.append(&input[index..index + ch_len]);
        }
        index += ch_len;
    }
    if span.close.is_some() {
        Err(OpaqueReason::UnterminatedQuote)
    } else {
        Ok(bytes.len())
    }
}

fn scan_bash_nested(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    close: &str,
    mut outer: Option<&mut BashText>,
) -> Result<usize, OpaqueReason> {
    let mut hd = Vec::new();
    let mut owned_outer = outer.as_deref().cloned();
    let out = scan_bash(input, start, depth + 1, ctx, Some(close), &mut hd, &mut owned_outer);
    if let (Some(dest), Some(src)) = (outer.as_deref_mut(), owned_outer) {
        *dest = src;
    }
    match out {
        BashOutcome::Opaque(r) => Err(r),
        BashOutcome::Scanned { commands: nested, end } => {
            commands.extend(nested);
            Ok(end)
        }
    }
}

fn bash_operator<'a>(input: &str, index: usize, operators: &[&'a str]) -> Result<Option<&'a str>, OpaqueReason> {
    let bytes = input.as_bytes();
    let mut buf = [0u8; 3];
    let mut len = 0;
    let mut cursor = index;
    while len < 3 && cursor < bytes.len() {
        if bytes[cursor] == b'\\' && bytes.get(cursor + 1) == Some(&b'\n') {
            cursor += 2;
        } else {
            buf[len] = bytes[cursor];
            len += 1;
            cursor += 1;
        }
    }
    let slice = &buf[..len];
    for &op in operators {
        if slice.starts_with(op.as_bytes()) {
            if !bytes[index..].starts_with(op.as_bytes()) {
                return Err(OpaqueReason::InvalidStructure);
            }
            return Ok(Some(op));
        }
    }
    Ok(None)
}

fn scan_bash_dollar_or_backtick(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    quoted: bool,
    allow_bracket: bool,
    mut text: Option<&mut BashText>,
) -> Result<usize, OpaqueReason> {
    if depth >= MAX_SUBSTITUTION_DEPTH {
        return Err(OpaqueReason::CommandSubstitution);
    }
    let bytes = input.as_bytes();
    if bytes[start] == b'`' {
        return scan_bash_backtick(input, start, depth + 1, ctx, commands, quoted, text);
    }
    if bytes[start..].starts_with(b"$((") {
        if let Some(end) = scan_bash_arithmetic(input, start + 3, depth + 1, ctx, commands, SPAN_ARITHMETIC)? {
            return Ok(end);
        }
    }
    if bytes[start..].starts_with(b"$(") {
        return scan_bash_nested(input, start + 2, depth, ctx, commands, ")", text);
    }
    if let Some(len) = match_nofork_open(bytes, start) {
        return scan_bash_nested(input, start + len, depth, ctx, commands, "nofork", text);
    }
    if bytes[start..].starts_with(b"${") {
        let mut param = BashText::default();
        let end = scan_bash_parameter(input, start + 2, depth + 1, ctx, commands, quoted, &mut param)?;
        let p_after = skip_continuations(bytes, start + 2);
        let indirect = bytes.get(p_after) == Some(&b'!')
            || (ctx.dialect() != Dialect::Bash
                && bytes.get(start + 2) == Some(&b'(')
                && match_zsh_safe_flags(bytes, start).is_some_and(|(_, has_p)| has_p));
        if indirect {
            ctx.variable_sink = true;
            if bash_evaluates_expansion(&param, BashEval::Binding, ctx) {
                return Err(OpaqueReason::DynamicExecution);
            }
        }
        if let Some(t) = text.as_deref_mut() {
            t.literal.push_str(&param.literal);
            t.output.push_str(&param.output);
        }
        return Ok(end);
    }
    if !allow_bracket && ctx.dialect() == Dialect::Posix {
        return Err(OpaqueReason::CommandSubstitution);
    }
    let mut expr = BashText::default();
    let end = scan_bash_span(input, start + 2, depth + 1, ctx, commands, SPAN_BRACKET_ARITHMETIC, true, Some(&mut expr))?;
    if bash_evaluates_expansion(&expr, BashEval::Arithmetic, ctx) {
        return Err(OpaqueReason::DynamicExecution);
    }
    Ok(end)
}

fn scan_bash_arithmetic(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    span: BashSpan,
) -> Result<Option<usize>, OpaqueReason> {
    let mut arith = Vec::new();
    let mut text = BashText::default();
    let end = match scan_bash_span(input, start, depth, ctx, &mut arith, span, true, Some(&mut text)) {
        Ok(e) => e,
        Err(_) => return Err(OpaqueReason::InvalidStructure),
    };
    let Some(_) = bash_operator(input, end, &["))"])? else {
        return Ok(None);
    };
    if bash_evaluates_expansion(&text, BashEval::Arithmetic, ctx) {
        return Err(OpaqueReason::DynamicExecution);
    }
    commands.extend(arith);
    Ok(Some(end + 1))
}

fn scan_bash_backtick(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    quoted: bool,
    mut outer: Option<&mut BashText>,
) -> Result<usize, OpaqueReason> {
    let bytes = input.as_bytes();
    let mut source = String::new();
    let mut index = start + 1;
    while index < bytes.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        if bytes[index] == b'`' {
            let mut hd = Vec::new();
            let mut owned_outer = outer.as_deref().cloned();
            let out = scan_bash(&source, 0, depth, ctx, None, &mut hd, &mut owned_outer);
            if let (Some(dest), Some(src)) = (outer.as_deref_mut(), owned_outer) {
                *dest = src;
            }
            return match out {
                BashOutcome::Opaque(_) => Err(OpaqueReason::CommandSubstitution),
                BashOutcome::Scanned { commands: inner, .. } => {
                    commands.extend(inner);
                    Ok(index)
                }
            };
        }
        let next = bytes.get(index + 1).copied().unwrap_or(0);
        if bytes[index] == b'\\' && (matches!(next, b'$' | b'`' | b'\\' | b'\n') || (quoted && next == b'"')) {
            index += 1;
            if next != b'\n' && index < bytes.len() {
                let (_, nlen) = char_at(input, index).unwrap_or((' ', 1));
                source.push_str(&input[index..index + nlen]);
                index += nlen;
            } else if next == b'\n' {
                index += 1;
            }
            continue;
        }
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        source.push_str(&input[index..index + clen]);
        index += clen;
    }
    Err(OpaqueReason::CommandSubstitution)
}

fn scan_bash_parameter(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    quoted: bool,
    text: &mut BashText,
) -> Result<usize, OpaqueReason> {
    let bytes = input.as_bytes();
    let name_start = match_parameter_prefix(bytes, start);
    let mut colon = match_parameter_name(bytes, name_start).map(|c| c as isize).unwrap_or(-1);
    let name: String = if colon > name_start as isize {
        input[name_start..colon as usize].replace("\\\n", "")
    } else {
        String::new()
    };
    if ctx.dialect() != Dialect::Bash
        && (matches!(name.as_str(), "NULLCMD" | "READNULLCMD")
            || (matches!(
                name.as_str(),
                "dis_functions" | "functions" | "dis_galiases" | "galiases" | "dis_saliases" | "saliases" | "dis_aliases" | "aliases" | "options" | "commands"
            ) && colon >= 0
                && matches!(bytes.get(colon as usize), Some(b'[') | Some(b'=') | Some(b':'))))
    {
        return Err(OpaqueReason::DynamicExecution);
    }
    if name == "PS4" {
        ctx.eval_sink = true;
    }
    let mut evaluation: Option<BashEval> = None;
    let mut word_offset = 0usize;
    let mut literal_offset = 0usize;
    let mut index = start;
    while index < bytes.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        let b = bytes[index];
        if b == b'}' {
            if let Some(eval) = evaluation {
                let sub = BashText {
                    word: text.word[word_offset..].to_owned(),
                    literal: text.literal[literal_offset..].to_owned(),
                    output: text.output.clone(),
                };
                if bash_evaluates_expansion(&sub, eval, ctx) {
                    return Err(OpaqueReason::DynamicExecution);
                }
            }
            return Ok(index);
        }
        if index as isize == colon && evaluation.is_none() {
            let next = bytes.get(index + 1).copied().unwrap_or(0);
            if b == b':' && !matches!(next, b'-' | b'=' | b'?' | b'+') {
                evaluation = Some(BashEval::Arithmetic);
            }
            if b == b'=' || (b == b':' && next == b'=') {
                evaluation = Some(BashEval::Deferred);
            }
            if evaluation.is_some() {
                word_offset = text.word.len();
                literal_offset = text.literal.len();
            }
        }
        if b == b'@' && match_parameter_prompt(bytes, index) {
            return Err(OpaqueReason::DynamicExecution);
        }
        if !quoted && ctx.dialect() != Dialect::Bash && b == b'(' && index > start {
            return Err(OpaqueReason::DynamicExecution);
        }
        if quoted && b == b'\'' && index > 0 && bytes[index - 1] == b'$' {
            let (val, _) = bash_ansi_quote(input, index, ctx.dialect(), true)?;
            text.literal.push_str(&val);
        }
        let subscript = index as isize == colon && b == b'[';
        let unit = if subscript {
            Some(scan_bash_subscript(input, index + 1, depth, ctx, commands, SPAN_SUBSCRIPT, None)?)
        } else if quoted && b == b'\'' {
            Some(scan_bash_span(input, index + 1, depth, ctx, commands, SPAN_PARAMETER_QUOTE, false, Some(text))?)
        } else if quoted && b == b'"' {
            Some(scan_bash_span(input, index + 1, depth, ctx, commands, SPAN_DOUBLE, false, Some(text))?)
        } else {
            scan_bash_unit(
                input,
                index,
                depth,
                ctx,
                commands,
                if quoted { TextMode::Quoted } else { TextMode::Word },
                false,
                Some(text),
            )?
        };
        if let Some(u) = unit {
            if quoted && bytes[index..].starts_with(b"$(") && bytes[index..u + 1].contains(&b'}') {
                return Err(OpaqueReason::CommandSubstitution);
            }
            if subscript || (index == name_start && bytes[index..].starts_with(b"${")) {
                colon = skip_continuations(bytes, u + 1) as isize;
            }
            index = u + 1;
        } else {
            let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
            text.append(&input[index..index + clen]);
            index += clen;
        }
    }
    Err(OpaqueReason::CommandSubstitution)
}

fn scan_bash_conditional(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
) -> Result<usize, OpaqueReason> {
    let bytes = input.as_bytes();
    let mut words: Vec<BashText> = Vec::new();
    let mut text = BashText::default();
    let mut word_started = false;
    let mut has_word = false;
    let mut paren_depth: isize = 0;
    let mut pattern_paren_depth: isize = 0;
    let flush_word = |words: &mut Vec<BashText>, text: &mut BashText, has_word: &mut bool| {
        if !*has_word {
            return;
        }
        words.push(std::mem::take(text));
        *has_word = false;
    };

    let mut index = start;
    while index < bytes.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        let b = bytes[index];
        if b == b'\\' && bytes.get(index + 1) == Some(&b'\n') {
            index += 2;
            continue;
        }
        if !word_started {
            flush_word(&mut words, &mut text, &mut has_word);
        }
        let close = if !word_started && b == b']' {
            bash_operator(input, index, &["]]"])?
        } else {
            None
        };
        if close.is_some() && brace_close_ahead(bytes, index + 2) {
            if paren_depth != 0 {
                return Err(OpaqueReason::InvalidStructure);
            }
            let evaluated = words.iter().enumerate().any(|(at, w)| {
                let prev = if at > 0 { words[at - 1].word.as_str() } else { "" };
                let next = words.get(at + 1).map(|x| x.word.as_str()).unwrap_or("");
                (prev == "-v" && bash_evaluates_expansion(w, BashEval::Binding, ctx))
                    || (((ctx.dialect() != Dialect::Bash && prev == "-t")
                        || is_bash_arithmetic_comparison(prev)
                        || is_bash_arithmetic_comparison(next))
                        && bash_evaluates_expansion(w, BashEval::Arithmetic, ctx))
            });
            if evaluated {
                return Err(OpaqueReason::DynamicExecution);
            }
            return Ok(index + 1);
        }
        if !word_started && b == b'#' {
            let nl = memchr::memchr(b'\n', &bytes[index..]).ok_or(OpaqueReason::InvalidStructure)?;
            index += nl + 1;
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\n') {
            if pattern_paren_depth == 0 {
                word_started = false;
            }
            index += 1;
            continue;
        }
        if b == b';' {
            return Err(OpaqueReason::InvalidStructure);
        }
        if b == b'(' || b == b')' {
            if b == b')' && paren_depth == 0 {
                return Err(OpaqueReason::InvalidStructure);
            }
            let in_pat = pattern_paren_depth > 0
                || (b == b'('
                    && matches!(words.last().map(|w| w.word.as_str()), Some("=") | Some("==") | Some("!=") | Some("=~")));
            paren_depth += if b == b'(' { 1 } else { -1 };
            if in_pat {
                pattern_paren_depth += if b == b'(' { 1 } else { -1 };
                word_started = true;
                has_word = true;
                text.append(&input[index..index + 1]);
                index += 1;
                continue;
            }
            flush_word(&mut words, &mut text, &mut has_word);
            words.push(BashText { word: input[index..index + 1].to_owned(), literal: String::new(), output: String::new() });
            word_started = false;
            index += 1;
            continue;
        }
        let unit = scan_bash_unit(input, index, depth, ctx, commands, TextMode::Word, true, Some(&mut text))?;
        if let Some(u) = unit {
            word_started = true;
            has_word = true;
            index = u + 1;
            continue;
        }
        if pattern_paren_depth == 0 && matches!(b, b'&' | b'|' | b'<' | b'>') {
            flush_word(&mut words, &mut text, &mut has_word);
            words.push(BashText { word: input[index..index + 1].to_owned(), literal: String::new(), output: String::new() });
            word_started = false;
            index += 1;
            continue;
        }
        word_started = true;
        has_word = true;
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        text.append(&input[index..index + clen]);
        index += clen;
    }
    Err(OpaqueReason::InvalidStructure)
}

fn scan_bash_array_or_pattern(
    input: &str,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<Command>,
    is_array: bool,
) -> Result<usize, OpaqueReason> {
    if depth > MAX_SUBSTITUTION_DEPTH {
        return Err(OpaqueReason::CommandSubstitution);
    }
    let bytes = input.as_bytes();
    let mut text = if is_array { Some(BashText::default()) } else { None };
    let mut word_started = false;
    let mut index = start + 1;
    while index < bytes.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        let b = bytes[index];
        if b == b'\\' && bytes.get(index + 1) == Some(&b'\n') {
            index += 2;
            continue;
        }
        if let Some(t) = text.as_mut() {
            if matches!(b, b')' | b' ' | b'\t' | b'\n') {
                bash_evaluates_expansion(t, BashEval::Deferred, ctx);
                t.literal.clear();
                t.output.clear();
            }
        }
        if b == b')' {
            return Ok(index);
        }
        if is_array && !word_started && b == b'#' {
            let nl = memchr::memchr(b'\n', &bytes[index..]).ok_or(OpaqueReason::CommandSubstitution)?;
            index += nl + 1;
            continue;
        }
        if b == b' ' || b == b'\t' || (is_array && b == b'\n') {
            word_started = false;
            index += 1;
            continue;
        }
        if is_array && word_started && b == b'(' && ctx.dialect() == Dialect::Zsh {
            if let Some(end) = match_zsh_glob_qualifier(bytes, index) {
                if let Some(t) = text.as_mut() {
                    t.literal.push_str(&input[index..end + 1]);
                }
                index = end + 1;
                continue;
            }
        }
        if matches!(b, b'\n' | b';' | b'&') || (is_array && matches!(b, b'|' | b'(')) {
            return Err(OpaqueReason::CommandSubstitution);
        }
        word_started = true;
        let unit = if is_array && b == b'=' && bytes.get(index + 1) == Some(&b'(') {
            Some(scan_bash_nested(input, index + 2, depth, ctx, commands, ")", None)?)
        } else if b == b'(' {
            Some(scan_bash_array_or_pattern(input, index, depth + 1, ctx, commands, is_array)?)
        } else if b == b'[' {
            Some(scan_bash_subscript(input, index + 1, depth, ctx, commands, SPAN_SUBSCRIPT, None)?)
        } else {
            scan_bash_unit(input, index, depth, ctx, commands, TextMode::Word, false, text.as_mut())?
        };
        if let Some(u) = unit {
            index = u + 1;
        } else {
            let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
            if let Some(t) = text.as_mut() {
                t.literal.push_str(&input[index..index + clen]);
            }
            index += clen;
        }
    }
    Err(OpaqueReason::CommandSubstitution)
}

fn bash_ansi_quote(input: &str, start: usize, dialect: Dialect, allow_unicode: bool) -> Result<(String, usize), OpaqueReason> {
    let bytes = input.as_bytes();
    let mut value = String::new();
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\'' {
            return Ok((value, index));
        }
        if bytes[index] != b'\\' {
            let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
            value.push_str(&input[index..index + clen]);
            index += clen;
            continue;
        }
        index += 1;
        if index >= bytes.len() {
            break;
        }
        let esc = bytes[index];
        let mapped = match esc {
            b'a' => Some("\x07"),
            b'b' => Some("\x08"),
            b'e' | b'E' => Some("\x1b"),
            b'f' => Some("\x0c"),
            b'n' => Some("\n"),
            b'r' => Some("\r"),
            b't' => Some("\t"),
            b'v' => Some("\x0b"),
            b'\\' => Some("\\"),
            b'\'' => Some("'"),
            b'"' => Some("\""),
            b'?' => Some("?"),
            _ => None,
        };
        if let Some(m) = mapped {
            value.push_str(m);
            index += 1;
            continue;
        }
        let digits_info: Option<(&str, bool)> = if esc == b'x' {
            let d = take_digits(&input[index + 1..], 2, |c| c.is_ascii_hexdigit());
            (!d.is_empty()).then_some((d, false))
        } else if allow_unicode && esc == b'u' {
            let d = take_digits(&input[index + 1..], 4, |c| c.is_ascii_hexdigit());
            (!d.is_empty()).then_some((d, false))
        } else if allow_unicode && esc == b'U' {
            let d = take_digits(&input[index + 1..], 8, |c| c.is_ascii_hexdigit());
            (!d.is_empty()).then_some((d, false))
        } else if matches!(esc, b'0'..=b'7') {
            let d = take_digits(&input[index..], 3, |c| matches!(c, '0'..='7'));
            (!d.is_empty()).then_some((d, true))
        } else {
            None
        };

        if let Some((digits, octal)) = digits_info {
            let point = u32::from_str_radix(digits, if octal { 8 } else { 16 }).unwrap_or(0);
            if point == 0 || point > 0x10ffff || (0xd800..=0xdfff).contains(&point) {
                return Err(OpaqueReason::UnsupportedEscape);
            }
            if let Some(ch) = char::from_u32(point) {
                value.push(ch);
            }
            index += if octal { digits.len() } else { digits.len() + 1 };
            continue;
        }

        if dialect == Dialect::Posix
            || (dialect == Dialect::Bash && (esc == b'c' || (!allow_unicode && matches!(esc, b'u' | b'U'))))
            || (dialect == Dialect::Zsh && matches!(esc, b'C' | b'M' | b'x' | b'u' | b'U'))
        {
            return Err(OpaqueReason::UnsupportedEscape);
        }
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        if dialect == Dialect::Bash {
            value.push('\\');
        }
        value.push_str(&input[index..index + clen]);
        index += clen;
    }
    Err(OpaqueReason::UnterminatedQuote)
}

fn take_digits(s: &str, max: usize, pred: fn(char) -> bool) -> &str {
    let mut end = 0;
    for ch in s.chars().take(max) {
        if pred(ch) {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    &s[..end]
}

fn bash_heredoc_delimiter(input: &str, start: usize, tabs: bool, dialect: Dialect) -> Option<(BashHeredoc, usize)> {
    let bytes = input.as_bytes();
    let mut delimiter = String::new();
    let mut dash_delimiter: Option<String> = None;
    let mut quoted = false;
    let mut quote: Option<u8> = None;
    let mut end = start;
    let mut started = false;
    let mut index = start;

    while index < bytes.len() {
        let b = bytes[index];
        if !started && matches!(b, b' ' | b'\t') {
            index += 1;
            continue;
        }
        if !started && b == b'#' {
            return None;
        }
        if quote.is_none() && matches!(b, b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>') {
            return started.then_some((
                BashHeredoc {
                    delimiter,
                    dash_delimiter,
                    quoted,
                    tabs,
                    binding: false,
                    owned: false,
                    command_idx: None,
                    start: None,
                },
                end,
            ));
        }
        if quote.is_none() && b == b'$' && bytes.get(index + 1) == Some(&b'\\') && bytes.get(index + 2) == Some(&b'\n') {
            return None;
        }
        if quote.is_none() && bytes[index..].starts_with(b"$'") {
            let Ok((val, lit_end)) = bash_ansi_quote(input, index + 1, dialect, false) else {
                return None;
            };
            let first_q = memchr::memchr(b'\'', &bytes[index + 2..]).map(|p| index + 2 + p);
            if first_q != Some(lit_end) {
                return None;
            }
            let base = dash_delimiter.take().unwrap_or_else(|| delimiter.clone());
            dash_delimiter = Some(format!("{base}${}", &input[index + 2..lit_end]));
            delimiter.push_str(&val);
            quoted = true;
            started = true;
            index = lit_end;
            end = index;
            index += 1;
            continue;
        }
        if quote.is_none() && bytes[index..].starts_with(b"$\"") {
            return None;
        }
        if Some(b) == quote {
            quote = None;
            end = index;
            index += 1;
            continue;
        }
        if b == b'\\' && quote != Some(b'\'') {
            if index + 1 >= bytes.len() {
                return None;
            }
            let next = bytes[index + 1];
            if next == b'\n' {
                index += 2;
                continue;
            }
            if quote.is_none() || matches!(next, b'$' | b'`' | b'"' | b'\\') {
                quoted = true;
                started = true;
                index += 1;
                let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
                let esc = &input[index..index + clen];
                if let Some(dd) = dash_delimiter.as_mut() {
                    dd.push_str(esc);
                }
                delimiter.push_str(esc);
                end = index;
                index += clen;
                continue;
            }
        }
        if quote.is_none() && (b == b'\'' || b == b'"') {
            quote = Some(b);
            quoted = true;
            started = true;
            end = index;
            index += 1;
            continue;
        }
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        let s = &input[index..index + clen];
        if let Some(dd) = dash_delimiter.as_mut() {
            dd.push_str(s);
        }
        delimiter.push_str(s);
        started = true;
        end = index;
        index += clen;
    }

    if started && quote.is_none() {
        Some((
            BashHeredoc {
                delimiter,
                dash_delimiter,
                quoted,
                tabs,
                binding: false,
                owned: false,
                command_idx: None,
                start: None,
            },
            end,
        ))
    } else {
        None
    }
}

fn bash_heredoc(input: &str, mut start: usize, hd: &BashHeredoc) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let body_start = start;
    let mut line_start = start;
    let mut line = String::new();
    let mut backslashes = 0usize;

    for index in start..=bytes.len() {
        if index < bytes.len() && bytes[index] != b'\n' {
            continue;
        }
        let raw_line = &input[start..index];
        let text = if hd.tabs && start == line_start {
            raw_line.trim_start_matches('\t')
        } else {
            raw_line
        };
        let run = text.bytes().rev().take_while(|&b| b == b'\\').count();
        backslashes = if run == text.len() { backslashes + run } else { run };
        let continued = !hd.quoted && backslashes % 2 == 1 && index < bytes.len();
        let max_len = hd
            .delimiter
            .len()
            .max(hd.dash_delimiter.as_ref().map_or(0, String::len));
        if line.len() <= max_len {
            if continued {
                line.push_str(&text[..text.len() - 1]);
            } else {
                line.push_str(text);
            }
        }
        if continued {
            backslashes -= 1;
            start = index + 1;
            continue;
        }
        if hd.dash_delimiter.as_deref() == Some(line.as_str()) {
            return None;
        }
        if line == hd.delimiter {
            if start > line_start && index + 1 <= bytes.len() && input[index + 1..].contains(&hd.delimiter) {
                return None;
            }
            return Some((input[body_start..line_start].to_owned(), index));
        }
        line.clear();
        backslashes = 0;
        start = index + 1;
        line_start = start;
    }
    None
}
