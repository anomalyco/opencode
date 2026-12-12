//! The load-time screen of a plugin's files.
//!
//! A file nested more than 256 levels deep is refused before anything parses it ([`bounded`]): psychoscript-std parses
//! modules on threads with the default stack and without psychoscript's nesting guard, and the parser recurses once a
//! level. The bound reads the file without parsing it, so it is a safety net for a file written by hand, not a proof.
//!
//! psychoscript bounds the loops between a regular expression's matches, not one backtracking match, so a pattern
//! whose match takes exponential time holds the UI thread past the CPU budget. [`screen`] refuses the shapes that do,
//! in a plugin's regular expression literals and in `RegExp(...)` and `new RegExp(...)` whose pattern is a string
//! literal. A repeat here is one whose count varies (`*`, `+`, `?`, `{1,2}`); a part is repeated when it can run
//! unbounded or 8 or more times (`{50}`, `{1,50}`).
//!
//! - a repeat inside a repeated part, unless each turn needs a character the inner repeat cannot match: `(a+)+` and
//!   `(a?a)+` are refused, `(\w+,)*` is not;
//! - a choice in a repeated part whose branches can start with the same character: `(a|a)*`, `(x(?:a|ab))+`;
//! - a back-reference in a repeated part;
//! - two unbounded repeats with only empty matches between them, when what the first can end with the second can
//!   start with: `.*.*`, `(.*)(.*)`, `\d+\d+`. `.*foo.*` and `\d+\.?\d+` are not.
//!
//! A pattern built at runtime is not screened, nor is a polynomial one with something between its repeats
//! (`.*x.*y`): either can hold the UI thread for as long as its match takes.

use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression, Expression, NewExpression, Program, RegExpLiteral};
use oxc_ast_visit::{Visit, walk};
use oxc_regular_expression::ast::{
    Alternative, CharacterClass, CharacterClassContents, CharacterClassContentsKind, CharacterClassEscapeKind,
    Disjunction, Quantifier, Term,
};
use oxc_regular_expression::{ConstructorParser, LiteralParser, Options};
use oxc_span::Span;

/// The most levels a file nests.
const FILE_NESTING: usize = 256;

/// The most groups and classes a screened pattern nests: the pattern parser recurses once a level.
const NESTING: usize = 64;

/// The largest code point.
const MAX: u32 = 0x10_ffff;

/// Refuses `code`, in `path`, when it may nest deeper than its parsers recurse safely.
pub(crate) fn bounded(path: &str, code: &str) -> Result<(), String> {
    match code_nesting(code, path.ends_with(".ts")) > FILE_NESTING {
        true => Err(format!("{path}: nested more than {FILE_NESTING} levels deep")),
        false => Ok(()),
    }
}

/// Refuses the first runaway pattern of `program`, parsed from `code` in `path`.
pub(crate) fn screen(path: &str, code: &str, program: &Program) -> Result<(), String> {
    let mut screen = Screen { code, refused: None };
    screen.visit_program(program);
    let Some((span, why)) = screen.refused else { return Ok(()) };
    let before = &code[..span.start as usize];
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = before[before.rfind('\n').map_or(0, |at| at + 1)..].encode_utf16().count() + 1;
    let shown = &code[span.start as usize..span.end as usize];
    Err(format!("{path}:{line}:{col}: the regular expression {shown} is refused: {why}"))
}

