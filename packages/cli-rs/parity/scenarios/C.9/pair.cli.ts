// `pair` against the registered service: links for every server URL, a QR code of the reachable ones, and no
// SSH hint on stderr because a non-loopback URL is advertised.
import { defineCli } from "../../cli/run"
import { env, info, masked, pairRoute, register } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: masked(["pair"]),
  env,
  server: { version: false, routes: [info(["http://127.0.0.1:4096", "http://192.168.1.20:4096"]), pairRoute] },
  setup: register,
})
