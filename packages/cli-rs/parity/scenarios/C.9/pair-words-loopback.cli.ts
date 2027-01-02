// `pair` with a device pairing token on a loopback-only server: same layout as any server — links, QR code carrying
// the loopback URLs as fallback, the pairing code below the QR, and no SSH/hostname hint on stderr.
import { defineCli } from "../../cli/run"
import { env, only, register } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: only(["pair"]),
  env,
  server: {
    version: false,
    routes: [
      {
        path: "/api/info",
        json: {
          version: "local",
          pid: process.pid,
          urls: ["http://localhost:4096", "http://[::1]:4096"],
          paths: { tmp: "/tmp" },
          capabilities: { persistentPty: true },
          experimental: { devices: { management: true, p2pPairing: true } },
        },
      },
      {
        method: "POST",
        path: "/api/pair",
        json: { experimental: { id: "pair_1" }, code: "ABEiM0RVZneImaq7zN3u_w", expires_in: 300 },
      },
    ],
  },
  setup: register,
})