/// How deep `code` may nest, read without parsing: its brackets outside strings, templates' text, comments and
/// regular expressions, and in each item the run of what the parsers recurse through without a bracket: prefix
/// operators, assignments, arrows, conditionals and keywords such as `if` and `typeof`. A line break ends an item only
/// after a value. In `typescript`, each `<` nests until a `>`, a `;`, its bracket's end or the next statement closes
/// it, and neither a `,` nor a line break ends an item it holds, as in `B<0,\nB<0, ..>>`; type operators such as
/// `keyof` nest too. `<=`, `<<=` and a `<<` before a number or `(` open no list.
fn code_nesting(code: &str, typescript: bool) -> usize {
    let bytes = code.as_bytes();
    let (mut at, mut depth, mut run, mut deepest) = (0, 0usize, 0usize, 0usize);
    // Whether the last token ends a value, after which `/` divides; otherwise it starts a regular expression.
    let mut value = false;
    // Whether the last token is a word TypeScript reads as a type operator or as a name, after which a `/` is read as
    // dividing: a regular expression's text then counts, which can only count more.
    let mut divides = false;
    // Whether a line break comes after the last token: a `!` after one starts an operand.
    let mut newline = false;
    // The `<` open, and how many were open as each bracket opened, which its `;` and closing restore.
    let (mut angles, mut outer) = (0usize, Vec::new());
    // The depth of each template substitution open, whose `}` resumes its template's text.
    let mut substitutions = Vec::new();
    let mut template = false;
    // Whether each open `(` holds a statement's condition (`if (..)`), after whose `)` a `/` starts a regular
    // expression, and whether the last token is a keyword that takes one.
    let (mut parens, mut condition) = (Vec::new(), false);
    let next = |at: usize| bytes.get(at + 1).copied().unwrap_or(0);
    while at < bytes.len() {
        let byte = bytes[at];
        if template {
            match byte {
                b'\\' => at += 1,
                b'`' => (template, value) = (false, true),
                b'$' if next(at) == b'{' => {
                    at += 1;
                    depth += 1;
                    substitutions.push(depth);
                    outer.push(angles);
                    (template, value) = (false, false);
                }
                _ => {}
            }
            at += 1;
            deepest = deepest.max(depth + angles + run);
            continue;
        }
        // Blanks and comments keep what the last token said.
        let (keyword, either, broken) = (condition, divides, newline);
        if !(matches!(byte, b' ' | b'\t' | b'\r' | b'\n') || (byte == b'/' && matches!(next(at), b'/' | b'*'))) {
            (condition, divides, newline) = (false, false, false);
        }
        // Whether the item is in a list of types: a `<` opened since its bracket is open.
        let listed = angles > outer.last().copied().unwrap_or(0);
        match byte {
            b'\n' if value && !listed => (run, newline) = (0, true),
            b'\n' => newline = true,
            b';' => (run, value, angles) = (0, false, outer.last().copied().unwrap_or(0)),
            b',' if listed => value = false,
            b',' => (run, value) = (0, false),
            b'{' => {
                outer.push(angles);
                (depth, run, value) = (depth + 1, 0, false);
            }
            b'(' => {
                parens.push(keyword);
                outer.push(angles);
                (depth, value) = (depth + 1, false);
            }
            b'[' => {
                outer.push(angles);
                (depth, value) = (depth + 1, false);
            }
            b'}' if substitutions.last() == Some(&depth) => {
                substitutions.pop();
                angles = outer.pop().unwrap_or(angles);
                (depth, template) = (depth - 1, true);
            }
            b'}' => {
                angles = outer.pop().unwrap_or(angles);
                (depth, run, value) = (depth.saturating_sub(1), 0, false);
            }
            b')' => {
                angles = outer.pop().unwrap_or(angles);
                (depth, value) = (depth.saturating_sub(1), !parens.pop().unwrap_or(false));
            }
            b']' => {
                angles = outer.pop().unwrap_or(angles);
                (depth, value) = (depth.saturating_sub(1), true);
            }
            b'`' => template = true,
            b'\'' | b'"' => {
                at = skip(bytes, at, |b| b == byte);
                value = true;
            }
            b'/' if next(at) == b'/' => at = code[at..].find('\n').map_or(bytes.len(), |end| at + end) - 1,
            b'/' if next(at) == b'*' => at = code[at + 2..].find("*/").map_or(bytes.len() - 1, |end| at + end + 3),
            b'/' if !value && !either => {
                let mut class = false;
                at = skip(bytes, at, |b| {
                    match b {
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' => return !class,
                        _ => {}
                    }
                    false
                });
                value = true;
            }
            // TypeScript's non-null `x!` ends a value as `x` does, and nests: `x!!`. After a line break it is a prefix.
            b'!' if typescript && value && !broken && next(at) != b'=' => run += 1,
            b'!' | b'~' => (run, value) = (run + 1, false),
            b'+' | b'-' if next(at) == byte => {
                at += 1;
                run += usize::from(!value);
            }
            b'+' | b'-' => (run, value) = (run + usize::from(!value), false),
            b'=' if next(at) == b'=' => {
                while next(at) == b'=' {
                    at += 1;
                }
                value = false;
            }
            b'=' => (at, run, value) = (at + usize::from(next(at) == b'>'), run + 1, false),
            b'?' if matches!(next(at), b'.' | b'?') => (at, value) = (at + 1, false),
            b'?' => (run, value) = (run + 1, false),
            // No type starts with `=`, so `<=` compares and `<<=` assigns. Before a type parameter `<<` is two `<`
            // (`A<<T>() => R>`); before a digit or `(` it shifts.
            b'<' if next(at) == b'=' => (at, value) = (at + 1, false),
            b'<' if next(at) == b'<' && next(at + 1) == b'=' => (at, run, value) = (at + 2, run + 1, false),
            b'<' if next(at) == b'<' && (!typescript || shifts(&bytes[at + 2..])) => (at, value) = (at + 1, false),
            b'<' if typescript => (angles, value) = (angles + 1, false),
            // A `>` may close a list of types, after which a `/` divides: `f<T> / 2`.
            b'>' if typescript => (angles, value) = (angles - usize::from(listed), true),
            byte if word(byte) => {
                let end = bytes[at..].iter().position(|&b| !word(b)).map_or(bytes.len(), |len| at + len);
                let name = &bytes[at..end];
                // A word on a new line after a value starts a statement unless it continues an expression or a type:
                // no list of types holds it, so a `<` still open compared.
                if broken && value && !matches!(name, b"as" | b"satisfies" | b"extends" | b"is" | b"in" | b"instanceof")
                {
                    (run, angles) = (0, outer.last().copied().unwrap_or(0));
                }
                divides = typescript && matches!(name, b"keyof" | b"readonly" | b"unique" | b"infer");
                let nests = divides
                    || matches!(name, b"if" | b"else" | b"typeof" | b"void" | b"delete" | b"await" | b"new" | b"yield");
                run += usize::from(nests);
                condition = matches!(name, b"if" | b"while" | b"for" | b"with" | b"catch");
                // TypeScript's `void` is a type too, after which a `/` divides: `x as void / 2`.
                value = (typescript && name == b"void")
                    || (!nests
                        && !matches!(name, b"return" | b"case" | b"do" | b"throw" | b"in" | b"of" | b"instanceof"));
                at = end - 1;
            }
            b' ' | b'\t' | b'\r' => {}
            _ => value = false,
        }
        at += 1;
        deepest = deepest.max(depth + angles + run);
    }
    deepest
}

