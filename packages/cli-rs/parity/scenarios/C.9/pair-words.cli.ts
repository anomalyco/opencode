// `pair` with a device pairing token: links for every server URL, a QR code of the reachable non-loopback URLs,
// the pairing code on its own line below the QR, and no SSH/hostname hint on stderr.
import { defineCli } from "../../cli/run"
import { env, info, only, register } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: only(["pair"]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096", "http://192.168.1.20:4096"]),
      { method: "POST", path: "/api/pair", json: { id: "pair_1", code: "ABEiM0RVZneImaq7zN3u_w", expires_in: 300 } },
    ],
  },
  setup: register,
})
