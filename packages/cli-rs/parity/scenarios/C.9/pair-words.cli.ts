// `pair` with a four-word device code: links for every server URL, a QR code of the reachable non-loopback URLs,
// the four words on their own line below the QR, and no SSH/hostname hint on stderr.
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
      { method: "POST", path: "/api/pair", json: { code: "violin-garden-tiger-lamp", expires_in: 300 } },
    ],
  },
  setup: register,
})
