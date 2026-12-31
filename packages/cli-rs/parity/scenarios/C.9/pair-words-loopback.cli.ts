// `pair` with a four-word device code on a loopback-only server: same layout as any server — links, QR code carrying
// the loopback URLs as fallback, the four words below the QR, and no SSH/hostname hint on stderr.
import { defineCli } from "../../cli/run"
import { env, info, only, register } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: only(["pair"]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://localhost:4096", "http://[::1]:4096"]),
      { method: "POST", path: "/api/pair", json: { code: "violin-garden-tiger-lamp", expires_in: 300 } },
    ],
  },
  setup: register,
})
