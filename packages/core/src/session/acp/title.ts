import type { Client } from "@agentclientprotocol/sdk"
import { Effect, Option } from "effect"
import { TextBoundary } from "@opencode/util/text-boundary"
import type { AcpBackend } from "./backend.js"
import { cancelled } from "./output.js"

const TITLE_MS = 30_000
const TITLE_MAX_INPUT = 2_000

export const generateTitle = Effect.fn("SessionAcpTurn.generateTitle")(function* (
  input: { backend: AcpBackend.Descriptor; cwd: string; modelID?: string } & ({ text: string } | { prompt: string }),
) {
  const prompt =
    "prompt" in input
      ? input.prompt
      : `Here is the first message of the conversation:\n\n<message>\n${TextBoundary.head(input.text.trim(), TITLE_MAX_INPUT)}\n</message>\n\nReply with only a short title.`
  if ("text" in input && !input.text.trim()) return
  let task: Promise<string | undefined> | undefined
  return yield* Effect.tryPromise({
    try: (signal) => (task = generate(signal)),
    catch: () => undefined,
  }).pipe(
    Effect.onInterrupt(() =>
      Effect.promise(async () => {
        await task?.catch(() => undefined)
      }),
    ),
    Effect.timeoutOption(TITLE_MS),
    Effect.map(Option.getOrUndefined),
    Effect.orElseSucceed(() => undefined),
  )

  async function generate(signal: AbortSignal) {
    let outputText = ""
    const client: Client = { requestPermission: cancelled, sessionUpdate: () => {} }
    const peer = await input.backend.connect(
      input.backend.command,
      input.cwd,
      {
        requestPermission: (request) => client.requestPermission(request),
        sessionUpdate: (event) => client.sessionUpdate(event),
      },
      signal,
    )
    client.sessionUpdate = ({ sessionId, update }) => {
      if (signal.aborted || sessionId !== peer.sessionId) return
      if (update.sessionUpdate !== "agent_message_chunk") return
      if (update.content.type === "text" && update.content.text) outputText += update.content.text
    }
    const abort = () => void peer.close().catch(() => {})
    signal.addEventListener("abort", abort, { once: true })
    try {
      signal.throwIfAborted()
      if (input.modelID !== undefined) {
        if (!peer.select) throw new Error("ACP agent does not provide model selection")
        await peer.select(input.modelID)
      }
      signal.throwIfAborted()
      const response = await peer.prompt([{ type: "text", text: `${prompt}\n\nDo not invoke any tools.` }])
      signal.throwIfAborted()
      if (response.stopReason !== "end_turn") return
      if (input.backend.detectOutputError?.(outputText)) return
      return outputText
        .split("\n")
        .map((line) => line.trim())
        .find((line) => line.length > 0)
    } finally {
      signal.removeEventListener("abort", abort)
      client.sessionUpdate = () => {}
      await peer.close()
    }
  }
})
