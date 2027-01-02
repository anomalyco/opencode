// `device` against the registered service: `add` prints only the pairing code; `list` aligns id, name,
// role, status, and details (transport, running processes, platform, last seen, current, incompatible reason);
// `remove` requires confirmation off a terminal (with warnings) and succeeds with `--yes`; the bare group prints help.
import { defineCli } from "../../cli/run"
import { env, info, register, script } from "../C.8/fixture"

// 2.5h ago so both sides format "2h ago" without straddling an hour boundary.
const lastSeen = Date.now() - 2 * 3_600_000 - 1_800_000

export default defineCli({
  args: [],
  command: script([
    ["link", "--name", "gpu"],
    ["link", "list"],
    ["link", "remove", "gpu"],
    ["link", "remove", "dev_1"],
    ["link", "remove", "dev_desk"],
    ["link", "remove", "gpu", "--yes"],
    ["link", "--help"],
  ]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096", "http://192.168.1.20:4096", "https://example.com"]),
      {
        method: "POST",
        path: "/api/experimental/pair",
        json: { data: { id: "pair_1", code: "ABEiM0RVZneImaq7zN3u_w", expires: 1_700_000_300_000 } },
      },
      {
        path: "/api/experimental/device",
        json: {
          data: [
            {
              id: "gpu",
              name: "gpu",
              capability: "worker",
              platform: "linux/x64",
              current: false,
              runningProcesses: 2,
              status: {
                type: "online",
                version: "0.3.0",
                connection: { type: "p2p", route: { path: "direct", rtt: 81.6 } },
              },
            },
            { id: "laptop", capability: "worker", current: false, lastSeen, status: { type: "offline" } },
            { id: "worker", capability: "worker", current: false, status: { type: "offline" } },
            {
              id: "relay",
              capability: "worker",
              platform: "darwin/arm64",
              current: false,
              status: { type: "online", connection: { type: "p2p" } },
            },
            {
              id: "dev_1",
              name: "A’s Mac",
              capability: "client",
              platform: "darwin/arm64",
              current: true,
              status: { type: "offline" },
            },
            {
              id: "dev_desk",
              capability: "worker",
              workerName: "studio",
              platform: "darwin/arm64",
              current: false,
              runningProcesses: 1,
              status: { type: "online", version: "0.2.0" },
            },
            { id: "old_1", name: null, capability: "client", legacy: true, current: false, status: { type: "offline" } },
            {
              id: "pro",
              capability: "worker",
              current: false,
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
            },
            {
              id: "newer",
              capability: "worker",
              current: false,
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 4, server: 3 } },
            },
            {
              id: "bad",
              capability: "worker",
              current: false,
              status: { type: "incompatible", reason: { type: "protocol-error" } },
            },
          ],
        },
      },
      { method: "DELETE", path: "/api/experimental/device/:id", status: 204 },
    ],
  },
  setup: register,
})
