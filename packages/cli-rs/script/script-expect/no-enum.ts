// expect: erasableSyntaxOnly
// Script plugins support only erasable TypeScript syntax; `enum` must be refused.
import { define } from "opencode:plugin"

enum Mode {
  On,
  Off,
}

export default define((setup) => {
  setup.command({ name: "enum.bad" }, (host) => {
    host.toast({ variant: "info", message: String(Mode.On) })
  })
})
