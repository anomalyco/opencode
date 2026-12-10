//! Keeps a module's statements apart where psychoscript-std's import lowering would join them.
//!
//! The lowering rewrites a call of an imported function in place to `(0,ns.f)(...)`. A statement that starts with one
//! would then continue the line before it when that line ends without a semicolon, as `const slot = i` and
//! `regCommand(...)` become `i(0,ns.regCommand)(...)`. [`guard`] puts `;` before each such statement in a statement
//! list, where it is an empty statement, in place of the space before the statement when there is one, so lines and
//! columns stay where they were.

use std::borrow::Cow;
use std::collections::HashSet;

use oxc_allocator::{Allocator, Vec as ArenaVec};
use oxc_ast::ast::{ChainElement, Expression, Statement};
use oxc_ast_visit::{Visit, walk};
use oxc_span::SourceType;

/// `code`, with `;` before each statement that starts with a call of what it imports. Code that does not parse is
/// left as it is, for the module system to report.
pub(crate) fn guard(code: &str) -> Cow<'_, str> {
    let allocator = Allocator::default();
    let parsed = oxc_parser::Parser::new(&allocator, code, SourceType::mjs()).parse();
    let imported: HashSet<&str> = parsed
        .program
        .body
        .iter()
        .filter_map(|statement| match statement {
            Statement::ImportDeclaration(import) => import.specifiers.as_ref(),
            _ => None,
        })
        .flatten()
        .map(|specifier| specifier.local().name.as_str())
        .collect();
    let mut found = Guard { imported, starts: Vec::new() };
    found.visit_program(&parsed.program);
    if found.starts.is_empty() {
        return Cow::Borrowed(code);
    }
    found.starts.sort_unstable();
    let mut guarded = String::with_capacity(code.len() + found.starts.len());
    let mut at = 0;
    for start in found.starts {
        let start = start as usize;
        let spaced = matches!(code.as_bytes().get(start.wrapping_sub(1)), Some(b' ' | b'\t'));
        guarded.push_str(&code[at..start - usize::from(spaced)]);
        guarded.push(';');
        at = start;
    }
    guarded.push_str(&code[at..]);
    Cow::Owned(guarded)
}

struct Guard<'s> {
    imported: HashSet<&'s str>,
    starts: Vec<u32>,
}

impl Guard<'_> {
    /// Whether `it`, read from its first token, calls or tags an imported name.
    fn calls_import(&self, it: &Expression) -> bool {
        let named = |callee: &Expression| matches!(callee, Expression::Identifier(name) if self.imported.contains(name.name.as_str()));
        match it {
            Expression::CallExpression(call) => named(&call.callee) || self.calls_import(&call.callee),
            Expression::TaggedTemplateExpression(tagged) => named(&tagged.tag) || self.calls_import(&tagged.tag),
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::CallExpression(call) => named(&call.callee) || self.calls_import(&call.callee),
                element => element.as_member_expression().is_some_and(|member| self.calls_import(member.object())),
            },
            Expression::BinaryExpression(binary) => self.calls_import(&binary.left),
            Expression::LogicalExpression(logical) => self.calls_import(&logical.left),
            Expression::ConditionalExpression(conditional) => self.calls_import(&conditional.test),
            Expression::SequenceExpression(sequence) => {
                sequence.expressions.first().is_some_and(|first| self.calls_import(first))
            }
            _ => it.as_member_expression().is_some_and(|member| self.calls_import(member.object())),
        }
    }
}

impl<'a> Visit<'a> for Guard<'_> {
    fn visit_statements(&mut self, statements: &ArenaVec<'a, Statement<'a>>) {
        for statement in statements {
            if let Statement::ExpressionStatement(it) = statement
                && self.calls_import(&it.expression)
            {
                self.starts.push(it.span.start);
            }
        }
        walk::walk_statements(self, statements);
    }
}
