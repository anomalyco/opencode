// A fixed-model ACP agent. It deliberately uses the same remote session ID as the AGY fixture.
import { createInterface } from "node:readline"

const stateFile = Bun.file(".acp-fixed-state")
const sessionId = await Bun.file(".acp-fixed-session-id").text()
let promptCount: number | undefined
const send = (body: object) => console.log(JSON.stringify({ jsonrpc: "2.0", ...body }))

for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line)
  const reply = (result: object) => send({ id: request.id, result })
  switch (request.method) {
    case "initialize":
      reply({ protocolVersion: 1, agentCapabilities: { sessionCapabilities: { resume: {} } } })
      break
    case "session/new":
      promptCount = 0
      reply({ sessionId })
      break
    case "session/resume":
      if (request.params.sessionId === sessionId && (await stateFile.exists())) {
        promptCount = Number(await stateFile.text())
        reply({})
        break
      }
      send({ id: request.id, error: { code: -32602, message: "Session not found" } })
      break
    case "session/prompt":
      if (promptCount === undefined) throw new Error("No ACP session was opened")
      await Bun.write(stateFile, String(++promptCount))
      send({
        method: "session/update",
        params: {
          sessionId,
          update: {
            sessionUpdate: "agent_message_chunk",
            content: { type: "text", text: `FIXED_REPLY:${promptCount}` },
          },
        },
      })
      reply({ stopReason: "end_turn" })
      break
    default:
      send({ id: request.id, error: { code: -32601, message: "Method not found" } })
  }
}
