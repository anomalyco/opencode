// `device update`: drain, `--to`/`--force`, draining counts, up-to-date, `--all`, and `--wait` (reconnect & incompatible).
import type { Logged } from "../../lib/fake-server"
import { registered } from "../C.8/fixture"

const worker = (id: string, status: object) => ({ id, role: "worker", kind: "worker", current: false, status })
const on = (id: string, version: string) => worker(id, { type: "online", os: "linux", arch: "x64", version })
const lists = [
  [
    on("gpu", "0.1.0"),
    { id: "dev_1", role: "client", kind: "client", current: false, status: { type: "online" } },
    worker("laptop", { type: "offline" }),
    worker("fresh", { type: "unpaired" }),
    worker("pro", { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } }),
  ],
  [
    { id: "dev_phone", role: "client", kind: "client", capabilities: ["client"], current: false, status: { type: "online" } },
    {
      id: "dev_desk",
      role: "desktop",
      kind: "client",
      capabilities: ["client", "worker"],
      workerId: "studio",
      current: false,
      status: { type: "online", os: "darwin", arch: "arm64", version: "0.2.0" },
    },
  ],
  [worker("laptop", { type: "offline" })],
  [worker("gpu", { type: "offline" })],
  [on("gpu", "0.3.0")],
  [worker("bad", { type: "incompatible", reason: { type: "protocol-error" } })],
]
const fixed: Record<string, object> = {
  drain: { version: "0.3.0", state: "draining", runningProcesses: 1 },
  fresh: { version: "0.2.0", state: "up-to-date" },
}
const list = (_: Logged, r: Logged[]) => ({
  data: lists[r.filter((e) => e.path.endsWith("/device")).length - 1] ?? [],
})
export default registered(
  [
    ["device", "update", "gpu"],
    ["device", "update", "gpu", "--to", "0.3.0", "--force"],
    ["device", "update", "drain"],
    ["device", "update", "fresh", "--wait"],
    ["device", "update", "--all"],
    ["device", "update", "--all"],
    ["device", "update", "--all"],
    ["device", "update", "gpu", "--to", "0.3.0", "--wait"],
    ["device", "update", "bad", "--force", "--wait"],
  ],
  [
    { path: "/api/experimental/device", json: list },
    {
      method: "POST",
      path: "/api/experimental/device/:id/update",
      json: (entry: Logged) => {
        const device = entry.path.split("/")[4]!
        const { version = "0.2.0", mode } = entry.body as { version?: string; mode?: string }
        const state = mode === "force" ? "restarting" : "downloading"
        return { data: { device, ...(fixed[device] ?? { version, state }) } }
      },
    },
  ],
)
