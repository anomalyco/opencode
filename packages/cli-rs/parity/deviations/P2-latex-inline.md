# P.2: Markdown math in reasoning and plugin Markdown

**TypeScript.** Since #68341 the TUI turns on Core's Markdown math where the LaTeX plugin registers an inline math
renderer (`registerInlineMathRenderer`), in assistant text, reasoning, the compaction summary, and the `/btw` dialog (`useInlineMath` / `createInlineMath` in
`packages/tui/src/ui/inline-math.ts`). `$…$` and `\(…\)` draw on one row through `inlineLatexText`. `$$…$$` and
`\[…\]` reach the `math` fence renderer. TeX that does not render shows as typed, with its delimiters, and with
markers shown (`session.markdown` is `source`) math keeps its source. Other Markdown that a plugin draws does not get the hook, so its math shows as typed: `Energy is $E=mc^2$`.

**Rust.** The same rules apply, and the inline layout gives the same text (the 31 cases of
`crates/latex/src/tests.rs` `inline_math_takes_one_row` and TS's 12 in `packages/latex/src/inline.test.ts`, checked
against `inlineLatexText`). But every Markdown view that the plugin renderers reach turns math on: assistant text, the
compaction summary, reasoning, and plugin Markdown with the plugin fences.

Fences differ as `P2-latex-opentui-tex` says. The rows around a display formula differ as `F16-plugin-fence-margin`
says. `P.2/inline-math` therefore differs only by those two.

**Reason.** Models write `$…$` math in reasoning as often as in answers, and the views share one Markdown setup.