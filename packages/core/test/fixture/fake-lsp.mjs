// Minimal stdio LSP server for tests. It pushes one diagnostic on open and answers
// definition and hover from fixed values.
const send = (message) => {
  const body = Buffer.from(JSON.stringify(message))
  process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`)
  process.stdout.write(body)
}

let buffer = Buffer.alloc(0)
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk])
  while (true) {
    const split = buffer.indexOf("\r\n\r\n")
    if (split === -1) return
    const length = Number(/Content-Length: (\d+)/i.exec(buffer.subarray(0, split).toString())?.[1] ?? 0)
    if (buffer.length < split + 4 + length) return
    const message = JSON.parse(buffer.subarray(split + 4, split + 4 + length).toString())
    buffer = buffer.subarray(split + 4 + length)
    handle(message)
  }
})

function handle(message) {
  if (message.method === "initialize") {
    send({ jsonrpc: "2.0", id: message.id, result: { capabilities: { textDocumentSync: 1 } } })
    return
  }
  if (message.method === "textDocument/didOpen") {
    send({
      jsonrpc: "2.0",
      method: "textDocument/publishDiagnostics",
      params: {
        uri: message.params.textDocument.uri,
        diagnostics: [
          {
            range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } },
            severity: 2,
            message: "fake diagnostic",
          },
        ],
      },
    })
    return
  }
  if (message.method === "textDocument/definition") {
    send({
      jsonrpc: "2.0",
      id: message.id,
      result: [
        {
          uri: message.params.textDocument.uri,
          range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } },
        },
      ],
    })
    return
  }
  if (message.method === "textDocument/hover") {
    send({ jsonrpc: "2.0", id: message.id, result: { contents: "fake hover" } })
    return
  }
  if (message.id !== undefined) send({ jsonrpc: "2.0", id: message.id, result: null })
}
