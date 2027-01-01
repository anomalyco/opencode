// `device` against the registered service: `add` prints only the four-word pairing code; `list` aligns id, name,
// role, status, and details (transport, running processes, platform, last seen, current, incompatible reason);
// `remove` requires confirmation off a terminal (with warnings) and succeeds with `--yes`; the bare group prints help.
import { defineCli } from "../../cli/run"
import { env, info, register, script } from "../C.8/fixture"

// 2.5h ago so both sides format "2h ago" without straddling an hour boundary.
const lastSeen = Date.now() - 2 * 3_600_000 - 1_800_000

export default defineCli({
  args: [],
  command: script([
    ["device", "add", "gpu"],
    ["device", "list"],
    ["device", "remove", "gpu"],
    ["device", "remove", "dev_1"],
    ["device", "remove", "dev_desk"],
    ["device", "remove", "gpu", "--yes"],
    ["device"],
  ]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096", "http://192.168.1.20:4096", "https://example.com"]),
      {
        method: "POST",
        path: "/api/experimental/device/add",
        json: { data: { id: "pair_1", code: "violin-garden-tiger-lamp", expires_in: 300 } },
      },
      {
        path: "/api/experimental/device",
        json: {
          data: [
            {
              id: "gpu",
              name: "gpu",
              role: "worker",
              kind: "worker",
              current: false,
              runningProcesses: 2,
              status: {
                type: "online",
                os: "linux",
                arch: "x64",
                version: "0.3.0",
                connection: { type: "blood-p2p", route: { path: "direct", rtt: 81.6 } },
              },
            },
            { id: "laptop", role: "worker", kind: "worker", current: false, lastSeen, status: { type: "offline" } },
            { id: "worker", role: "worker", kind: "worker", current: false, status: { type: "unpaired" } },
            {
              id: "relay",
              role: "worker",
              kind: "worker",
              current: false,
              status: { type: "online", os: "darwin", arch: "arm64", connection: { type: "websocket" } },
            },
            {
              id: "dev_1",
              name: "A’s Mac",
              role: "client",
              kind: "client",
              platform: "darwin/arm64",
              current: true,
              status: { type: "offline" },
            },
            {
              id: "dev_desk",
              role: "desktop",
              kind: "client",
              capabilities: ["client", "worker"],
              workerId: "studio",
              current: false,
              runningProcesses: 1,
              status: { type: "online", os: "darwin", arch: "arm64", version: "0.2.0" },
            },
            { id: "old_1", name: null, role: "client", kind: "legacy", current: false, status: { type: "offline" } },
            {
              id: "pro",
              role: "worker",
              kind: "worker",
              current: false,
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
            },
            {
              id: "newer",
              role: "worker",
              kind: "worker",
              current: false,
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 4, server: 3 } },
            },
            {
              id: "bad",
              role: "worker",
              kind: "worker",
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
