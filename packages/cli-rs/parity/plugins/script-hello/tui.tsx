// The script quick start's TypeScript twin: `/hello` shows a toast, and a muted line closes the home
// footer. parity/scenarios/P.script/hello.script-pty.ts installs this file beside the script plugin
// (`crates/plugin/examples/script/hello`) in one `plugins` directory: TS loads `tui.tsx`, Rust loads
// `plugin.toml` and `init.ts`.
import type { Context } from "../../../../plugin/src/tui/plugin"

export default {
  id: "example.script-hello",
  setup(context: Context) {
    context.keymap.layer(() => ({
      mode: "global",
      commands: [
        {
          id: "hello.greet",
          title: "Say hello",
          palette: true,
          slash: { name: "hello" },
          run: () => context.ui.toast.show({ variant: "success", message: "Hello from a plugin" }),
        },
      ],
    }))
    context.ui.slot({
      append: "home.footer",
      render: () => <text fg={context.theme.text.muted}>hello</text>,
    })
  },
}
