// `upgrade --method apt`: a choice the flag does not take is a usage error before anything runs, as in TS. Past its
// parsing, `opencode-native upgrade` updates from its own releases (deviation D01-upgrade), so this is what P-CLI can
// compare of it. The help it prints lists opencode-native's own `--check`, which the mask takes out of both sides.
import { defineCli } from "../../cli/run"

export default defineCli({
  args: ["upgrade", "--method", "apt"],
  masks: [{ pattern: /^ {2}--check .*\n/gm, replacement: "" }],
})
