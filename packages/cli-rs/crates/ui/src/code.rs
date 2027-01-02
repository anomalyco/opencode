//! Syntax highlighting and numbered code views.

use std::cell::RefCell;
use std::sync::Arc;

use opentui::prelude::*;
use opentui::syntax::SyntaxTheme;
use opentui::widget::{Code, LineNumbers};

use crate::theme::{Paints, Theme, contrast};

/// Maps theme tokens to capture styles for code, Markdown and the prompt. Shared: every call in an equal theme
/// returns a clone of one `Arc`, which OpenTUI's views keep instead of a copy each.
pub fn syntax_theme(theme: &Theme) -> Arc<SyntaxTheme> {
    SHARED.with_borrow_mut(|shared| {
        if let Some((_, syntax)) = shared.iter().find(|(kept, _)| kept == theme) {
            return syntax.clone();
        }
        let syntax = Arc::new(styles(theme));
        // A few at once: each surface (page, dialog) is a theme of its own.
        if shared.len() == 4 {
            shared.remove(0);
        }
        shared.push((theme.clone(), syntax.clone()));
        syntax
    })
}

/// The permission command row's variant: calls (`function.call`, `function.method.call`) read in the function
/// color so the command name stands apart from its arguments. Fresh per theme; the shared table in `styles`
/// stays untouched. Keep equal to TS `generateCommandRowSyntax` (packages/theme/src/tui/syntax.ts).
fn command_row_styles(theme: &Theme) -> SyntaxTheme {
    let mut styles = styles(theme);
    for name in ["function.call", "function.method.call"] {
        if let Some(mut style) = styles.get(name) {
            style.fg = Some(theme.syntax.function);
            styles.set(name, style);
        }
    }
    styles
}

/// Cached like `syntax_theme`, but in its own slot so overriding calls never repaints shared views.
pub fn command_row_syntax_theme(theme: &Theme) -> Arc<SyntaxTheme> {
    COMMAND_ROW.with_borrow_mut(|shared| {
        if let Some((_, syntax)) = shared.iter().find(|(kept, _)| kept == theme) {
            return syntax.clone();
        }
        let syntax = Arc::new(command_row_styles(theme));
        if shared.len() == 4 {
            shared.remove(0);
        }
        shared.push((theme.clone(), syntax.clone()));
        syntax
    })
}

thread_local! {
    static COMMAND_ROW: RefCell<Vec<(Theme, Arc<SyntaxTheme>)>> = const { RefCell::new(Vec::new()) };
    static SHARED: RefCell<Vec<(Theme, Arc<SyntaxTheme>)>> = const { RefCell::new(Vec::new()) };
}

