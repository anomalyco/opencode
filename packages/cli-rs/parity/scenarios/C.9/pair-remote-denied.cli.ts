// A policy that turns remote access off: `pair --remote` and `service set remote true` refuse before the consent, the
// tunnel and any change of the config. (The server's own refusal of `pair` is C40's.)
import { defineCli } from "../../cli/run"
import { env, info, register, script, writeConfig } from "../C.8/fixture"

const policies = [{ action: "experimental.server.pair", resource: "*", effect: "deny" }]

export default defineCli({
  args: [],
  command: script([["pair", "--remote"], ["service", "set", "remote", "true"]], { cat: true }),
  env,
  server: {
    version: false,
    routes: [info(["http://127.0.0.1:4096"]), { path: "/api/config", json: [{ type: "document", info: { policies } }] }],
  },
  setup: async (root, server, password) => {
    await writeConfig(root, { port: 4096 })
    await register(root, server, password)
  },
})