/// Whether the token at the start of `rest` is a number or a `(`, which no type parameter starts with.
fn shifts(rest: &[u8]) -> bool {
    rest.iter().find(|b| !b.is_ascii_whitespace()).is_some_and(|&b| b.is_ascii_digit() || b == b'(')
}

/// Whether `byte` is part of a name, a keyword or a number.
fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | 0x80..=0xff)
}

/// Past the string or regular expression that starts at `start` to the byte `ends` accepts, unescaped. One that
/// reaches the end of its line is not one: its first byte is read as code.
fn skip(bytes: &[u8], start: usize, mut ends: impl FnMut(u8) -> bool) -> usize {
    let mut at = start + 1;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'\\' => at += 1,
            b'\n' => return start,
            byte if ends(byte) => return at,
            _ => {}
        }
        at += 1;
    }
    start
}

/// How deep `pattern`'s groups and classes nest, which its parser recurses through. In a class a bracket is a character
/// but another class's under the `v` flag (`sets`), and an escaped one is a character.
fn pattern_nesting(pattern: &[u8], sets: bool) -> usize {
    let (mut depth, mut deepest, mut classes, mut escaped) = (0usize, 0, 0usize, false);
    for &byte in pattern {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'[' if classes == 0 || sets => (depth, classes) = (depth + 1, classes + 1),
            b']' if classes > 0 => (depth, classes) = (depth - 1, classes - 1),
            b'(' if classes == 0 => depth += 1,
            b')' if classes == 0 => depth = depth.saturating_sub(1),
            _ => {}
        }
        deepest = deepest.max(depth);
    }
    deepest
}

