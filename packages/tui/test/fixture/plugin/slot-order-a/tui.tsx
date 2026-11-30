import { Plugin } from "@opencode/plugin/tui"

export default Plugin.define({
  id: "fixture.slot-order-a",
  setup(context) {
    context.ui.slot({
      append: "home.footer",
      render: () => <text>order-A-v1</text>,
    })
  },
})
