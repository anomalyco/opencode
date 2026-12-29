// A legacy stdio server whose `reply` tool answers with the kind of line its `kind` argument names. Written without the
// server SDK, which can't send broken lines.
const write = (text: string) => process.stdout.write(text)
const line = (value: unknown) => write(JSON.stringify(value) + "\n")
const result = { content: [{ type: "text", text: "ok" }] }

const replies: Record<string, (id: number) => void> = {
  clean: (id) => line({ jsonrpc: "2.0", id, result }),
  // Logs that quote the request or the reply must not settle the call before the real reply does.
  logged: (id) => {
    write(`received {"jsonrpc":"2.0","id":${id},"method":"tools/call"}\n`)
    write(`sending {"jsonrpc":"2.0","id":${id},"result":{"content":[...\n`)
    line({ jsonrpc: "2.0", id, result })
  },
  // Python's json.dumps writes NaN by default.
  nan: (id) =>
    write(`{"jsonrpc": "2.0", "id": ${id}, "result": {"content": [], "structuredContent": {"mean": NaN}}}\n`),
  // A progress message printed without a newline.
  printed: (id) => {
    write("loading... ")
    line({ result, jsonrpc: "2.0", id })
  },
  null: (id) => line({ jsonrpc: "2.0", id, result: null }),
  truncated: (id) => write(`{"jsonrpc":"2.0","id":${id},"result":{"content":[\n`),
}

let buffer = ""
process.stdin.on("data", (chunk) => {
  buffer += chunk
  const lines = buffer.split("\n")
  buffer = lines.pop() ?? ""
  for (const message of lines.map((text) => JSON.parse(text))) {
    if (message.id === undefined) continue
    if (message.method === "initialize")
      line({
        jsonrpc: "2.0",
        id: message.id,
        result: {
          protocolVersion: "2025-06-18",
          capabilities: { tools: {} },
          serverInfo: { name: "broken", version: "1.0.0" },
        },
      })
    else if (message.method === "tools/list")
      line({
        jsonrpc: "2.0",
        id: message.id,
        result: { tools: [{ name: "reply", inputSchema: { type: "object" } }] },
      })
    else if (message.method === "tools/call") replies[message.params.arguments.kind]?.(message.id)
    else line({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "Method not found" } })
  }
})
process.stdin.on("end", () => process.exit(0))