fn styles(theme: &Theme) -> SyntaxTheme {
    let syntax = &theme.syntax;
    let markdown = &theme.markdown;
    let feedback = &theme.text.feedback;
    let fg = |color: Color| Style::new().fg(color);
    let categorical = theme.categorical();
    let rules = [
        (&["default"][..], fg(theme.text.base)),
        (&["prompt"], fg(theme.accent().step(200))),
        (&["extmark.file"], fg(feedback.warning.base).bold()),
        (&["extmark.agent"], fg(categorical[0].step(200)).bold()),
        (&["extmark.skill"], fg(categorical.get(1).unwrap_or(&categorical[0]).step(200)).bold()),
        (&["extmark.paste"], fg(paste_text(theme)).bg(feedback.warning.base).bold()),
        (&["comment", "comment.documentation"], fg(syntax.comment).italic()),
        (&["string", "symbol", "character.special", "character"], fg(syntax.string)),
        (&["number", "boolean", "constant", "float"], fg(syntax.number)),
        (
            &["keyword.return", "keyword.conditional", "keyword.repeat", "keyword.coroutine"],
            fg(syntax.keyword).italic(),
        ),
        (&["keyword.type"], fg(syntax.r#type).bold().italic()),
        (&["keyword.function", "function.method"], fg(syntax.function)),
        (&["keyword"], fg(syntax.keyword).italic()),
        (&["keyword.import", "string.escape", "string.regexp", "tag.attribute", "keyword.export"], fg(syntax.keyword)),
        (
            &["operator", "keyword.operator", "punctuation.delimiter", "keyword.conditional.ternary"],
            fg(syntax.operator),
        ),
        (
            &[
                "variable",
                "variable.parameter",
                "function.method.call",
                "function.call",
                "property",
                "parameter",
                "field",
            ],
            fg(syntax.variable),
        ),
        (&["variable.member", "function", "constructor"], fg(syntax.function)),
        (&["type", "module", "class", "namespace"], fg(syntax.r#type)),
        (&["type.definition"], fg(syntax.r#type).bold()),
        (&["punctuation", "punctuation.bracket"], fg(syntax.punctuation)),
        (
            &[
                "variable.builtin",
                "type.builtin",
                "function.builtin",
                "module.builtin",
                "constant.builtin",
                "variable.super",
            ],
            fg(feedback.error.base),
        ),
        (&["keyword.directive", "keyword.modifier", "keyword.exception"], fg(syntax.keyword).italic()),
        (&["punctuation.special", "tag.delimiter"], fg(syntax.operator)),
        (
            &[
                "markup.heading",
                "markup.heading.2",
                "markup.heading.3",
                "markup.heading.4",
                "markup.heading.5",
                "markup.heading.6",
            ],
            fg(markdown.heading).bold(),
        ),
        (&["markup.heading.1"], fg(markdown.heading).bold().underline()),
        (&["markup.bold", "markup.strong"], fg(markdown.strong).bold()),
        (&["markup.italic"], fg(markdown.emphasis).italic()),
        (&["markup.list"], fg(markdown.list_item)),
        (&["markup.quote"], fg(markdown.block_quote).italic()),
        (&["markup.raw", "markup.raw.block"], fg(markdown.code)),
        (&["markup.raw.inline"], fg(markdown.code).bg(theme.background.base)),
        (&["markup.link", "markup.link.url", "string.special", "string.special.url"], fg(markdown.link).underline()),
        (&["markup.link.label"], fg(markdown.link_text).underline()),
        (&["label"], fg(markdown.link_text)),
        (&["spell", "nospell"], fg(theme.text.base)),
        (&["markup.underline"], fg(theme.text.base).underline()),
        (&["comment.error"], fg(feedback.error.base).italic().bold()),
        (&["comment.warning"], fg(feedback.warning.base).italic().bold()),
        (&["comment.todo", "comment.note"], fg(feedback.info.base).italic().bold()),
        (&["attribute", "annotation"], fg(feedback.warning.base)),
        (&["tag"], fg(feedback.error.base)),
        (&["markup.strikethrough", "markup.list.unchecked", "debug"], fg(theme.text.muted)),
        (&["markup.list.checked"], fg(feedback.success.base)),
        (&["diff.plus"], fg(theme.diff.text.added).bg(theme.diff.background.added)),
        (&["diff.minus"], fg(theme.diff.text.removed).bg(theme.diff.background.removed)),
        (&["diff.delta"], fg(theme.diff.text.context).bg(theme.diff.background.context)),
        (&["error"], fg(feedback.error.base).bold()),
        (&["warning"], fg(feedback.warning.base).bold()),
        (&["info"], fg(feedback.info.base)),
    ];
    let mut styles = SyntaxTheme::new().first_part_fallback();
    for (scopes, style) in rules {
        for scope in scopes {
            styles.set(*scope, style);
        }
    }
    styles
}

/// The page color: dark in dark mode, light in light mode. A transparent page (the system theme) still carries the
/// terminal's background, which is what shows through: the terminal's background or text, whichever reads better on
/// the chip, drawn opaque; black or white when neither reaches 4.5:1 (`readableOn`).
fn paste_text(theme: &Theme) -> Color {
    let page = theme.background.base;
    if page.a == 255 {
        return page;
    }
    let chip = theme.text.feedback.warning.base;
    // The first of the best, as TypeScript's `reduce` keeps it on a tie.
    let best = |first: Color, rest: &[Color]| {
        rest.iter().fold(first, |best, &color| if contrast(color, chip) > contrast(best, chip) { color } else { best })
    };
    let chosen = best(
        Color::rgb(page.r, page.g, page.b),
        &[Color::rgb(theme.text.base.r, theme.text.base.g, theme.text.base.b)],
    );
    if contrast(chosen, chip) >= 4.5 {
        return chosen;
    }
    best(chosen, &[Color::rgb(0, 0, 0), Color::rgb(255, 255, 255)])
}

/// Read-only code in the theme's text color, highlighted as `filetype` (`<code conceal={false} fg={text.base}>`).
/// It shows all its lines, wraps at a word as Core's `<code>` does, and takes no focus, as in the transcript. Its
/// text is final, so it keeps no parse tree for appends: a caller with new text builds a new view.
pub fn view(app: &App, theme: &Theme, syntax: &Arc<SyntaxTheme>, filetype: Option<&str>, content: &str) -> Code {
    crate::grammars::register();
    Code::new(app)
        .fg(theme.text.base)
        .syntax_theme(syntax.clone())
        .filetype(filetype)
        .set_code(content)
        .finish()
        .wrap(WrapMode::Word)
        .focusable(false)
}

/// The shell command line: a muted `$` prompt and the command, highlighted as bash. The colors are parameters so
/// the mini (whose theme is not the ui `Theme`) passes its own; the `Code` is built exactly as `view` builds it.
pub fn command(app: &App, syntax: &Arc<SyntaxTheme>, muted: Color, base: Color, command: &str) -> View {
    crate::grammars::register();
    let code = Code::new(app)
        .fg(base)
        .syntax_theme(syntax.clone())
        .filetype(Some("bash"))
        .set_code(command)
        .finish()
        .wrap(WrapMode::Word)
        .focusable(false)
        .min_width(0);
    View::new(app).row().gap(1).child(&Text::new(app, "$").fg(muted)).child(&code.grow(1.0).basis(Length::Auto))
}

/// [`view`], restyled in place by `paints`: the code keeps its highlight.
pub fn view_painted(app: &App, theme: &Theme, filetype: Option<&str>, content: &str, paints: &Paints) -> Code {
    let code = view(app, theme, &syntax_theme(theme), filetype, content);
    let painted = code.clone();
    paints.keep(move |theme| {
        painted.fg(theme.text.base).syntax_theme(syntax_theme(theme));
    });
    code
}

/// `code` with muted line numbers, as the Write tool shows a file (`<line_number fg={text.muted} minWidth={3}
/// paddingRight={1}>`).
pub fn numbered(app: &App, theme: &Theme, code: &Code) -> LineNumbers {
    // Core's gutter grows its target to the rest of the row.
    code.grow(1.0).basis(Length::Auto);
    LineNumbers::new(app, code).fg(theme.text.muted).gutter_min_width(3).gutter_padding(1)
}
