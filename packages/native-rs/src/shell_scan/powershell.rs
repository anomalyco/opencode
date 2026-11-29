use std::collections::HashSet;

use super::{
    Command, MAX_INPUT_LENGTH, MAX_SUBSTITUTION_DEPTH, OpaqueReason, ScanResult, byte_to_utf16,
    is_js_whitespace, utf16_len,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum PsClause {
    Member,
    Block,
    If,
    Try,
    Clause,
    Switch,
    Paren,
    Do,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PsAfter {
    Do,
    If,
    Try,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Indexable {
    None,
    Variable,
    Closed,
    Member,
}

#[inline]
fn char_at(s: &str, idx: usize) -> Option<(char, usize)> {
    s.get(idx..)?.chars().next().map(|c| (c, c.len_utf8()))
}

#[inline]
fn is_ps_letter_or_nl(ch: char) -> bool {
    // `\p{L}|\p{Nl}`: alphabetic covers L and most Nl (Roman numerals etc.); include Nl range explicitly as needed.
    ch.is_alphabetic()
}

#[inline]
fn is_ps_ident_start(ch: char) -> bool {
    is_ps_letter_or_nl(ch) || ch == '_'
}

#[inline]
fn is_ps_ident_char(ch: char) -> bool {
    is_ps_letter_or_nl(ch) || ch.is_ascii_digit() || ch == '_'
}

#[inline]
fn is_ps_var_char(ch: char) -> bool {
    is_ps_ident_char(ch) || ch == '?'
}

pub fn scan_powershell(input: &str) -> ScanResult {
    if utf16_len(input) > MAX_INPUT_LENGTH {
        return ScanResult::Opaque { reason: OpaqueReason::InvalidStructure };
    }
    if input.chars().any(|c| {
        matches!(
            c,
            '\0' | '\u{0085}' | '\u{2013}'..='\u{2015}' | '\u{2018}'..='\u{201e}' | '\u{feff}'
        )
    }) {
        return ScanResult::Opaque { reason: OpaqueReason::InvalidStructure };
    }
    let mut budget = (MAX_INPUT_LENGTH * MAX_SUBSTITUTION_DEPTH) as isize;
    let skipped = HashSet::new();
    match scan_ps_list(input, 0, 0, &mut budget, None, PsHash::None, &skipped) {
        Ok((commands, _)) => ScanResult::Scanned { commands },
        Err(reason) => ScanResult::Opaque { reason },
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PsHash {
    None,
    Expr,
    Clause,
    Switch,
}

#[allow(unused_assignments)]
fn scan_ps_list(
    input: &str,
    start: usize,
    depth: usize,
    budget: &mut isize,
    close: Option<u8>,
    hash: PsHash,
    skipped: &HashSet<usize>,
) -> Result<(Vec<Command>, usize), OpaqueReason> {
    if depth >= MAX_SUBSTITUTION_DEPTH || *budget < 0 {
        return Err(OpaqueReason::InvalidStructure);
    }
    let bytes = input.as_bytes();
    let mut commands: Vec<Command> = Vec::new();
    let mut nested_commands: Vec<Command> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut raw_words: Vec<String> = Vec::new();
    let mut word_ends: Vec<usize> = Vec::new();

    let initial_expression = matches!(hash, PsHash::Expr | PsHash::Clause);
    let initial_clause = if matches!(hash, PsHash::Clause | PsHash::Switch) {
        Some(PsClause::Member)
    } else {
        None
    };

    let mut segment = start;
    let mut word = String::new();
    let mut started = false;
    let mut word_start = start;
    let mut quote: Option<u8> = None;
    let mut standalone = false;
    let mut expression = initial_expression;
    let mut clause = initial_clause;
    let mut after: Option<PsAfter> = None;
    let mut indexable = Indexable::None;
    let mut member_chain_start: Option<usize> = None;
    let mut has_member_access = false;
    let mut has_file_redirect = false;
    let mut stop_parsing = false;
    let mut command_end = start;
    let mut statement_head = true;
    let mut invalid = false;
    let mut redirect_target = false;
    let mut dangling = false;
    let mut invocation = false;

    macro_rules! prev_word {
        () => {
            if started {
                word.as_str()
            } else {
                words.last().map(String::as_str).unwrap_or("")
            }
        };
    }

    macro_rules! after_member_op {
        () => {
            indexable == Indexable::Member && prev_word!().ends_with(['.', ':'])
        };
    }

    macro_rules! reset_member {
        () => {
            indexable = Indexable::None;
            member_chain_start = None;
            has_member_access = false;
        };
    }

    macro_rules! finish_word {
        ($end:expr) => {{
            let end_pos: usize = $end;
            if started {
                if word == "--%"
                    && !words.is_empty()
                    && !expression
                    && clause.is_none()
                    && !redirect_target
                    && !matches!(bytes.get(word_start), Some(b'\'') | Some(b'"'))
                    && !raw_words.last().is_some_and(|w| w.ends_with(','))
                    && !raw_words.last().is_some_and(|w| is_ps_parameter_colon(w))
                {
                    stop_parsing = true;
                }
                if !redirect_target {
                    if words.is_empty() && !invocation {
                        segment = word_start;
                    }
                    words.push(std::mem::take(&mut word));
                    raw_words.push(input[word_start..end_pos].to_owned());
                    word_ends.push(end_pos);
                    dangling = false;
                }
                command_end = end_pos;
                redirect_target = false;
                word.clear();
                started = false;
            }
        }};
    }

    macro_rules! finish_command {
        ($end:expr, $required:expr) => {{
            let end_pos: usize = $end;
            let req: bool = $required;
            finish_word!(end_pos);
            if !words.is_empty() && ((!expression && clause.is_none()) || has_file_redirect) {
                let seg_slice = &input[segment..command_end];
                let resource = seg_slice.trim_end_matches(is_js_whitespace).to_owned();
                let rel_ends: Vec<usize> = word_ends
                    .iter()
                    .map(|&v| byte_to_utf16(seg_slice, v.saturating_sub(segment)))
                    .collect();
                commands.push(Command {
                    resource,
                    words: words.clone(),
                    raw_words: raw_words.clone(),
                    word_ends: Some(rel_ends),
                    statement_head: (statement_head && !invocation && !expression && clause.is_none()).then_some(true),
                    declaration: None,
                    redirect_word_count: None,
                    redirect_prefix_end: None,
                });
            } else if (!expression && clause.is_none() && invocation)
                || (req && words.is_empty() && nested_commands.is_empty())
                || (clause.is_some() && clause != Some(PsClause::Member))
            {
                invalid = true;
            }
            if redirect_target {
                invalid = true;
            }
            commands.append(&mut nested_commands);
            words.clear();
            raw_words.clear();
            word_ends.clear();
            redirect_target = false;
            has_file_redirect = false;
            invocation = false;
            expression = initial_expression;
            clause = initial_clause;
            after = None;
            reset_member!();
            stop_parsing = false;
        }};
    }

    let mut index = start;
    while index < bytes.len() {
        *budget -= 1;
        if *budget < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        if skipped.contains(&index) {
            index += 1;
            continue;
        }
        let b = bytes[index];
        let (ch, ch_len) = match char_at(input, index) {
            Some(v) => v,
            None => break,
        };
        let in_expression = expression && !redirect_target;
        let at_boundary = !started || (!in_expression && word.ends_with(','));
        if !started {
            word_start = index;
        }
        if stop_parsing {
            let stop = ps_stop_parsing(input, index, skipped);
            let slice = &input[index..stop];
            let trimmed = slice.trim();
            if !trimmed.is_empty() {
                let first_non_ws = slice
                    .char_indices()
                    .find(|&(_, c)| !is_js_whitespace(c))
                    .map(|(off, _)| off)
                    .unwrap_or(0);
                word_start = index + first_non_ws;
                word = trimmed.to_owned();
                started = true;
                let end_pos = word_start + trimmed.len();
                finish_word!(end_pos);
            }
            stop_parsing = false;
            index = stop;
            continue;
        }
        if let Some(q) = quote {
            let mut next_q = index + 1;
            while skipped.contains(&next_q) {
                next_q += 1;
            }
            if b == q && bytes.get(next_q) == Some(&q) {
                word.push(q as char);
                index = next_q + 1;
            } else if b == q {
                quote = None;
                if standalone {
                    finish_word!(index + 1);
                    indexable = Indexable::Closed;
                }
                index += 1;
            } else if q == b'"' && b == b'`' {
                let (val, esc_end) = ps_escape(input, index, false, skipped).ok_or(OpaqueReason::UnterminatedEscape)?;
                word.push_str(&val);
                index = esc_end + 1;
            } else if q == b'"' && b == b'$' && bytes.get(index + 1) == Some(&b'{') {
                let end = ps_braced_variable(input, index, skipped).ok_or(OpaqueReason::InvalidStructure)?;
                word.push_str(&input[index..end + 1]);
                index = end + 1;
            } else if q == b'"' && b == b'$' && bytes.get(index + 1) == Some(&b'(') {
                let (next_skip, raw_end) =
                    ps_sub_expression(input, index + 2, false, budget, skipped).ok_or(OpaqueReason::InvalidStructure)?;
                let (nested, res_end) = scan_ps_list(input, index + 2, depth + 1, budget, Some(b')'), PsHash::None, &next_skip)?;
                nested_commands.extend(nested);
                let end = raw_end.filter(|&re| re > res_end).unwrap_or(res_end);
                word.push_str(&input[index..end + 1]);
                index = end + 1;
            } else {
                word.push_str(&input[index..index + ch_len]);
                index += ch_len;
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            if !started && words.is_empty() && !invocation {
                expression = true;
            }
            quote = Some(b);
            let dyn_mem = after_member_op!();
            standalone = at_boundary || (expression && !redirect_target) || dyn_mem;
            if dyn_mem {
                has_member_access = true;
            } else if standalone {
                member_chain_start = Some(index);
                has_member_access = false;
            } else {
                reset_member!();
            }
            started = true;
            index += 1;
            continue;
        }
        if b == b'`' {
            let (val, esc_end) =
                ps_escape(input, index, at_boundary || in_expression, skipped).ok_or(OpaqueReason::UnterminatedEscape)?;
            let raw_space = char_at(input, index + 1).is_some_and(|(c, _)| is_js_whitespace(c));
            if (in_expression || at_boundary) && started && raw_space {
                finish_word!(index);
            } else if !at_boundary || !raw_space {
                started = true;
                if !(indexable == Indexable::Member && val.chars().all(is_ps_ident_char)) {
                    reset_member!();
                }
                word.push_str(&val);
            }
            index = esc_end + 1;
            continue;
        }
        if !started
            && !words.is_empty()
            && !expression
            && clause.is_none()
            && !redirect_target
            && matches_ps_stop_parsing(input, index)
        {
            word = "--%".to_owned();
            started = true;
            finish_word!(index + 3);
            index += 3;
            continue;
        }
        if b == b'<' && bytes.get(index + 1) == Some(&b'#') && (at_boundary || in_expression || indexable == Indexable::Member) {
            let mem_op = after_member_op!();
            if started {
                finish_word!(index);
            }
            let end = input[index + 2..]
                .find("#>")
                .map(|p| index + 2 + p)
                .ok_or(OpaqueReason::InvalidStructure)?;
            if !mem_op {
                reset_member!();
            }
            index = end + 2;
            continue;
        }
        if b == b'#'
            && (at_boundary
                || indexable == Indexable::Member
                || (in_expression && !(close == Some(b']') && is_ps_type_word(&word))))
        {
            let prev_comma = prev_word!().ends_with(',');
            let mem_op = after_member_op!();
            if (clause.is_some() && clause != Some(PsClause::Member)) || prev_comma || mem_op {
                finish_word!(index);
            } else if !words.is_empty() || started || invocation {
                finish_command!(index, false);
            }
            statement_head = !dangling;
            let nl = memchr::memchr2(b'\n', b'\r', &bytes[index..]).map(|p| index + p);
            match nl {
                None => {
                    index = bytes.len();
                    break;
                }
                Some(pos) => {
                    index = if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                        pos + 2
                    } else {
                        pos + 1
                    };
                    continue;
                }
            }
        }
        if in_expression && started && (b == b'>' || (b == b'*' && bytes.get(index + 1) == Some(&b'>'))) {
            finish_word!(index);
        }
        let redirect = if !started
            && (b == b'>'
                || b == b'*'
                || (b.is_ascii_digit() && (!words.is_empty() || matches_ps_merge_redirect(bytes, index))))
        {
            ps_redirect(input, index)
        } else {
            None
        };
        if let Some(redir_res) = redirect {
            let redir = redir_res?;
            if redirect_target || words.is_empty() || (clause.is_some() && clause != Some(PsClause::Member)) {
                return Err(OpaqueReason::InvalidRedirect);
            }
            redirect_target = !redir.contains('&');
            if redirect_target {
                has_file_redirect = true;
            }
            reset_member!();
            index += redir.len();
            command_end = index;
            continue;
        }
        if !started && words.is_empty() && !invocation && !expression && clause.is_none() && b == b':' {
            if let Some(label_len) = matches_ps_label(input, index) {
                index += label_len;
                continue;
            }
        }
        if !started
            && !invocation
            && clause.is_none()
            && (if words.is_empty() { !expression } else { words.iter().all(|w| w.starts_with('[')) })
            && b.is_ascii_alphabetic()
        {
            if let Some(kw) = matches_ps_keyword(input, index) {
                let lower = kw.to_ascii_lowercase();
                let accepted = if !words.is_empty() {
                    (lower == "param" && matches_ps_paren_kw(input, index, "param"))
                        || lower == "class"
                        || lower == "enum"
                } else {
                    (lower == "param" && matches_ps_paren_kw(input, index, "param"))
                        || (lower == "foreach" && matches_ps_paren_kw(input, index, "foreach"))
                        || (lower == "until" && after == Some(PsAfter::Do))
                        || ((lower == "else" || lower == "elseif") && after == Some(PsAfter::If))
                        || ((lower == "catch" || lower == "finally") && after == Some(PsAfter::Try))
                        || matches!(
                            lower.as_str(),
                            "if" | "for"
                                | "while"
                                | "do"
                                | "switch"
                                | "function"
                                | "filter"
                                | "workflow"
                                | "parallel"
                                | "sequence"
                                | "configuration"
                                | "try"
                                | "begin"
                                | "process"
                                | "end"
                                | "clean"
                                | "trap"
                                | "class"
                                | "enum"
                                | "data"
                                | "dynamicparam"
                                | "using"
                                | "break"
                                | "continue"
                        )
                };
                if accepted {
                    expression = matches!(lower.as_str(), "class" | "enum" | "break" | "continue");
                    clause = Some(match lower.as_str() {
                        "using" | "break" | "continue" => PsClause::Member,
                        "param" | "until" => PsClause::Paren,
                        "while" if after == Some(PsAfter::Do) => PsClause::Paren,
                        "do" => PsClause::Do,
                        "if" | "elseif" => PsClause::If,
                        "try" | "catch" => PsClause::Try,
                        "switch" => PsClause::Switch,
                        "class" | "enum" => PsClause::Clause,
                        _ => PsClause::Block,
                    });
                    after = None;
                    index += kw.len();
                    continue;
                }
                if words.is_empty() && matches!(lower.as_str(), "return" | "throw" | "exit") {
                    after = None;
                    index += kw.len();
                    continue;
                }
            }
        }
        let assign = in_expression
            && clause.is_none()
            && (b == b'=' || (matches!(b, b'-' | b'+' | b'*' | b'/' | b'%') && bytes.get(index + 1) == Some(&b'=')));
        if assign || (in_expression && close == Some(b')') && !started && matches_ps_in(input, index)) {
            if assign {
                finish_word!(index);
            }
            words.clear();
            raw_words.clear();
            word_ends.clear();
            expression = false;
            has_file_redirect = false;
            reset_member!();
            index += if !assign || b != b'=' { 2 } else { 1 };
            continue;
        }
        if at_boundary && b == b'@' && !matches_ps_at_opener(input, index + 1) {
            return Err(OpaqueReason::InvalidStructure);
        }
        if at_boundary && b == b'@' && matches!(bytes.get(index + 1), Some(b'\'') | Some(b'"')) {
            if started {
                finish_word!(index);
            }
            word_start = index;
            let (hl_cmds, hl_source, hl_end) = ps_here_string(input, index, depth, budget, skipped)?;
            if words.is_empty() && !invocation {
                expression = true;
            }
            nested_commands.extend(hl_cmds);
            word = hl_source;
            started = true;
            index = hl_end;
            finish_word!(index + 1);
            member_chain_start = Some(word_start);
            has_member_access = false;
            indexable = Indexable::Closed;
            index += 1;
            continue;
        }
        if b == b'$' && bytes.get(index + 1) == Some(&b'{') {
            let end = ps_braced_variable(input, index, skipped).ok_or(OpaqueReason::InvalidStructure)?;
            if !started && words.is_empty() && !invocation && hash != PsHash::Switch {
                expression = true;
            }
            let dyn_mem = after_member_op!();
            if dyn_mem {
                indexable = Indexable::Closed;
                has_member_access = true;
            } else if at_boundary {
                member_chain_start = Some(index);
                has_member_access = false;
                indexable = Indexable::Closed;
            } else {
                reset_member!();
            }
            word.push_str(&input[index..end + 1]);
            started = true;
            index = end + 1;
            if expression && !redirect_target && bytes.get(index) != Some(&b'[') {
                finish_word!(index);
            }
            continue;
        }
        let opener = if (b == b'$' || (at_boundary && b == b'@')) && bytes.get(index + 1) == Some(&b'(') {
            Some(index + 1)
        } else if at_boundary && b == b'@' && bytes.get(index + 1) == Some(&b'{') {
            Some(index + 1)
        } else if b == b'('
            || b == b'{'
            || (b == b'['
                && (in_expression
                    || indexable != Indexable::None
                    || (!started && !invocation && (words.is_empty() || matches!(clause, Some(PsClause::Block | PsClause::Try))))))
        {
            Some(index)
        } else {
            None
        };
        if let Some(op_idx) = opener {
            let token_index = index;
            let open_ch = bytes[op_idx];
            let dyn_mem_op = after_member_op!();
            let prior_indexable = indexable != Indexable::None;
            let is_method_call = b == b'('
                && op_idx == token_index
                && member_chain_start.is_some()
                && ((indexable == Indexable::Member && started && !word.ends_with(['.', ':']))
                    || (indexable == Indexable::Closed && !started && has_member_access));
            let standalone_block = at_boundary || in_expression || b == b'(' || open_ch == b'{';
            let block_close = match open_ch {
                b'(' => b')',
                b'[' => b']',
                _ => b'}',
            };
            let block_hash = if open_ch == b'[' || (b == b'@' && open_ch == b'{') {
                PsHash::Expr
            } else if clause == Some(PsClause::Switch) && open_ch == b'{' {
                PsHash::Switch
            } else if (clause == Some(PsClause::Clause) && open_ch == b'{') || (close == Some(b']') && b == b'(' && started) {
                PsHash::Clause
            } else {
                PsHash::None
            };
            if started && (b == b'{' || b == b'(' || (b == b'@' && at_boundary)) {
                finish_word!(index);
                if stop_parsing {
                    continue;
                }
                word_start = index;
            }
            if !started && words.is_empty() && !invocation {
                expression = true;
            }
            let (nested, res_end) = scan_ps_list(input, op_idx + 1, depth + 1, budget, Some(block_close), block_hash, skipped)?;
            nested_commands.extend(nested);
            started = true;
            word.push_str(&input[index..res_end + 1]);
            index = res_end;
            if is_method_call {
                if let Some(mcs) = member_chain_start {
                    finish_word!(index + 1);
                    let call_res = input[mcs..res_end + 1].to_owned();
                    let head = input[mcs..op_idx].to_owned();
                    let args = input[op_idx..res_end + 1].to_owned();
                    let head_u16 = utf16_len(&head);
                    let call_u16 = utf16_len(&call_res);
                    nested_commands.push(Command {
                        resource: call_res,
                        words: vec![head.clone(), args.clone()],
                        raw_words: vec![head, args],
                        word_ends: Some(vec![head_u16, call_u16]),
                        statement_head: None,
                        declaration: None,
                        redirect_word_count: None,
                        redirect_prefix_end: None,
                    });
                    indexable = Indexable::Closed;
                    has_member_access = false;
                }
            } else if open_ch == b'[' {
                indexable = Indexable::Closed;
                if !prior_indexable {
                    member_chain_start = Some(token_index);
                }
                if bytes.get(index + 1) != Some(&b'[') {
                    finish_word!(index + 1);
                }
            } else if standalone_block {
                finish_word!(index + 1);
                indexable = Indexable::Closed;
                if !dyn_mem_op {
                    member_chain_start = Some(token_index);
                }
                has_member_access = dyn_mem_op;
            }
            if (clause == Some(PsClause::Paren) && b == b'(') || (clause.is_some() && clause != Some(PsClause::Paren) && b == b'{') {
                let completed = match clause {
                    Some(PsClause::Do) => Some(PsAfter::Do),
                    Some(PsClause::If) => Some(PsAfter::If),
                    Some(PsClause::Try) => Some(PsAfter::Try),
                    _ => None,
                };
                clause = Some(PsClause::Member);
                finish_command!(index + 1, false);
                after = completed;
            }
            index += 1;
            continue;
        }
        if Some(b) == close {
            break;
        }
        if b == b'}' || b == b')' || (b == b']' && in_expression) {
            return Err(OpaqueReason::InvalidStructure);
        }
        if !started
            && words.is_empty()
            && ((b == b'&' && bytes.get(index + 1) != Some(&b'&'))
                || (b == b'.'
                    && (index + 1 >= bytes.len()
                        || char_at(input, index + 1).is_some_and(|(c, _)| {
                            is_js_whitespace(c) || matches!(c, '"' | '\'' | '$' | '(' | ')' | ',' | ';' | '{' | '|' | '&')
                        }))))
        {
            if invocation {
                return Err(OpaqueReason::InvalidStructure);
            }
            segment = index;
            invocation = true;
            after = None;
            index += 1;
            continue;
        }
        if is_js_whitespace(ch) && b != b'\n' && b != b'\r' {
            let mem_op = after_member_op!();
            finish_word!(index);
            if !mem_op {
                reset_member!();
            }
            index += ch_len;
            continue;
        }
        let next = bytes.get(index + 1).copied();
        let sep: Option<&str> = if b == b'\r' && next == Some(b'\n') {
            Some("\r\n")
        } else if (b == b'&' && next == Some(b'&')) || (b == b'|' && next == Some(b'|')) {
            Some(&input[index..index + 2])
        } else if matches!(b, b';' | b'|' | b'&' | b'\n' | b'\r') {
            Some(&input[index..index + 1])
        } else {
            None
        };
        if let Some(s) = sep {
            if close == Some(b']') && matches!(s, ";" | "|" | "||" | "&&" | "&") {
                return Err(OpaqueReason::InvalidStructure);
            }
            if matches!(s, "\n" | "\r" | "\r\n") {
                let prev_comma = prev_word!().ends_with(',');
                let mem_op = after_member_op!();
                if (clause.is_some() && clause != Some(PsClause::Member)) || prev_comma || mem_op {
                    finish_word!(index);
                    index += s.len();
                    if !mem_op {
                        reset_member!();
                    }
                    continue;
                }
                if !started && words.is_empty() && !invocation {
                    index += s.len();
                    reset_member!();
                    continue;
                }
            }
            finish_command!(index, dangling || !matches!(s, ";" | "\n" | "\r" | "\r\n"));
            dangling = !matches!(s, ";" | "&" | "\n" | "\r" | "\r\n");
            statement_head = !dangling;
            index += s.len();
            continue;
        }
        if !started && words.is_empty() && !invocation && hash != PsHash::Switch && matches_ps_expression(input, index) {
            expression = true;
        }
        if (at_boundary || after_member_op!()) && b == b'$' {
            if matches_ps_indexable_var(input, index + 1) {
                if after_member_op!() {
                    has_member_access = true;
                } else {
                    member_chain_start = Some(index);
                    has_member_access = false;
                }
                indexable = Indexable::Variable;
            } else {
                reset_member!();
            }
        } else if indexable == Indexable::Closed {
            let next_non_ws = |off: usize| {
                char_at(input, off).is_none_or(|(c, _)| !is_js_whitespace(c))
            };
            indexable = if (b == b'.' && next != Some(b'.') && (next_non_ws(index + 1) || in_expression))
                || (!started && b == b':' && next == Some(b':'))
                || (!started
                    && b == b'?'
                    && next == Some(b'.')
                    && bytes.get(index + 2) != Some(&b'.')
                    && (next_non_ws(index + 2) || in_expression))
            {
                Indexable::Member
            } else if !started && b == b'?' && next == Some(b'[') {
                Indexable::Closed
            } else {
                Indexable::None
            };
            if indexable == Indexable::Member {
                has_member_access = true;
            } else if indexable == Indexable::None {
                reset_member!();
            }
        } else if indexable == Indexable::Variable {
            let next_non_ws = char_at(input, index + 1).is_none_or(|(c, _)| !is_js_whitespace(c));
            indexable = if (b == b'.' && next != Some(b'.') && (next_non_ws || in_expression))
                || (b == b':' && next == Some(b':'))
            {
                Indexable::Member
            } else if (b == b'.' && next == Some(b'.')) || !(is_ps_var_char(ch) || ch == ':') {
                Indexable::None
            } else {
                Indexable::Variable
            };
            if indexable == Indexable::Member {
                has_member_access = true;
            } else if indexable == Indexable::None {
                reset_member!();
            }
        } else if indexable == Indexable::Member {
            let next_non_ws = char_at(input, index + 1).is_none_or(|(c, _)| !is_js_whitespace(c));
            indexable = if b == b'.' && next == Some(b'.') {
                Indexable::None
            } else if (b == b'.' && (next_non_ws || in_expression))
                || (b == b':' && (next == Some(b':') || (index > 0 && bytes[index - 1] == b':')))
                || (b == b'?' && next == Some(b'.') && bytes.get(index + 2) != Some(&b'.'))
                || is_ps_ident_char(ch)
            {
                Indexable::Member
            } else {
                Indexable::None
            };
            if indexable == Indexable::None {
                reset_member!();
            }
        }
        after = None;
        started = true;
        dangling = false;
        word.push_str(&input[index..index + ch_len]);
        index += ch_len;
    }

    if let Some(c) = close {
        if bytes.get(index) != Some(&c) {
            return Err(OpaqueReason::InvalidStructure);
        }
    }
    if quote.is_some() {
        return Err(OpaqueReason::UnterminatedQuote);
    }
    finish_command!(index, false);
    if redirect_target || invalid || dangling {
        return Err(OpaqueReason::InvalidStructure);
    }
    if commands.iter().any(|cmd| cmd.words.first().is_none_or(String::is_empty)) {
        return Err(OpaqueReason::DynamicCommandName);
    }
    Ok((commands, index))
}

fn is_ps_parameter_colon(w: &str) -> bool {
    let mut chars = w.chars();
    if chars.next() != Some('-') {
        return false;
    }
    let Some(first) = chars.next() else {
        return false;
    };
    if !(is_ps_ident_start(first) || first == '?') {
        return false;
    }
    let rest: Vec<char> = chars.collect();
    if rest.last() != Some(&':') {
        return false;
    }
    rest[..rest.len() - 1]
        .iter()
        .all(|&c| is_ps_ident_char(c) || c == '?' || c == '-')
}

fn is_ps_type_word(w: &str) -> bool {
    let mut chars = w.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !is_ps_ident_start(first) {
        return false;
    }
    chars.all(|c| is_ps_ident_char(c) || matches!(c, '.' | '#' | '+' | '`' | '\\'))
}

fn is_ps_boundary_after(s: &str, idx: usize) -> bool {
    match char_at(s, idx) {
        None => true,
        Some((c, _)) => is_js_whitespace(c) || matches!(c, ';' | '|' | '&' | '(' | ')' | '{' | '}'),
    }
}

fn is_ps_kw_boundary_after(s: &str, idx: usize) -> bool {
    match char_at(s, idx) {
        None => true,
        Some((c, _)) => is_js_whitespace(c) || matches!(c, '&' | '(' | ')' | ',' | ';' | '{' | '|' | '}'),
    }
}

fn matches_ps_stop_parsing(input: &str, index: usize) -> bool {
    input.as_bytes()[index..].starts_with(b"--%") && is_ps_boundary_after(input, index + 3)
}

fn matches_ps_merge_redirect(bytes: &[u8], index: usize) -> bool {
    bytes.get(index).is_some_and(u8::is_ascii_digit)
        && bytes.get(index + 1) == Some(&b'>')
        && bytes.get(index + 2) == Some(&b'&')
}

fn matches_ps_label(input: &str, index: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(index) != Some(&b':') {
        return None;
    }
    let first = bytes.get(index + 1).copied()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = index + 2;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    let mut look = end;
    while let Some((c, len)) = char_at(input, look) {
        if is_js_whitespace(c) {
            look += len;
        } else {
            break;
        }
    }
    let tail = &input[look..];
    for kw in ["while", "for", "foreach", "do", "switch"] {
        if tail.len() >= kw.len() && tail[..kw.len()].eq_ignore_ascii_case(kw) {
            if is_ps_kw_boundary_after(input, look + kw.len()) {
                return Some(end - index);
            }
        }
    }
    None
}

fn matches_ps_keyword(input: &str, index: usize) -> Option<&str> {
    let bytes = input.as_bytes();
    let mut end = index;
    while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
        end += 1;
    }
    if end == index {
        return None;
    }
    is_ps_kw_boundary_after(input, end).then_some(&input[index..end])
}

fn matches_ps_paren_kw(input: &str, index: usize, kw: &str) -> bool {
    let tail = &input[index..];
    if tail.len() < kw.len() || !tail[..kw.len()].eq_ignore_ascii_case(kw) {
        return false;
    }
    let mut p = index + kw.len();
    while let Some((c, len)) = char_at(input, p) {
        if is_js_whitespace(c) {
            p += len;
        } else {
            return c == '(';
        }
    }
    false
}

fn matches_ps_in(input: &str, index: usize) -> bool {
    let tail = &input[index..];
    tail.len() >= 2 && tail[..2].eq_ignore_ascii_case("in") && is_ps_kw_boundary_after(input, index + 2)
}

fn matches_ps_at_opener(input: &str, index: usize) -> bool {
    char_at(input, index).is_some_and(|(c, _)| {
        matches!(c, '(' | '{' | '\'' | '"' | '_' | '?') || is_ps_letter_or_nl(c) || c.is_ascii_digit()
    })
}

fn matches_ps_indexable_var(input: &str, index: usize) -> bool {
    let Some((first, _)) = char_at(input, index) else {
        return false;
    };
    if first == ':' {
        return char_at(input, index + 1).is_some_and(|(c, _)| is_ps_var_char(c));
    }
    is_ps_ident_char(first)
}

fn matches_ps_expression(input: &str, index: usize) -> bool {
    let bytes = input.as_bytes();
    if index >= bytes.len() {
        return false;
    }
    let mut i = index;
    while bytes.get(i) == Some(&b'!') {
        i += 1;
    }
    // Check `!(...)` or unary `!`
    if i > index {
        // Check `!` branch `!(?![\p{L}\p{Nl}_.\d])` when just one `!` or `!*` followed by `$` or number
        if i == index + 1 {
            let next_ok = char_at(input, i).is_none_or(|(c, _)| !(is_ps_ident_start(c) || c == '.' || c.is_ascii_digit()));
            if next_ok {
                return true;
            }
        }
    }
    // `(?:!*(?:\+\+|--|[+-])?\$(?:\{|(?:\?|\$|\^)(?=$|[\s;|&(){},#>])|:[\p{L}\p{Nl}\d_?]+|[\p{L}\p{Nl}\d_][\p{L}\p{Nl}\d_?]*(?::[\p{L}\p{Nl}\d_?]+)?))`
    let mut d = i;
    if bytes.get(d..).is_some_and(|s| s.starts_with(b"++") || s.starts_with(b"--")) {
        d += 2;
    } else if matches!(bytes.get(d), Some(b'+') | Some(b'-')) {
        d += 1;
    }
    if bytes.get(d) == Some(&b'$') {
        let after_d = d + 1;
        if bytes.get(after_d) == Some(&b'{') {
            return true;
        }
        if matches!(bytes.get(after_d), Some(b'?') | Some(b'$') | Some(b'^')) {
            let after_s = after_d + 1;
            let ok = char_at(input, after_s).is_none_or(|(c, _)| {
                is_js_whitespace(c) || matches!(c, ';' | '|' | '&' | '(' | ')' | '{' | '}' | ',' | '#' | '>')
            });
            if ok {
                return true;
            }
        }
        if matches_ps_indexable_var(input, after_d) {
            return true;
        }
    }
    // `!(?![\p{L}\p{Nl}_.\d])`
    if bytes[index] == b'!'
        && char_at(input, index + 1).is_none_or(|(c, _)| !(is_ps_ident_start(c) || c == '.' || c.is_ascii_digit()))
    {
        return true;
    }
    // `\+(?![=\p{L}\p{Nl}_.\d])`
    if bytes[index] == b'+'
        && char_at(input, index + 1)
            .is_none_or(|(c, _)| !(c == '=' || is_ps_ident_start(c) || c == '.' || c.is_ascii_digit()))
    {
        return true;
    }
    // `--(?!=)`
    if bytes[index..].starts_with(b"--") && bytes.get(index + 2) != Some(&b'=') {
        return true;
    }
    // `-(?![=\p{L}\p{Nl}\d_?.])`
    if bytes[index] == b'-'
        && char_at(input, index + 1)
            .is_none_or(|(c, _)| !(c == '=' || is_ps_var_char(c) || c == '.'))
    {
        return true;
    }
    // `,(?!\s*$)`
    if bytes[index] == b',' && !input[index + 1..].chars().all(is_js_whitespace) {
        return true;
    }
    // `-(?:not|bnot|join|[ic]?split)(?![\p{L}\p{Nl}])`
    if bytes[index] == b'-' {
        let rest = &input[index + 1..];
        for kw in ["not", "bnot", "join", "isplit", "csplit", "split"] {
            if rest.len() >= kw.len() && rest[..kw.len()].eq_ignore_ascii_case(kw) {
                if char_at(input, index + 1 + kw.len()).is_none_or(|(c, _)| !is_ps_letter_or_nl(c)) {
                    return true;
                }
            }
        }
    }
    // Number literal: `!*[+-]?(?:0x...|0b...|float/int)(?:suffix)?(?=$|[\s!#%&()*+,\-/.;<=>\]|{}])`
    let mut n = i;
    if matches!(bytes.get(n), Some(b'+') | Some(b'-')) {
        n += 1;
    }
    let mut num_end = None;
    if bytes.get(n..).is_some_and(|s| s.len() >= 3 && s[0] == b'0' && matches!(s[1], b'x' | b'X') && s[2].is_ascii_hexdigit()) {
        let mut p = n + 3;
        while p < bytes.len() && bytes[p].is_ascii_hexdigit() {
            p += 1;
        }
        num_end = Some(p);
    } else if bytes.get(n..).is_some_and(|s| s.len() >= 3 && s[0] == b'0' && matches!(s[1], b'b' | b'B') && matches!(s[2], b'0' | b'1')) {
        let mut p = n + 3;
        while p < bytes.len() && matches!(bytes[p], b'0' | b'1') {
            p += 1;
        }
        num_end = Some(p);
    } else if bytes.get(n).is_some_and(u8::is_ascii_digit) {
        let mut p = n + 1;
        while p < bytes.len() && bytes[p].is_ascii_digit() {
            p += 1;
        }
        if bytes.get(p) == Some(&b'.') {
            if bytes.get(p + 1) != Some(&b'.') {
                p += 1;
                while p < bytes.len() && bytes[p].is_ascii_digit() {
                    p += 1;
                }
                num_end = Some(p);
            } else {
                num_end = Some(p);
            }
        } else {
            num_end = Some(p);
        }
    } else if bytes.get(n) == Some(&b'.') && bytes.get(n + 1).is_some_and(u8::is_ascii_digit) {
        let mut p = n + 2;
        while p < bytes.len() && bytes[p].is_ascii_digit() {
            p += 1;
        }
        num_end = Some(p);
    }
    if let Some(mut p) = num_end {
        if matches!(bytes.get(p), Some(b'e') | Some(b'E')) {
            let mut ep = p + 1;
            if matches!(bytes.get(ep), Some(b'+') | Some(b'-')) {
                ep += 1;
            }
            if bytes.get(ep).is_some_and(u8::is_ascii_digit) {
                ep += 1;
                while ep < bytes.len() && bytes[ep].is_ascii_digit() {
                    ep += 1;
                }
                p = ep;
            }
        }
        if let Some(&sb) = bytes.get(p) {
            if matches!(sb, b'd' | b'D' | b'l' | b'L' | b'n' | b'N' | b's' | b'S' | b'y' | b'Y') {
                p += 1;
            } else if matches!(sb, b'u' | b'U') {
                p += 1;
                if matches!(bytes.get(p), Some(b's' | b'S' | b'y' | b'Y' | b'l' | b'L')) {
                    p += 1;
                }
            }
        }
        if bytes.get(p).is_some_and(|&c| matches!(c, b'k' | b'K' | b'm' | b'M' | b'g' | b'G' | b't' | b'T' | b'p' | b'P'))
            && bytes.get(p + 1).is_some_and(|&c| matches!(c, b'b' | b'B'))
        {
            p += 2;
        }
        let ok = char_at(input, p).is_none_or(|(c, _)| {
            is_js_whitespace(c)
                || matches!(
                    c,
                    '!' | '#' | '%' | '&' | '(' | ')' | '*' | '+' | ',' | '-' | '/' | '.' | ';' | '<' | '=' | '>' | ']' | '|' | '{' | '}'
                )
        });
        if ok {
            return true;
        }
    }
    false
}

fn ps_escape(input: &str, start: usize, line_continuation: bool, skipped: &HashSet<usize>) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut next = start + 1;
    while skipped.contains(&next) {
        next += 1;
    }
    let (ch, clen) = char_at(input, next)?;
    if ch == '\r' || ch == '\n' {
        let crlf = line_continuation && ch == '\r' && bytes.get(next + 1) == Some(&b'\n');
        let value = if crlf { "\r\n".to_owned() } else { ch.to_string() };
        return Some((value, next + usize::from(crlf)));
    }
    if ch == 'u' && bytes.get(next + 1) == Some(&b'{') {
        let mut p = next + 2;
        while p < bytes.len() && bytes[p].is_ascii_hexdigit() && p - (next + 2) < 6 {
            p += 1;
        }
        if p == next + 2 || bytes.get(p) != Some(&b'}') {
            return None;
        }
        let code = u32::from_str_radix(&input[next + 2..p], 16).ok()?;
        if code > 0x10ffff {
            return None;
        }
        let out_ch = char::from_u32(code)?;
        return Some((out_ch.to_string(), p));
    }
    let mapped = match ch {
        '0' => "\0".to_owned(),
        'a' => "\x07".to_owned(),
        'b' => "\x08".to_owned(),
        'e' => "\x1b".to_owned(),
        'f' => "\x0c".to_owned(),
        'n' => "\n".to_owned(),
        'r' => "\r".to_owned(),
        't' => "\t".to_owned(),
        'v' => "\x0b".to_owned(),
        _ => ch.to_string(),
    };
    Some((mapped, next + clen - 1))
}

fn ps_braced_variable(input: &str, start: usize, skipped: &HashSet<usize>) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut index = start + 2;
    while index < bytes.len() {
        if skipped.contains(&index) {
            index += 1;
            continue;
        }
        if bytes[index] == b'`' {
            let (_, end) = ps_escape(input, index, false, skipped)?;
            index = end + 1;
            continue;
        }
        if bytes[index] == b'}' {
            return (index > start + 2).then_some(index);
        }
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        index += clen;
    }
    None
}

fn ps_sub_expression(
    input: &str,
    start: usize,
    here_string: bool,
    budget: &mut isize,
    skipped: &HashSet<usize>,
) -> Option<(HashSet<usize>, Option<usize>)> {
    let bytes = input.as_bytes();
    let mut next_skipped = skipped.clone();
    let mut depth = 1usize;
    let mut raw_end: Option<usize> = None;
    let mut index = start;
    while index < bytes.len() {
        *budget -= 1;
        if *budget < 0 {
            return None;
        }
        if next_skipped.contains(&index) {
            index += 1;
            continue;
        }
        let b = bytes[index];
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 && raw_end.is_none() {
                raw_end = Some(index);
            }
        } else if !here_string && (b == b'"' || b == b'`') {
            let mut next = index + 1;
            while next_skipped.contains(&next) {
                next += 1;
            }
            if bytes.get(next) == Some(&b'"') {
                next_skipped.insert(index);
                index = next + 1;
                continue;
            }
        }
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        index += clen;
    }
    Some((next_skipped, raw_end))
}

fn ps_stop_parsing(input: &str, start: usize, skipped: &HashSet<usize>) -> usize {
    let bytes = input.as_bytes();
    let mut quoted = false;
    let mut index = start;
    while index < bytes.len() {
        if skipped.contains(&index) {
            index += 1;
            continue;
        }
        let b = bytes[index];
        if b == b'"' {
            quoted = !quoted;
        }
        if b == b'\r' || b == b'\n' || ((b == b'|' || (b == b'&' && bytes.get(index + 1) == Some(&b'&'))) && !quoted) {
            return index;
        }
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        index += clen;
    }
    bytes.len()
}

fn ps_here_string(
    input: &str,
    start: usize,
    depth: usize,
    budget: &mut isize,
    skipped: &HashSet<usize>,
) -> Result<(Vec<Command>, String, usize), OpaqueReason> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'@') || !matches!(bytes.get(start + 1), Some(b'\'') | Some(b'"')) {
        return Err(OpaqueReason::UnterminatedQuote);
    }
    let quote = bytes[start + 1];
    let mut h = start + 2;
    while let Some((c, len)) = char_at(input, h) {
        if is_js_whitespace(c) && c != '\r' && c != '\n' {
            h += len;
        } else {
            break;
        }
    }
    let body = if bytes.get(h) == Some(&b'\r') && bytes.get(h + 1) == Some(&b'\n') {
        h + 2
    } else if matches!(bytes.get(h), Some(b'\r') | Some(b'\n')) {
        h + 1
    } else {
        return Err(OpaqueReason::UnterminatedQuote);
    };

    let mut commands = Vec::new();
    let mut line_start = true;
    let mut index = body;
    while index < bytes.len() {
        *budget -= 1;
        if *budget < 0 {
            return Err(OpaqueReason::InvalidStructure);
        }
        if skipped.contains(&index) {
            index += 1;
            continue;
        }
        let b = bytes[index];
        if line_start && b == quote && bytes.get(index + 1) == Some(&b'@') {
            let end = if index > body && bytes[index - 1] == b'\n' && bytes.get(index - 2) == Some(&b'\r') {
                index - 2
            } else if index > body {
                index - 1
            } else {
                index
            };
            return Ok((commands, input[body..end].to_owned(), index + 1));
        }
        if quote == b'"' {
            if b == b'`' {
                let (_, esc_end) = ps_escape(input, index, false, skipped).ok_or(OpaqueReason::UnterminatedEscape)?;
                index = esc_end + 1;
                line_start = false;
                continue;
            }
            if b == b'$' && bytes.get(index + 1) == Some(&b'{') {
                let end = ps_braced_variable(input, index, skipped).ok_or(OpaqueReason::InvalidStructure)?;
                index = end + 1;
                line_start = false;
                continue;
            }
            if b == b'$' && bytes.get(index + 1) == Some(&b'(') {
                let (next_skip, raw_end) =
                    ps_sub_expression(input, index + 2, true, budget, skipped).ok_or(OpaqueReason::InvalidStructure)?;
                let (nested, res_end) = scan_ps_list(input, index + 2, depth + 1, budget, Some(b')'), PsHash::None, &next_skip)?;
                commands.extend(nested);
                let end = raw_end.filter(|&re| re > res_end).unwrap_or(res_end);
                index = end + 1;
                line_start = false;
                continue;
            }
        }
        line_start = b == b'\r' || b == b'\n';
        let (_, clen) = char_at(input, index).unwrap_or((' ', 1));
        index += clen;
    }
    Err(OpaqueReason::UnterminatedQuote)
}

fn ps_redirect(input: &str, index: usize) -> Option<Result<&str, OpaqueReason>> {
    let bytes = input.as_bytes();
    let mut cursor = index;
    if bytes.get(cursor) == Some(&b'*') {
        cursor += 1;
    } else {
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
    }
    if bytes.get(cursor) != Some(&b'>') {
        return None;
    }
    cursor += 1;
    if bytes.get(cursor) == Some(&b'>') {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'&') {
        cursor += 1;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
    }
    let redirect = &input[index..cursor];
    let ok = match redirect {
        ">" | ">>" => true,
        s if s.len() == 2 && matches!(s.as_bytes()[0], b'1'..=b'6' | b'*') && s.ends_with('>') => true,
        s if s.len() == 3 && matches!(s.as_bytes()[0], b'1'..=b'6' | b'*') && s.ends_with(">>") => true,
        s if s.len() == 4 && matches!(s.as_bytes()[0], b'2'..=b'6' | b'*') && s.ends_with(">&1") => true,
        _ => false,
    };
    if ok {
        Some(Ok(redirect))
    } else {
        Some(Err(OpaqueReason::InvalidRedirect))
    }
}
