import { appendFileSync } from "node:fs"
import type { JSONRPCMessage } from "@modelcontextprotocol/server"
import { StdioServerTransport, serveStdio } from "@modelcontextprotocol/server/stdio"
import { isRecord } from "@opencode/util/record"
import { absurd } from "effect"
import { make, type State, type StdioSpec } from "./server"

// The fixture over stdio. MCP_FIXTURE holds its spec as JSON plus `era`; each process appends its pid to
// MCP_PID_FILE, so a test can count and stop processes.
const spec: StdioSpec = JSON.parse(process.env.MCP_FIXTURE ?? "{}")
if (process.env.MCP_PID_FILE) appendFileSync(process.env.MCP_PID_FILE, `${process.pid}\n`)
const state: State = { added: [] }

switch (spec.era) {
  case "legacy": {
    const server = make(spec, state, () => void server.sendToolListChanged())
    const transport = new StdioServerTransport()
    await server.connect(transport)
    const receive = transport.onmessage
    transport.onmessage = (message: JSONRPCMessage) => {
      if (spec.silent && "method" in message && message.method === "server/discover") return
      if (spec.rejectInitialize && "method" in message && message.method === "initialize" && "id" in message) {
        if (spec.rejectInitialize === "other") {
          void transport.send({
            jsonrpc: "2.0",
            id: message.id,
            error: { code: -32602, message: "Unsupported protocol version" },
          })
          return
        }
        const capabilities =
          isRecord(message.params) && isRecord(message.params.capabilities) ? message.params.capabilities : undefined
        const elicitation = isRecord(capabilities?.elicitation) ? capabilities.elicitation : undefined
        const key = elicitation ? Object.keys(elicitation)[0] : undefined
        if (key !== undefined) {
          void transport.send({
            jsonrpc: "2.0",
            id: message.id,
            error: {
              code: -32603,
              message: `Unrecognized field "${key}" (class io.modelcontextprotocol.spec.McpSchema$ClientCapabilities$Elicitation), not marked as ignorable (0 known properties: )`,
            },
          })
          return
        }
      }
      receive?.(message)
    }
    break
  }
  case "modern":
    serveStdio(
      () => {
        const server = make(spec, state, () => void server.sendToolListChanged())
        return server
      },
      { legacy: "reject" },
    )
    break
  default:
    absurd(spec.era)
}
