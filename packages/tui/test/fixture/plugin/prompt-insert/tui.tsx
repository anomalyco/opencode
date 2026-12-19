import { Plugin } from "@opencode/plugin/tui"

export default Plugin.define({
  id: "fixture.prompt-insert",
  setup(context) {
    context.ui.slot({ append: "home.footer", render: () => <text>Prompt text [{context.ui.prompt.text() ?? "none"}]</text> })
    // The app slot renders before any prompt mounts, so it only updates if the prompt ref is reactive.
    context.ui.slot({ append: "app", render: () => <text>App prompt [{context.ui.prompt.text() ?? "none"}]</text> })
    context.keymap.layer(() => ({
      mode: "global",
      commands: [
        {
          id: "fixture.prompt.insert",
          title: "Insert into prompt",
          bind: "f5",
          run: () => context.ui.toast.show({ message: `Inserted ${context.ui.prompt.insert("dictated")}` }),
        },
        {
          id: "fixture.prompt.focus",
          title: "Focus prompt",
          bind: "f6",
          run: () => context.ui.toast.show({ message: `Focused ${context.ui.prompt.focus()}` }),
        },
      ],
    }))
  },
})
