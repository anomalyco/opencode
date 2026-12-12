import { appendFileSync, existsSync } from "node:fs"
import { createInterface } from "node:readline"

// A modern-only server. The first process holds discovery until the client has already fallen back to initialize.
const log = process.argv[2]
const first = !existsSync(log)
const supported = ["2026-07-28"]
const result = {
  resultType: "complete",
  _meta: { "io.modelcontextprotocol/serverInfo": { name: "late", version: "1.0.0" } },
  supportedVersions: supported,
  capabilities: {},
}
const discover = (id: string | number) => console.log(JSON.stringify({ jsonrpc: "2.0", id, result }))

let probe: string | number | undefined
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line)
  if (request.method === "server/discover") {
    const capabilities = request.params._meta["io.modelcontextprotocol/clientCapabilities"]
    appendFileSync(log, capabilities.roots ? "private\n" : "shared\n")
    if (!first) {
      discover(request.id)
      continue
    }
    probe = request.id
  }
  if (request.method === "initialize") {
    appendFileSync(log, "initialize\n")
    if (probe !== undefined) discover(probe)
    const data = { supported, requested: request.params.protocolVersion }
    const error = { code: -32022, message: "Unsupported protocol version", data }
    console.log(JSON.stringify({ jsonrpc: "2.0", id: request.id, error }))
  }
}