struct Screen<'s> {
    code: &'s str,
    refused: Option<(Span, &'static str)>,
}

impl Screen<'_> {
    /// Checks the `RegExp` call or construction `callee(arguments)` when its pattern is a string literal.
    fn construct(&mut self, span: Span, callee: &Expression, arguments: &[Argument]) {
        let literal = |at: usize| match arguments.get(at) {
            Some(Argument::StringLiteral(text)) => {
                Some((&self.code[text.span.start as usize..text.span.end as usize], text.value.as_bytes()))
            }
            _ => None,
        };
        if let Expression::Identifier(name) = callee
            && name.name == "RegExp"
            && let Some((pattern, decoded)) = literal(0)
        {
            self.check(span, (pattern, decoded), literal(1), false);
        }
    }

    /// Checks `pattern`, a literal's text between its slashes or a constructor's quoted string, with `flags`, each
    /// beside the bytes it reads as.
    fn check(&mut self, span: Span, pattern: (&str, &[u8]), flags: Option<(&str, &[u8])>, literal: bool) {
        if self.refused.is_some() {
            return;
        }
        let has = |flag: u8| flags.is_some_and(|(_, decoded)| decoded.contains(&flag));
        if pattern_nesting(pattern.1, has(b'v')) > NESTING {
            self.refused = Some((span, "it nests more than 64 groups deep"));
            return;
        }
        let allocator = Allocator::default();
        let (pattern, flags) = (pattern.0, flags.map(|(source, _)| source));
        let parsed = match literal {
            true => LiteralParser::new(&allocator, pattern, flags, Options::default()).parse(),
            false => ConstructorParser::new(&allocator, pattern, flags, Options::default()).parse(),
        };
        // An invalid pattern is the program's own error when it runs.
        if let Ok(parsed) = parsed {
            let walk = Walk { fold: has(b'i') };
            self.refused = walk.disjunction(&parsed.body, None).err().map(|why| (span, why));
        }
    }
}

impl<'a> Visit<'a> for Screen<'_> {
    fn visit_reg_exp_literal(&mut self, it: &RegExpLiteral<'a>) {
        let raw = &self.code[it.span.start as usize + 1..it.span.end as usize];
        let (pattern, flags) = raw.rsplit_once('/').unwrap_or((raw, ""));
        self.check(it.span, (pattern, pattern.as_bytes()), Some((flags, flags.as_bytes())), true);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        self.construct(it.span, &it.callee, &it.arguments);
        walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        self.construct(it.span, &it.callee, &it.arguments);
        walk::walk_new_expression(self, it);
    }
}

type Screened = Result<(), &'static str>;

/// Walks a parsed pattern for the runaway shapes; `fold` is its `i` flag.
struct Walk {
    fold: bool,
}

impl Walk {
    /// `turn` holds, in a repeated part, the characters each turn must match on the way here.
    fn disjunction(&self, it: &Disjunction, turn: Option<&[Chars]>) -> Screened {
        if turn.is_some() && self.ambiguous(it) {
            return Err("a repeated choice has branches that can start alike");
        }
        it.body.iter().try_for_each(|alternative| self.alternative(alternative, turn))
    }

