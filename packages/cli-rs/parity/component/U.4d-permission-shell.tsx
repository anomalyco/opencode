/** @jsxImportSource @opentui/solid */
// P-COMP fixtures of the permission prompt's shell command line: each command of the corpus below (written to
// parity/fixtures/U.4d/corpus.json for Rust) in the real ShellCommand component ($ muted + <code filetype="bash">),
// as the session prompt renders it, plus the wrapping command again at a narrow width so the row's shrink
// behavior is compared. crates/ui/tests/all/permission_shell.rs compares opencode_tui_ui::code::command with them.
import { mkdir } from "node:fs/promises"
import { addDefaultParsers } from "@opentui/core"
import parsers from "../../../tui/src/parsers-config"
import { useTheme, useThemes } from "../../../tui/src/context/theme"
import { ShellCommand } from "../../../tui/src/component/shell-command"
import { renderComponent } from "../lib/component"

addDefaultParsers(parsers.parsers)

const corpus: Record<string, string> = {
  short: "ls -la",
  wrap: "bun run --cwd packages/cli-rs cargo clippy --locked --workspace --all-targets -- -D warnings",
  heredoc: "python3 - <<'PY'\nprint('hello, world')\nPY",
}
await mkdir(new URL("../fixtures/U.4d/", import.meta.url), { recursive: true })
await Bun.write(new URL("../fixtures/U.4d/corpus.json", import.meta.url), JSON.stringify(corpus, null, 2) + "\n")

function CommandLine(props: { command: string }) {
  const theme = useTheme()
  const { commandRowSyntax: syntax } = useThemes()
  return (
    <ShellCommand command={props.command} muted={theme.text.muted} base={theme.text.base} syntaxStyle={syntax()} />
  )
}

for (const name of Object.keys(corpus)) {
  const command = corpus[name]
  // The first words fit the rendered first line even when the command wraps, so the settle can see them.
  const lead = command.split(" ").slice(0, 2).join(" ")
  await renderComponent({
    fixture: `U.4d/${name}`,
    width: 60,
    height: 12,
    element: () => <CommandLine command={command} />,
    ready: (frame) => frame.includes(lead),
    // A grammar loads in the tree-sitter worker the first time; give it time before the frame settles again.
    act: () => Bun.sleep(1500),
  })
}

// The wrapping command once more at a narrow width, so the row's shrink behavior is compared too.
await renderComponent({
  fixture: "U.4d/wrap-narrow",
  width: 30,
  height: 12,
  element: () => <CommandLine command={corpus.wrap} />,
  ready: (frame) => frame.includes("bun run"),
  act: () => Bun.sleep(1500),
})
