import type { Client } from "@agentclientprotocol/sdk"
import { execFile, spawn } from "node:child_process"
import { Writable } from "node:stream"

export type Connect = typeof connect

const CLOSE_TIMEOUT_MS = 2_000

export async function connect(
  command: readonly [string, ...string[]],
  cwd: string,
  client: Client,
  signal: AbortSignal,
  resume?: { sessionId: string; legacy?: boolean },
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
  child.once("error", (cause) => exited.reject(new Error(`Cannot start ACP agent: ${cause.message}`)))
  child.once("exit", (code, signal) => exited.reject(new Error(`ACP agent exited (${code ?? signal})`)))
  // The child can exit while no request is outstanding.
  void exited.promise.catch(() => {})
  const stop = () => {
    child.stdin.destroy()
    child.stdout.destroy()
    if (!child.pid) return
    if (process.platform === "win32") {
      if (child.exitCode !== null || child.signalCode !== null) return
      execFile("taskkill", ["/pid", String(child.pid), "/T", "/F"], { windowsHide: true }, (error) => {
        if (error && child.exitCode === null && child.signalCode === null) child.kill("SIGKILL")
      })
      return
    }
    // The detached group can still contain descendants after its leader exits.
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
      let timer: ReturnType<typeof setTimeout> | undefined
      try {
        await Promise.race([
          reaped,
          new Promise<void>((resolve) => {
            timer = setTimeout(() => {
              if (process.platform === "win32" && child.exitCode === null && child.signalCode === null) {
                child.kill("SIGKILL")
              }
              resolve()
            }, CLOSE_TIMEOUT_MS)
            timer.unref()
          }),
        ])
      } finally {
        clearTimeout(timer)
      }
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
    if (initialized.protocolVersion !== 1) throw new Error("ACP agent does not support ACP protocol version 1")
    const session = resume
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
    const sessionId = session.sessionId
    return {
      close,
      closed: Promise.race([connection.closed, reaped]),
      session,
      image: initialized.agentCapabilities?.promptCapabilities?.image === true,
      prompt: (prompt: Parameters<typeof connection.prompt>[0]["prompt"], written?: () => void) => {
        promptWritten = written
        return rpc(connection.prompt({ sessionId, prompt }))
      },
      cancel: () => rpc(connection.cancel({ sessionId })),
      setConfig: (configId: string, value: string) =>
        rpc(connection.setSessionConfigOption({ sessionId, configId, value })),
      extension: (method: string, params: Record<string, unknown>) =>
        rpc(connection.extMethod(method, { ...params, sessionId })),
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
