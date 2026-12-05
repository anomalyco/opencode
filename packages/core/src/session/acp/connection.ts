import type { Client, NewSessionResponse, SessionConfigOption } from "@agentclientprotocol/sdk"
import { spawn } from "node:child_process"
import { Writable } from "node:stream"
import { Schema } from "effect"

const LegacyModels = Schema.Struct({
  currentModelId: Schema.String,
  availableModels: Schema.Array(Schema.Struct({ modelId: Schema.String, name: Schema.String })),
})
const decodeModels = Schema.decodeUnknownSync(LegacyModels)

function choices(option: SessionConfigOption | undefined) {
  if (option?.type !== "select") return []
  return option.options.flatMap((item) => ("options" in item ? item.options : [item]))
}

export type Connect = typeof connect

export async function connect(
  command: readonly [string, ...string[]],
  cwd: string,
  client: Client,
  signal: AbortSignal,
  resume?: { sessionId: string; legacy: boolean },
) {
  const { ClientSideConnection, ndJsonStream } = await import("@agentclientprotocol/sdk")
  signal.throwIfAborted()
  const child = spawn(command[0], command.slice(1), {
    cwd,
    stdio: ["pipe", "pipe", "ignore"],
    detached: process.platform !== "win32",
    windowsHide: true,
  })
  const exited = Promise.withResolvers<never>()
  const reaped = new Promise<void>((resolve) => child.once("close", () => resolve()))
  child.once("error", (cause) => exited.reject(new Error(`Cannot start agy acp: ${cause.message}`)))
  child.once("exit", (code, signal) => exited.reject(new Error(`agy acp exited (${code ?? signal})`)))
  // The child can exit while no request is outstanding.
  void exited.promise.catch(() => {})
  const stop = () => {
    if (!child.pid) return
    if (process.platform === "win32") {
      child.kill("SIGKILL")
      return
    }
    try {
      process.kill(-child.pid, "SIGKILL")
    } catch (error) {
      if (!(error instanceof Error && "code" in error && error.code === "ESRCH")) throw error
    }
  }
  let closing: Promise<void> | undefined
  const close = () =>
    (closing ??= (async () => {
      stop()
      await reaped
    })())
  const stdout = new ReadableStream<Uint8Array>({
    start(controller) {
      child.stdout.on("data", (chunk: Buffer) => controller.enqueue(chunk))
      child.stdout.once("end", () => controller.close())
      child.stdout.once("error", (error) => controller.error(error))
    },
    cancel() {
      child.stdout.removeAllListeners("data")
      child.stdout.removeAllListeners("end")
      child.stdout.removeAllListeners("error")
      child.stdout.destroy()
    },
  })
  const stream = ndJsonStream(Writable.toWeb(child.stdin), stdout, {
    maxMessageBytes: 16 * 1024 * 1024,
  })
  let promptWritten: (() => void) | undefined
  // The prompt frame's write is what tells a turn that setup notifications can no longer be told
  // apart from its own, so this marker must not depend on the opt-in trace.
  const connection = new ClientSideConnection(() => client, {
    ...stream,
    writable: new WritableStream({
      async write(message) {
        const written =
          message && "method" in message && message.method === "session/prompt" ? promptWritten : undefined
        const writer = stream.writable.getWriter()
        try {
          await writer.write(message)
        } finally {
          writer.releaseLock()
        }
        written?.()
      },
    }),
  })
  const rpc = <T>(request: Promise<T>) => Promise.race([exited.promise, request])
  const interrupt = () => stop()
  signal.addEventListener("abort", interrupt, { once: true })
  try {
    const initialized = await rpc(connection.initialize({ protocolVersion: 1, clientCapabilities: {} }))
    if (initialized.protocolVersion !== 1) throw new Error("agy acp does not support ACP protocol version 1")
    const session: NewSessionResponse & { models?: unknown } = resume
      ? {
          ...(await rpc(
            initialized.agentCapabilities?.sessionCapabilities?.resume
              ? connection.resumeSession({ cwd, sessionId: resume.sessionId, mcpServers: [] })
              : initialized.agentCapabilities?.loadSession
                ? connection.loadSession({ cwd, sessionId: resume.sessionId, mcpServers: [] })
                : Promise.reject(new Error("ACP session cannot be restored: agent does not support resume or load")),
          )),
          sessionId: resume.sessionId,
        }
      : await rpc(connection.newSession({ cwd, mcpServers: [] }))
    signal.throwIfAborted()
    const option = session.configOptions?.find((entry) => entry.category === "model")
    // agy publishes exact model/thinking-level combinations via the legacy model list.
    const published = session.models == null ? undefined : decodeModels(session.models)
    const legacy = published !== undefined || resume?.legacy === true
    const nativeModels = choices(option).map((model) => ({ id: model.value, name: model.name }))
    const models = published?.availableModels.map((model) => ({ id: model.modelId, name: model.name })) ?? nativeModels
    if (!resume && !models.length) throw new Error("ACP agent returned no selectable models")
    if (resume && !legacy && option?.type !== "select")
      throw new Error("ACP restored session did not advertise a model selector")
    const sessionId = session.sessionId
    return {
      close,
      closed: Promise.race([connection.closed, reaped]),
      models,
      legacy,
      image: initialized.agentCapabilities?.promptCapabilities?.image === true,
      prompt: (prompt: Parameters<typeof connection.prompt>[0]["prompt"], written?: () => void) => {
        promptWritten = written
        return rpc(connection.prompt({ sessionId, prompt }))
      },
      cancel: () => rpc(connection.cancel({ sessionId })),
      select: async (id: string) => {
        if ((!resume || published) && !models.some((model) => model.id === id))
          throw new Error(`ACP agent does not offer model ${id}`)
        if (legacy) {
          await rpc(connection.extMethod("session/set_model", { sessionId, modelId: id }))
          return
        }
        if (option?.type !== "select") throw new Error("agy acp did not advertise a model selector")
        const selected = await rpc(connection.setSessionConfigOption({ sessionId, configId: option.id, value: id }))
        const model = selected.configOptions.find((entry) => entry.id === option.id)
        if (model?.type !== "select" || model.currentValue !== id) throw new Error(`agy acp did not select model ${id}`)
      },
      sessionId,
    }
  } catch (cause) {
    await close()
    if (signal.aborted) {
      if (signal.reason instanceof Error && signal.reason.name === "TimeoutError")
        throw new Error("ACP setup timed out", { cause: signal.reason })
      throw signal.reason
    }
    const detail = cause instanceof Error ? cause.message : String(cause)
    throw new Error(`ACP setup failed: ${detail}`, { cause })
  } finally {
    signal.removeEventListener("abort", interrupt)
  }
}