    fn alternative(&self, it: &Alternative, turn: Option<&[Chars]>) -> Screened {
        self.adjacent(&it.body)?;
        let turn: Option<Vec<Chars>> =
            turn.map(|outer| outer.iter().cloned().chain(it.body.iter().filter_map(|term| self.atom(term))).collect());
        it.body.iter().try_for_each(|term| self.term(term, turn.as_deref()))
    }

    /// Refuses two unbounded repeats in `terms` with only empty matches between them, when what the first can end with
    /// the second can start with.
    fn adjacent(&self, terms: &[Term]) -> Screened {
        let mut open: Option<Chars> = None;
        for term in terms.iter().map(unwrap) {
            match term {
                Term::Quantifier(repeat) if repeat.max.is_none() => {
                    if open.is_some_and(|end| end.meets(&self.edge(&repeat.body, false))) {
                        return Err("two repeats next to each other can match the same text");
                    }
                    open = Some(self.edge(&repeat.body, true));
                }
                _ if empty(term) => {}
                _ => open = None,
            }
        }
        Ok(())
    }

    fn term(&self, it: &Term, turn: Option<&[Chars]>) -> Screened {
        match it {
            Term::Quantifier(repeat) => {
                let matched = self.chars(&repeat.body);
                if varies(repeat) && turn.is_some_and(|turn| turn.iter().all(|needed| needed.meets(&matched))) {
                    return Err("a repeat inside a repeat can split the same text many ways");
                }
                self.term(&repeat.body, if repeats(repeat) { Some(&[]) } else { turn })
            }
            Term::LookAroundAssertion(look) => self.disjunction(&look.body, turn),
            Term::IndexedReference(_) | Term::NamedReference(_) if turn.is_some() => {
                Err("a back-reference is repeated")
            }
            _ if let Some(choice) = group(it) => self.disjunction(choice, turn),
            _ => Ok(()),
        }
    }

    /// Whether two of `choice`'s branches can start with the same character.
    fn ambiguous(&self, choice: &Disjunction) -> bool {
        let starts: Vec<Chars> = choice.body.iter().map(|branch| self.edges(&branch.body, false)).collect();
        starts.iter().enumerate().any(|(at, start)| starts[at + 1..].iter().any(|other| start.meets(other)))
    }

    /// The characters a sequence can start with, or with `end` end with; any, if it can match nothing.
    fn edges(&self, terms: &[Term], end: bool) -> Chars {
        let mut chars = Chars::default();
        let mut each = |term: &Term| {
            chars.add(&self.edge(term, end));
            nullable(term)
        };
        let nullable = match end {
            true => terms.iter().rev().all(&mut each),
            false => terms.iter().all(&mut each),
        };
        if nullable { Chars::any() } else { chars }
    }

    /// The characters `it` can start with, or with `end` end with.
    fn edge(&self, it: &Term, end: bool) -> Chars {
        match it {
            Term::Quantifier(repeat) => self.edge(&repeat.body, end),
            _ if let Some(choice) = group(it) => self.union(choice, |branch| self.edges(&branch.body, end)),
            _ => self.chars(it),
        }
    }

    /// Every character `it` can match.
    fn chars(&self, it: &Term) -> Chars {
        match it {
            Term::Quantifier(repeat) => self.chars(&repeat.body),
            Term::BoundaryAssertion(_) | Term::LookAroundAssertion(_) => Chars::default(),
            _ if let Some(choice) = group(it) => self.union(choice, |branch| {
                let mut chars = Chars::default();
                branch.body.iter().for_each(|term| chars.add(&self.chars(term)));
                chars
            }),
            _ => self.atom(it).unwrap_or_else(Chars::any),
        }
    }

    fn union(&self, choice: &Disjunction, each: impl Fn(&Alternative) -> Chars) -> Chars {
        let mut chars = Chars::default();
        choice.body.iter().for_each(|branch| chars.add(&each(branch)));
        chars
    }

