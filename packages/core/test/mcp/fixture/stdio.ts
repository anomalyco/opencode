import { appendFileSync } from "node:fs"
import type { JSONRPCMessage } from "@modelcontextprotocol/server"
import { StdioServerTransport, serveStdio } from "@modelcontextprotocol/server/stdio"
import { absurd } from "effect"
import { make, type State, type StdioSpec } from "./server"

// The fixture over stdio. MCP_FIXTURE holds its spec as JSON plus `era`; each process appends its pid to
// MCP_PID_FILE, so a test can count and stop processes.
const spec: StdioSpec = JSON.parse(process.env.MCP_FIXTURE ?? "{}")
if (process.env.MCP_PID_FILE) appendFileSync(process.env.MCP_PID_FILE, `${process.pid}\n`)
if (process.env.MCP_CWD_FILE) appendFileSync(process.env.MCP_CWD_FILE, `${process.cwd()}\n`)
const state: State = { added: [] }

switch (spec.era) {
  case "legacy": {
    const server = make(spec, state, () => void server.sendToolListChanged())
    const transport = new StdioServerTransport()
    await server.connect(transport)
    const receive = transport.onmessage
    transport.onmessage = (message: JSONRPCMessage) => {
      if (spec.silent && "method" in message && message.method === "server/discover") return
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
