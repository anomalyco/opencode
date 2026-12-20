import { Plugin } from "@opencode/plugin/tui"
import { throws } from "node:assert/strict"

export default Plugin.define({
  id: "fixture.instructions",
  setup(context) {
    const instructions = context.experimental.session.instructions
    throws(() => instructions.contribute([{ key: "acme/pane", value: "1" }]), /key/)
    throws(() => instructions.contribute([{ key: "large", value: "é".repeat(131072) }]), /262144 bytes/)
    const remove = instructions.contribute([{ key: "discard", value: 1 }])
    const entry = { key: "pane", value: { id: 2 } }
    instructions.contribute([entry])
    entry.key = "invalid/key"
    entry.value.id = 3
    remove()
  },
})
