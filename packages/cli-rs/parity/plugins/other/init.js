// @ts-check
// The distractor of the views machine (parity/machines/plugins.json), opencode-native script side, in
// psychoscript, whose setup throws, with its own cause, under the option fail.
import { define } from "opencode:plugin"

export default define((setup) => {
  const options = /** @type {{ fail?: boolean } | null | undefined} */ (setup.options)
  if (options?.fail) {
    throw new Error("other setup fails as it loads")
  }
})