    /// The characters a one-character term matches.
    fn atom(&self, it: &Term) -> Option<Chars> {
        Some(match it {
            Term::Character(c) => self.range(Chars::default(), c.value, c.value),
            Term::CharacterClassEscape(escape) => self.escape(escape.kind),
            Term::CharacterClass(class) => self.class(class),
            Term::Dot(_) | Term::UnicodePropertyEscape(_) => Chars::any(),
            _ => return None,
        })
    }

    fn class(&self, class: &CharacterClass) -> Chars {
        // An intersection or a subtraction, a property, a nested class or a set of strings: any character.
        if !matches!(class.kind, CharacterClassContentsKind::Union) {
            return Chars::any();
        }
        let mut chars = Chars::default();
        for item in &class.body {
            chars = match item {
                CharacterClassContents::CharacterClassRange(range) => {
                    self.range(chars, range.min.value, range.max.value)
                }
                CharacterClassContents::Character(c) => self.range(chars, c.value, c.value),
                CharacterClassContents::CharacterClassEscape(escape) => {
                    chars.add(&self.escape(escape.kind));
                    chars
                }
                _ => return Chars::any(),
            };
        }
        if class.negative { chars.complement() } else { chars }
    }

    fn escape(&self, kind: CharacterClassEscapeKind) -> Chars {
        const DIGITS: &[(u32, u32)] = &[(0x30, 0x39)];
        const WORD: &[(u32, u32)] = &[(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)];
        const SPACE: &[(u32, u32)] = &[
            (0x09, 0x0d),
            (0x20, 0x20),
            (0xa0, 0xa0),
            (0x1680, 0x1680),
            (0x2000, 0x200a),
            (0x2028, 0x2029),
            (0x202f, 0x202f),
            (0x205f, 0x205f),
            (0x3000, 0x3000),
            (0xfeff, 0xfeff),
        ];
        let (ranges, negative) = match kind {
            CharacterClassEscapeKind::D => (DIGITS, false),
            CharacterClassEscapeKind::NegativeD => (DIGITS, true),
            CharacterClassEscapeKind::W => (WORD, false),
            CharacterClassEscapeKind::NegativeW => (WORD, true),
            CharacterClassEscapeKind::S => (SPACE, false),
            CharacterClassEscapeKind::NegativeS => (SPACE, true),
        };
        let chars = ranges.iter().fold(Chars::default(), |chars, &(low, high)| self.range(chars, low, high));
        if negative { chars.complement() } else { chars }
    }

    /// `chars` with `low..=high`, and under `i` the other case of the ASCII letters in it.
    fn range(&self, mut chars: Chars, low: u32, high: u32) -> Chars {
        chars.0.push((low, high));
        if self.fold {
            for (from, to, other) in [(0x41, 0x5a, 0x61), (0x61, 0x7a, 0x41)] {
                let (low, high) = (low.max(from), high.min(to));
                if low <= high {
                    chars.0.push((low - from + other, high - from + other));
                }
            }
        }
        chars
    }
}

/// Whether `repeat`'s count varies.
fn varies(repeat: &Quantifier) -> bool {
    repeat.max.is_none_or(|max| max > repeat.min)
}

/// Whether `repeat` repeats its part: unbounded, or up to 8 or more times.
fn repeats(repeat: &Quantifier) -> bool {
    repeat.max.is_none_or(|max| max >= 8)
}

/// The choice a group holds.
fn group<'t, 'a>(it: &'t Term<'a>) -> Option<&'t Disjunction<'a>> {
    match it {
        Term::CapturingGroup(group) => Some(&group.body),
        Term::IgnoreGroup(group) => Some(&group.body),
        _ => None,
    }
}

/// `it`, out of the groups that hold only it.
fn unwrap<'t, 'a>(it: &'t Term<'a>) -> &'t Term<'a> {
    match group(it).map(|choice| choice.body.as_slice()) {
        Some([branch]) if branch.body.len() == 1 => unwrap(&branch.body[0]),
        _ => it,
    }
}

