//! The load-time screen of a plugin's files, before anything parses them.
//!
//! A file whose brackets nest more than 256 levels deep is refused: psychoscript-std parses modules on threads with
//! the default stack and without psychoscript's nesting guard, and the parser recurses once a level.
//!
//! psychoscript bounds the loops between a regular expression's matches, not one backtracking match, so a pattern
//! whose match takes exponential time holds the UI thread past the CPU budget. The screen refuses the shapes that do,
//! in a plugin's regular expression literals and in `RegExp(...)` and `new RegExp(...)` whose pattern is a string
//! literal:
//!
//! - an unbounded repeat inside another, unless each outer turn needs a character the inner repeat cannot match:
//!   `(a+)+` is refused, `(\w+,)*` is not;
//! - an unbounded repeat of a choice whose branches can start with the same character: `(a|a)*`, `(a|ab)*`;
//! - a back-reference inside an unbounded repeat;
//! - two unbounded repeats next to each other that can match the same character: `.*.*`, `\d+\d+`. `.*foo.*` is not.
//!
//! A pattern built at runtime is not screened, nor is a polynomial one with something between its repeats
//! (`.*x.*y`): either can hold the UI thread for as long as its match takes.

use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression, Expression, NewExpression, RegExpLiteral};
use oxc_ast_visit::{Visit, walk};
use oxc_regular_expression::ast::{Alternative, CharacterClassContents, CharacterClassEscapeKind, Disjunction, Term};
use oxc_regular_expression::{ConstructorParser, LiteralParser, Options};
use oxc_span::{SourceType, Span};

/// The most levels a file's brackets nest.
const FILE_NESTING: usize = 256;

/// The most groups and classes a screened pattern nests: the pattern parser recurses once a level.
const NESTING: usize = 64;

/// Refuses `code` when it nests too deep, or its first runaway pattern, located in `path`. A file that does not parse
/// passes: the module system reports its syntax error.
pub(crate) fn screen(path: &str, code: &str) -> Result<(), String> {
    if nesting(code) > FILE_NESTING {
        return Err(format!("{path}: nested more than {FILE_NESTING} levels deep"));
    }
    let allocator = Allocator::default();
    let parsed = oxc_parser::Parser::new(&allocator, code, SourceType::mjs()).parse();
    if parsed.fatal_error {
        return Ok(());
    }
    let mut screen = Screen { code, refused: None };
    screen.visit_program(&parsed.program);
    let Some((span, why)) = screen.refused else { return Ok(()) };
    let before = &code[..span.start as usize];
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = before[before.rfind('\n').map_or(0, |at| at + 1)..].encode_utf16().count() + 1;
    let shown = &code[span.start as usize..span.end as usize];
    Err(format!("{path}:{line}:{col}: the regular expression {shown} is refused: {why}"))
}

struct Screen<'s> {
    code: &'s str,
    refused: Option<(Span, &'static str)>,
}

impl Screen<'_> {
    /// Checks the `RegExp` call or construction `callee(arguments)` when its pattern is a string literal.
    fn construct(&mut self, span: Span, callee: &Expression, arguments: &[Argument]) {
        let literal = |at: usize| match arguments.get(at) {
            Some(Argument::StringLiteral(text)) => Some(&self.code[text.span.start as usize..text.span.end as usize]),
            _ => None,
        };
        if let Expression::Identifier(name) = callee
            && name.name == "RegExp"
            && let Some(pattern) = literal(0)
        {
            self.check(span, pattern, literal(1), false);
        }
    }

    /// Checks `pattern`, a literal's text between its slashes or a constructor's quoted string.
    fn check(&mut self, span: Span, pattern: &str, flags: Option<&str>, literal: bool) {
        if self.refused.is_some() {
            return;
        }
        if nesting(pattern) > NESTING {
            self.refused = Some((span, "it nests more than 64 groups deep"));
            return;
        }
        let allocator = Allocator::default();
        let parsed = match literal {
            true => LiteralParser::new(&allocator, pattern, flags, Options::default()).parse(),
            false => ConstructorParser::new(&allocator, pattern, flags, Options::default()).parse(),
        };
        // An invalid pattern is the program's own error when it runs.
        if let Ok(parsed) = parsed {
            let walk = Walk { fold: flags.is_some_and(|flags| flags.contains('i')) };
            self.refused = walk.disjunction(&parsed.body, None).err().map(|why| (span, why));
        }
    }
}

