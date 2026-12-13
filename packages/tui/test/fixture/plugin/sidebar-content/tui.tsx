import { Plugin } from "@opencode/plugin/tui"

export default Plugin.define({
  id: "fixture.sidebar-content",
  setup(context) {
    context.ui.slot({
      append: "sidebar.content",
      render: () => <text>Plugin sidebar ready</text>,
    })
    // The prompt footer shows the same directory, so blank it to leave the
    // sidebar footer as the only place this test's path can appear.
    context.ui.slot({
      replace: "prompt.footer",
      render: () => <box />,
    })
  },
})
