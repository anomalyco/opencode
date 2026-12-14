import type { Plugin } from "@opencode/plugin/tui"
import { useTerminalDimensions } from "../../../util/terminal-dimensions"
import { createSignal } from "solid-js"
import { ShellCommand } from "../../../component/shell-command"
import { useTheme, useThemes } from "../../../context/theme"
import { StoryFooter } from "./footer"
import type { Story } from "./index"

// The command shapes worth looking at: short, wrapping-length, and an inline heredoc highlighted as a bash
// string (option A).
const commands = {
  short: "ls -la",
  long: "bun run --cwd packages/cli-rs cargo clippy --locked --workspace --all-targets -- -D warnings",
  heredoc: "python3 - <<'PY'\nprint('hello, world')\nPY",
} as const

function PermissionShellStory(props: { context: Plugin.Context }) {
  const dimensions = useTerminalDimensions()
  const theme = useTheme()
  const { commandRowSyntax: syntax } = useThemes()
  const [shape, setShape] = createSignal<keyof typeof commands>("short")

  props.context.keymap.layer(() => ({
    commands: [
      { bind: "s", title: "Short command", group: "Storybook", run: () => setShape("short") },
      { bind: "l", title: "Long command that wraps", group: "Storybook", run: () => setShape("long") },
      { bind: "p", title: "Command with an inline heredoc", group: "Storybook", run: () => setShape("heredoc") },
      { bind: "r", title: "Reset to the short command", group: "Storybook", run: () => setShape("short") },
      {
        bind: "escape",
        title: "Back to storybook",
        group: "Storybook",
        run: () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" }),
      },
    ],
  }))

  return (
    <box
      width={dimensions().width}
      height={dimensions().height}
      flexDirection="column"
      backgroundColor={theme.background.base}
    >
      <box flexDirection="column" gap={1} paddingLeft={2} paddingTop={1} flexGrow={1}>
        <text fg={theme.text.muted}>the permission prompt's shell command line, highlighted as bash</text>
        <box width={dimensions().width - 4}>
          <ShellCommand
            command={commands[shape()]}
            muted={theme.text.muted}
            base={theme.text.base}
            syntaxStyle={syntax()}
          />
        </box>
      </box>
      <StoryFooter
        context={props.context}
        title="storybook / permission shell"
        controls={[
          { shortcut: "s", label: "short" },
          { shortcut: "l", label: "long" },
          { shortcut: "p", label: "heredoc" },
          { shortcut: "r", label: "reset" },
          { shortcut: "esc", label: "back" },
        ]}
      />
    </box>
  )
}

export const permissionShellStory: Story = {
  id: "permission-shell",
  title: "Permission shell highlighting",
  render: (context) => <PermissionShellStory context={context} />,
}
