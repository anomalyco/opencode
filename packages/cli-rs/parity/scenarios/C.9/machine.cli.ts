// `machine` against the registered service: `add` prints only the join string off a terminal and sends the server's
// URLs as link addresses, reachable ones first (or the `--url` given alone); `list` aligns its columns and says how
// each online machine connects and why one is incompatible; `remove` confirms; the bare group prints its help.
import { defineCli } from "../../cli/run"
import type { Logged } from "../../lib/fake-server"
import { env, info, register, script } from "../C.8/fixture"

export default defineCli({
  args: [],
  command: script([
    ["machine", "add", "gpu"],
    ["machine", "add", "gpu", "--replace", "--url", "https://override.example.com:8443/"],
    ["machine", "list"],
    ["machine", "remove", "gpu"],
    ["machine"],
  ]),
  env,
  server: {
    version: false,
    routes: [
      info(["http://127.0.0.1:4096", "http://192.168.1.20:4096", "https://example.com"]),
      {
        method: "POST",
        path: "/api/experimental/machine",
        json: (entry: Logged) => ({
          data: {
            name: (entry.body as { name: string }).name,
            join: "ocjoin_example",
            expires: 1767268800000,
            reach: [{ type: "url", url: "wss://example.com/api/experimental/machine/link" }, { type: "iroh" }],
          },
        }),
      },
      {
        path: "/api/experimental/machine",
        json: {
          data: [
            {
              id: "gpu",
              status: {
                type: "online",
                os: "linux",
                arch: "x64",
                connection: { type: "iroh", route: { path: "direct", rtt: 81.6 } },
              },
            },
            { id: "laptop", status: { type: "offline" } },
            { id: "worker", status: { type: "unpaired" } },
            {
              id: "relay",
              status: { type: "online", os: "darwin", arch: "arm64", connection: { type: "websocket" } },
            },
            {
              id: "pro",
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 2, server: 3 } },
            },
            {
              id: "newer",
              status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 4, server: 3 } },
            },
            {
              id: "bad",
              status: { type: "incompatible", reason: { type: "protocol-error" } },
            },
          ],
        },
      },
      { method: "DELETE", path: "/api/experimental/machine/:name", status: 204 },
    ],
  },
  setup: register,
})
