import { Plugin } from "@opencode/plugin/tui"

export default Plugin.define({
  id: "fixture.slot-order-b",
  setup(context) {
    context.ui.slot({
      append: "home.footer",
      render: () => <text>order-B-v1</text>,
    })
  },
})
