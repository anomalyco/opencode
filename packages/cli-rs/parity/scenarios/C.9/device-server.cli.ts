// `device` with `--server` after the subcommand, between the group and the subcommand, or before the group: it
// talks to that server even with the background service disabled. `--standalone` is refused, as managing devices needs
// a server that keeps running.
import { writeFile } from "node:fs/promises"
import path from "node:path"
import { defineCli } from "../../cli/run"
import { env, info, script, writeConfig } from "../C.8/fixture"

// The fake server's URL is known only at setup, so the shell reads it from a file there.
const server = "__SERVER__"

export default defineCli({
  args: [],
  command: (side) =>
    script([
      ["device", "list", "--server", server],
      ["device", "--server", server, "add", "gpu"],
      ["--server", server, "device", "remove", "gpu", "--yes"],
      ["device", "list", "--standalone"],
    ])(side).map((arg) => arg.replaceAll(`'${server}'`, `"$(cat ../server-url)"`)),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096", "https://example.com"]),
      {
        method: "POST",
        path: "/api/experimental/device/add",
        json: { data: { id: "pair_1", code: "violin-garden-tiger-lamp", expires_in: 300 } },
      },
      {
        path: "/api/experimental/device",
        json: { data: [{ id: "gpu", role: "worker", kind: "worker", current: false, status: { type: "offline" } }] },
      },
      { method: "DELETE", path: "/api/experimental/device/:id", status: 204 },
    ],
  },
  setup: async (root, url) => {
    await writeConfig(root, { disabled: true })
    await writeFile(path.join(root, "server-url"), url ?? "")
  },
})
