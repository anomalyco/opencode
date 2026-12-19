import { appendFileSync, existsSync } from "node:fs"
import { createInterface } from "node:readline"

const log = process.argv[2]
// Auto faces a slow startup on every spawn. Pinned discovery misses only the first reply.
const slow = process.argv[3] === "auto"
const silent = !slow && !existsSync(log)
if (slow) await Bun.sleep(100)

const supported = ["2026-07-28"]
const result = {
  resultType: "complete",
  _meta: { "io.modelcontextprotocol/serverInfo": { name: "late", version: "1.0.0" } },
  supportedVersions: supported,
  capabilities: {},
}
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line)
  if (request.method === "server/discover") {
    const capabilities = request.params._meta["io.modelcontextprotocol/clientCapabilities"]
    appendFileSync(log, capabilities.roots ? "private\n" : "shared\n")
    if (!silent) console.log(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }))
  }
  if (request.method === "initialize") {
    appendFileSync(log, "initialize\n")
    const data = { supported, requested: request.params.protocolVersion }
    const error = { code: -32022, message: "Unsupported protocol version", data }
    console.log(JSON.stringify({ jsonrpc: "2.0", id: request.id, error }))
  }
}
