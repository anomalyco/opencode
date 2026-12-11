# U03: the palette searches by word

**TypeScript.** `CommandPaletteDialog` passes each row's title, category, command ID, description and setting keywords to
`DialogSelect`, which adds fuzzysort's scores, title twice, and keeps rows at 0.7 or more
(`packages/tui/src/component/command-palette.tsx`, `packages/tui/src/ui/dialog-select.tsx`). Slash names, aliases, key
descriptions, and the descriptions, paths and values of settings are not searched.

**Rust.** `crates/ui/src/palette.rs` searches all of those, and the `words` a command or setting declares: what other tools
and people call it. The order is the rule on `Index`: a title or name that is the search, a name it starts, words of the
title, words of anything the row says, then loose letters of the title only. A search that finds nothing is tried again
with one slip of the finger in each word and one unknown word among three or more, unless that puts a command that loses
work or is hard to undo first (`TuiCommand::careful`: exit, compact, undo, redo, clear, close tab, queue, stash pop, and
every plugin's command).

The empty palette, a pasted session ID, the `/` popup and every other list are as in TypeScript: `fuzzy` still returns
fuzzysort's order, as the `U.3/fuzzy` and `E.3/fuzzy` fixtures show.

**Reason.** "models", "quit", "login" and "list sessions" found nothing, and adding this text to fuzzysort's sum makes
it worse, because loose letters add up over long text. The rule is tested over every command and setting the client
declares (`crates/tui/tests/all/palette.rs`).
