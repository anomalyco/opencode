// The `system` theme under a terminal that reports its palette (Tokyo Night's slots) but not its default colors (no
// OSC 10 or 11 reply): TS takes the theme from slots 0 and 7, and Rust, which asks such a terminal for no palette, shows
// `opencode`.
import { definePty } from "../../pty/run"
import { opened, server, statusMask, leave } from "./fixture"
import { tokyonight } from "./system-theme.pty"

export default definePty({
  args: ["mini", "-s", "ses_mini"],
  cols: 60,
  palette: { colors: tokyonight.colors },
  server: server(),
  setup: async (root) => {
    await Bun.write(
      `${root}/home/.config/opencode/cli.json`,
      JSON.stringify({ theme: { name: "system", mode: "system" }, mini: { splash: "hide" } }),
    )
  },
  steps: [
    {
      ...opened,
      checkpoint: "idle",
      foregrounds: "idle:foregrounds",
      // The rows with text.
      deviation: { file: "OT2262-palette-after-default-color", lines: 12 },
    },
    ...leave,
  ],
  exits: true,
  masks: [statusMask],
})
