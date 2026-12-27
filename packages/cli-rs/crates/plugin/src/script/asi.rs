//! Keeps a module's statements apart where psychoscript-std's import lowering would join them.
//!
//! The lowering rewrites a call of an imported function in place to `(0,ns.f)(...)`. A statement that starts with one
//! would then continue the line before it when that line ends without a semicolon, as `const slot = i` and
//! `regCommand(...)` become `i(0,ns.regCommand)(...)`. [`guard`] puts `;` before each such statement in a statement
//! list, where it is an empty statement, in place of the space before the statement when there is one, so lines and
//! columns stay where they were. It reads a parse without errors: code that does not parse is not repaired.

use std::borrow::Cow;
use std::collections::HashSet;

use oxc_allocator::Vec as ArenaVec;
use oxc_ast::ast::{ChainElement, Expression, Program, SimpleAssignmentTarget, Statement};
use oxc_ast_visit::{Visit, walk};

/// `code`, parsed as `program`, with `;` before each statement that starts with a call of what it imports.
pub(crate) fn guard<'c>(code: &'c str, program: &Program) -> Cow<'c, str> {
    let imported: HashSet<&str> = program
        .body
        .iter()
        .filter_map(|statement| match statement {
            Statement::ImportDeclaration(import) => import.specifiers.as_ref(),
            _ => None,
        })
        .flatten()
        .map(|specifier| specifier.local().name.as_str())
        .collect();
    if imported.is_empty() {
        return Cow::Borrowed(code);
    }
    let mut found = Guard { imported, starts: Vec::new() };
    found.visit_program(program);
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
        let named = |callee: &Expression| matches!(erased(callee), Expression::Identifier(name) if self.imported.contains(name.name.as_str()));
        match erased(it) {
            Expression::CallExpression(call) => named(&call.callee) || self.calls_import(&call.callee),
            Expression::TaggedTemplateExpression(tagged) => named(&tagged.tag) || self.calls_import(&tagged.tag),
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::CallExpression(call) => named(&call.callee) || self.calls_import(&call.callee),
                ChainElement::TSNonNullExpression(ts) => self.calls_import(&ts.expression),
                element => element.as_member_expression().is_some_and(|member| self.calls_import(member.object())),
            },
            Expression::BinaryExpression(binary) => self.calls_import(&binary.left),
            Expression::LogicalExpression(logical) => self.calls_import(&logical.left),
            Expression::ConditionalExpression(conditional) => self.calls_import(&conditional.test),
            Expression::SequenceExpression(sequence) => {
                sequence.expressions.first().is_some_and(|first| self.calls_import(first))
            }
            Expression::AssignmentExpression(assignment) => {
                assignment.left.as_simple_assignment_target().is_some_and(|target| self.assigns_import(target))
            }
            Expression::UpdateExpression(update) => !update.prefix && self.assigns_import(&update.argument),
            it => it.as_member_expression().is_some_and(|member| self.calls_import(member.object())),
        }
    }

    /// [`Guard::calls_import`] for an assignment's target: `f().a = 1`, `f().a! += 1`, `f().a!++`.
    fn assigns_import(&self, it: &SimpleAssignmentTarget) -> bool {
        match it {
            SimpleAssignmentTarget::TSNonNullExpression(ts) => self.calls_import(&ts.expression),
            SimpleAssignmentTarget::TSAsExpression(ts) => self.calls_import(&ts.expression),
            SimpleAssignmentTarget::TSSatisfiesExpression(ts) => self.calls_import(&ts.expression),
            it => it.as_member_expression().is_some_and(|member| self.calls_import(member.object())),
        }
    }
}

/// `it` out of the TypeScript it starts with and the lowering sees through: `f!`, `f<T>`, `f as T`, `f satisfies T`.
fn erased<'e, 'a>(mut it: &'e Expression<'a>) -> &'e Expression<'a> {
    loop {
        it = match it {
            Expression::TSAsExpression(ts) => &ts.expression,
            Expression::TSSatisfiesExpression(ts) => &ts.expression,
            Expression::TSNonNullExpression(ts) => &ts.expression,
            Expression::TSInstantiationExpression(ts) => &ts.expression,
            _ => return it,
        };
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
