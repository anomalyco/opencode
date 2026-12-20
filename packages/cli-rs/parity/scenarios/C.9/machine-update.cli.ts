// `machine update`: drain, `--to`/`--force`, draining counts, up-to-date, `--all`, and `--wait` (reconnect & incompatible).
import type { Logged } from "../../lib/fake-server"
import { registered } from "../C.8/fixture"

const on = (id: string, version: string) => ({ id, status: { type: "online", os: "linux", arch: "x64", version } })
const lists = [
  [
    on("gpu", "0.1.0"),
    { id: "laptop", status: { type: "offline" } },
    { id: "fresh", status: { type: "unpaired" } },
    { id: "pro", status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } } },
  ],
  [{ id: "laptop", status: { type: "offline" } }],
  [{ id: "gpu", status: { type: "offline" } }],
  [on("gpu", "0.3.0")],
  [{ id: "bad", status: { type: "incompatible", reason: { type: "protocol-error" } } }],
]
const fixed: Record<string, object> = {
  drain: { version: "0.3.0", state: "draining", runningProcesses: 1 },
  fresh: { version: "0.2.0", state: "up-to-date" },
}
const list = (_: Logged, r: Logged[]) => ({
  data: lists[r.filter((e) => e.path.endsWith("/machine")).length - 1] ?? [],
})
export default registered(
  [
    ["machine", "update", "gpu"],
    ["machine", "update", "gpu", "--to", "0.3.0", "--force"],
    ["machine", "update", "drain"],
    ["machine", "update", "fresh", "--wait"],
    ["machine", "update", "--all"],
    ["machine", "update", "--all"],
    ["machine", "update", "gpu", "--to", "0.3.0", "--wait"],
    ["machine", "update", "bad", "--force", "--wait"],
  ],
  [
    { path: "/api/experimental/machine", json: list },
    {
      method: "POST",
      path: "/api/experimental/machine/:name/update",
      json: (entry: Logged) => {
        const machine = entry.path.split("/")[4]!
        const { version = "0.2.0", mode } = entry.body as { version?: string; mode?: string }
        const state = mode === "force" ? "restarting" : "downloading"
        return { data: { machine, ...(fixed[machine] ?? { version, state }) } }
      },
    },
  ],
)
