// The distractor of the views machine (parity/machines/plugins.json), opencode-native script side, in
// psychoscript, whose setup throws, with its own cause, under the option fail.
import { define } from "opencode:plugin"

export default define((setup) => {
  const options = setup.options as { fail?: boolean } | null | undefined
  if (options?.fail) {
    throw new Error("other setup fails as it loads")
  }
})