/// Whether `it` can match the empty string.
fn nullable(it: &Term) -> bool {
    match it {
        Term::Quantifier(repeat) => repeat.min == 0 || nullable(&repeat.body),
        _ if let Some(choice) = group(it) => choice.body.iter().any(|branch| branch.body.iter().all(nullable)),
        Term::BoundaryAssertion(_)
        | Term::LookAroundAssertion(_)
        | Term::IndexedReference(_)
        | Term::NamedReference(_) => true,
        _ => false,
    }
}

/// Whether `it` matches only the empty string.
fn empty(it: &Term) -> bool {
    match it {
        Term::Quantifier(repeat) => repeat.max == Some(0) || empty(&repeat.body),
        _ if let Some(choice) = group(it) => choice.body.iter().all(|branch| branch.body.iter().all(empty)),
        Term::BoundaryAssertion(_) | Term::LookAroundAssertion(_) => true,
        _ => false,
    }
}

/// A set of characters, as code point ranges.
#[derive(Clone, Default)]
struct Chars(Vec<(u32, u32)>);

impl Chars {
    fn any() -> Self {
        Self(vec![(0, MAX)])
    }

    fn add(&mut self, other: &Chars) {
        self.0.extend_from_slice(&other.0);
    }

    fn meets(&self, other: &Chars) -> bool {
        self.0.iter().any(|a| other.0.iter().any(|b| a.0 <= b.1 && b.0 <= a.1))
    }

    /// Every character but these.
    fn complement(mut self) -> Self {
        self.0.sort_unstable();
        let (mut gaps, mut next) = (Vec::new(), 0);
        for (low, high) in self.0 {
            if low > next {
                gaps.push((next, low - 1));
            }
            next = next.max(high + 1);
        }
        if next <= MAX {
            gaps.push((next, MAX));
        }
        Self(gaps)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_comment_or_a_condition_ends_before_a_regular_expression() {
        let nesting = |code: &str| super::code_nesting(code, true);
        assert_eq!(nesting("if (a) /(((/.test(b)"), nesting("if (a) b.test(c)"));
        assert_eq!(nesting("/**/ a([[0]]) / 2"), nesting("a([[0]]) / 2"));
        // After TypeScript's `a!`, which nests, a `/` divides; after a line break, `!` is a prefix and `/` starts a
        // regular expression.
        assert_eq!(nesting("f(a! / 2) / 3\nb"), nesting("f(a / 2) / 3\nb") + 1);
        assert_eq!(nesting("f()\n!/`/.test(s)\n[0]"), nesting("f()\n!/a/.test(s)\n[0]"));
        // A comparison and a closed list of types hold no item open past their lines.
        let lines =
            "const narrow = width < 80\nconst wide = width > 120\nif (narrow) { f<A, B>(a, b) }\ntype F = () => void\n";
        assert!(nesting(&lines.repeat(200)) < 10, "{}", nesting(&lines.repeat(200)));
    }

    #[test]
    fn a_comparison_or_a_shift_holds_no_list_past_its_statement() {
        let lines = |line: &str| (0..300).map(|n| line.replace('N', &n.to_string()) + "\n").collect::<String>();
        for line in ["const aN = N < 5", "const aN = N <= 5", "const aN = N << 1", "const aN = 1 << n", "a < b"] {
            for code in [lines(line), format!("function f() {{\n{}}}", lines(line))] {
                assert_eq!(super::bounded("init.ts", &code), Ok(()), "{line}");
            }
        }
        assert_eq!(super::bounded("init.ts", &format!("const flags = {{\n{}}}", lines("aN: 1 << N,"))), Ok(()));
        // `<<` before a type parameter opens two lists.
        for open in ["B<0, ", "B<\n", "B<0\n, ", "A<<T>() => 0, "] {
            let code = format!("type A = {}x{}", open.repeat(300), ">".repeat(300));
            assert!(super::bounded("init.ts", &code).is_err(), "{open:?}");
        }
    }
}