impl<'a> Visit<'a> for Screen<'_> {
    fn visit_reg_exp_literal(&mut self, it: &RegExpLiteral<'a>) {
        let raw = &self.code[it.span.start as usize + 1..it.span.end as usize];
        let (pattern, flags) = raw.rsplit_once('/').unwrap_or((raw, ""));
        self.check(it.span, pattern, Some(flags), true);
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

/// How deep `text`'s brackets nest, counting each unescaped one, in a string or comment too: at least as deep as it
/// parses.
fn nesting(text: &str) -> usize {
    let (mut depth, mut deepest, mut escaped) = (0usize, 0, false);
    for byte in text.bytes() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'(' | b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

type Screened = Result<(), &'static str>;

/// Walks a parsed pattern for the runaway shapes; `fold` is its `i` flag.
struct Walk {
    fold: bool,
}

impl Walk {
    /// `turn` holds, inside an unbounded repeat, the characters each of its turns must match on the way here.
    fn disjunction(&self, it: &Disjunction, turn: Option<&[Chars]>) -> Screened {
        it.body.iter().try_for_each(|alternative| self.alternative(alternative, turn))
    }

    fn alternative(&self, it: &Alternative, turn: Option<&[Chars]>) -> Screened {
        for pair in it.body.windows(2) {
            if let [Term::Quantifier(left), Term::Quantifier(right)] = pair
                && left.max.is_none()
                && right.max.is_none()
                && self.edge(&left.body, true).meets(&self.edge(&right.body, false))
            {
                return Err("two repeats next to each other can match the same text");
            }
        }
        let turn: Option<Vec<Chars>> =
            turn.map(|outer| outer.iter().cloned().chain(it.body.iter().filter_map(|term| self.atom(term))).collect());
        it.body.iter().try_for_each(|term| self.term(term, turn.as_deref()))
    }

    fn term(&self, it: &Term, turn: Option<&[Chars]>) -> Screened {
        match it {
            Term::Quantifier(repeat) if repeat.max.is_none() => {
                let matched = self.chars(&repeat.body);
                if turn.is_some_and(|turn| turn.iter().all(|needed| needed.meets(&matched))) {
                    return Err("a repeat inside a repeat can split the same text many ways");
                }
                if group(&repeat.body).is_some_and(|choice| self.ambiguous(choice)) {
                    return Err("a repeated choice has branches that can start alike");
                }
                self.term(&repeat.body, Some(&[]))
            }
            Term::Quantifier(repeat) => self.term(&repeat.body, turn),
            Term::LookAroundAssertion(look) => self.disjunction(&look.body, turn),
            _ if let Some(choice) = group(it) => self.disjunction(choice, turn),
            Term::IndexedReference(_) | Term::NamedReference(_) if turn.is_some() => {
                Err("a back-reference is repeated")
            }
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
        let mut chars = Chars::default();
        match it {
            Term::Character(c) => self.range(&mut chars, c.value, c.value),
            Term::CharacterClassEscape(escape) => self.escape(&mut chars, escape.kind),
            Term::CharacterClass(class) if !class.negative => {
                for item in &class.body {
                    match item {
                        CharacterClassContents::CharacterClassRange(range) => {
                            self.range(&mut chars, range.min.value, range.max.value)
                        }
                        CharacterClassContents::Character(c) => self.range(&mut chars, c.value, c.value),
                        CharacterClassContents::CharacterClassEscape(escape) => self.escape(&mut chars, escape.kind),
                        _ => return Some(Chars::any()),
                    }
                }
            }
            Term::Dot(_) | Term::CharacterClass(_) | Term::UnicodePropertyEscape(_) => return Some(Chars::any()),
            _ => return None,
        }
        Some(chars)
    }

    fn escape(&self, chars: &mut Chars, kind: CharacterClassEscapeKind) {
        let ranges: &[(u32, u32)] = match kind {
            CharacterClassEscapeKind::D => &[(0x30, 0x39)],
            CharacterClassEscapeKind::W => &[(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)],
            CharacterClassEscapeKind::S => &[
                (0x09, 0x0d),
                (0x20, 0x20),
                (0xa0, 0xa0),
                (0x1680, 0x1680),
                (0x2000, 0x200a),
                (0x2028, 0x202f),
                (0x205f, 0x205f),
                (0x3000, 0x3000),
                (0xfeff, 0xfeff),
            ],
            _ => return chars.any = true,
        };
        ranges.iter().for_each(|&(low, high)| self.range(chars, low, high));
    }

    /// Adds `low..=high`, and under `i` both cases of any ASCII letter in it.
    fn range(&self, chars: &mut Chars, low: u32, high: u32) {
        chars.ranges.push((low, high));
        let letters = |from: u32, to: u32| low <= to && from <= high;
        if self.fold && (letters(0x41, 0x5a) || letters(0x61, 0x7a)) {
            chars.ranges.extend([(0x41, 0x5a), (0x61, 0x7a)]);
        }
    }
}

/// The choice a group holds.
fn group<'t, 'a>(it: &'t Term<'a>) -> Option<&'t Disjunction<'a>> {
    match it {
        Term::CapturingGroup(group) => Some(&group.body),
        Term::IgnoreGroup(group) => Some(&group.body),
        _ => None,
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

/// A set of characters, as code point ranges or any character.
#[derive(Clone, Default)]
struct Chars {
    any: bool,
    ranges: Vec<(u32, u32)>,
}

impl Chars {
    fn any() -> Self {
        Self { any: true, ranges: Vec::new() }
    }

    fn add(&mut self, other: &Chars) {
        self.any |= other.any;
        self.ranges.extend_from_slice(&other.ranges);
    }

    fn meets(&self, other: &Chars) -> bool {
        let some = |chars: &Chars| chars.any || !chars.ranges.is_empty();
        (self.any && some(other))
            || (other.any && some(self))
            || self.ranges.iter().any(|a| other.ranges.iter().any(|b| a.0 <= b.1 && b.0 <= a.1))
    }
}
