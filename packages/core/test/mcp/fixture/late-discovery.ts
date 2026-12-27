import { appendFileSync, existsSync } from "node:fs"
import { createInterface } from "node:readline"

const log = process.argv[2]
const mode = process.argv[3]
// Auto faces a slow startup on every spawn. Pinned discovery misses only the first reply.
const silent = mode === "pinned" && !existsSync(log)
if (mode !== "pinned") await Bun.sleep(100)

const supported = mode === "dual" ? ["2026-07-28", "2025-11-25"] : ["2026-07-28"]
let discovered = false
const result = {
  resultType: "complete",
  _meta: { "io.modelcontextprotocol/serverInfo": { name: "late", version: "1.0.0" } },
  supportedVersions: supported,
  capabilities: {},
}
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line)
  if (request.method === "server/discover") {
    discovered = true
    const capabilities = request.params._meta["io.modelcontextprotocol/clientCapabilities"]
    appendFileSync(log, capabilities.roots ? "private\n" : "shared\n")
    if (!silent) console.log(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }))
  }
  if (request.method === "initialize") {
    appendFileSync(log, "initialize\n")
    const protocolVersion = request.params.protocolVersion
    if (mode === "dual" && !discovered) {
      const result = { protocolVersion, capabilities: {}, serverInfo: { name: "late", version: "1.0.0" } }
      console.log(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }))
      continue
    }
    // The Go SDK counts discovery as the connection's initialize.
    const error =
      mode === "dual"
        ? { code: -32603, message: 'duplicate "initialize" received' }
        : { code: -32022, message: "Unsupported protocol version", data: { supported, requested: protocolVersion } }
    console.log(JSON.stringify({ jsonrpc: "2.0", id: request.id, error }))
  }
}
