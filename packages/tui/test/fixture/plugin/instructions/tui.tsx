import { Plugin } from "@opencode/plugin/tui"

export default Plugin.define({
  id: "fixture.instructions",
  setup(context) {
    const instructions = context.experimental.session.instructions
    const remove = instructions.contribute([{ key: "discard", value: 1 }])
    instructions.contribute([{ key: "pane", value: { id: 2 } }])
    remove()
  },
})
