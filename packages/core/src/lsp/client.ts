import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process"
import { readFileSync } from "node:fs"
import path from "node:path"
import { pathToFileURL } from "node:url"

export interface Options {
  readonly command: readonly string[]
  readonly root: string
  readonly env?: Record<string, string>
  readonly initialization?: Record<string, unknown>
  readonly refresh?: "reopen" | "change"
  readonly timeoutMs?: number
  readonly language: (file: string) => string
}

type Pending = {
  readonly resolve: (value: unknown) => void
  readonly reject: (error: Error) => void
  readonly timer: ReturnType<typeof setTimeout>
}

type Message = Record<string, unknown>

function record(value: unknown): Message | undefined {
  if (typeof value !== "object" || value === null) return undefined
  return value as Message
}

function frame(message: unknown) {
  const body = JSON.stringify(message)
  return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`
}

function readFrames(state: { buffer: Buffer }, chunk: Buffer) {
  state.buffer = Buffer.concat([state.buffer, chunk])
  const messages: unknown[] = []
  for (;;) {
    const headerEnd = state.buffer.indexOf("\r\n\r\n")
    if (headerEnd < 0) return messages
    const header = state.buffer.subarray(0, headerEnd).toString()
    const match = /content-length:\s*(\d+)/i.exec(header)
    if (!match) {
      state.buffer = state.buffer.subarray(headerEnd + 4)
      continue
    }
    const length = Number(match[1])
    const bodyStart = headerEnd + 4
    if (state.buffer.length < bodyStart + length) return messages
    const body = state.buffer.subarray(bodyStart, bodyStart + length).toString()
    state.buffer = state.buffer.subarray(bodyStart + length)
    try {
      messages.push(JSON.parse(body))
    } catch {
      // A truncated or non-JSON body is not worth throwing over: the next call will time out and say so.
    }
  }
}

// One process per project root. The client speaks just enough JSON-RPC for diagnostics, definition,
// references and hover, matching the tools OpenCode v2 otherwise lacks.
export class Client {
  readonly command: readonly string[]
  readonly root: string
  private readonly language: (file: string) => string
  private readonly env: Record<string, string>
  private readonly initialization?: Record<string, unknown>
  private readonly refresh: "reopen" | "change"
  private readonly timeoutMs: number
  private child: ChildProcessWithoutNullStreams | null = null
  private readonly state = { buffer: Buffer.alloc(0) }
  private nextId = 1
  private readonly pending = new Map<number, Pending>()
  private readonly diagnostics = new Map<string, unknown[]>()
  private readonly versions = new Map<string, number>()
  private readonly waiters = new Map<string, (value: unknown[] | null) => void>()
  private readonly opened = new Set<string>()
  private stderr = ""
  private ready: Promise<void> | undefined
  private pull = false
  private dead = false

  constructor(options: Options) {
    this.command = options.command
    this.root = options.root
    this.env = options.env ?? {}
    this.initialization = options.initialization
    this.refresh = options.refresh ?? "reopen"
    this.timeoutMs = options.timeoutMs ?? 30_000
    this.language = options.language
  }

  get running() {
    return this.child !== null
  }

  get usable() {
    return !this.dead
  }

  start() {
    if (this.child) return this.child
    this.stderr = ""
    const child = spawn(this.command[0], this.command.slice(1), {
      cwd: this.root,
      stdio: ["pipe", "pipe", "pipe"],
      env: { ...process.env, NO_COLOR: "1", ...this.env },
    })
    this.child = child
    child.stdout.on("data", (chunk: Buffer) => {
      for (const message of readFrames(this.state, chunk)) this.handle(message)
    })
    child.stderr.on("data", (chunk: Buffer) => {
      this.stderr = (this.stderr + chunk.toString()).slice(-2000)
    })
    child.on("error", (error) => {
      if (this.child !== child) return
      this.child = null
      this.fail(error)
    })
    child.on("exit", () => {
      if (this.child !== child) return
      this.child = null
      this.fail(new Error(`language server exited. ${this.stderrTail()}`))
    })
    return child
  }

  dispose() {
    this.dead = true
    const child = this.child
    if (!child) return
    this.child = null
    try {
      this.write({ jsonrpc: "2.0", id: this.nextId++, method: "shutdown", params: null })
      this.write({ jsonrpc: "2.0", method: "exit", params: null })
    } catch {
      // The server may already be gone; killing below covers it.
    }
    setTimeout(() => child.kill(), 300).unref()
  }

  async initialize() {
    if (this.ready) return this.ready
    this.ready = (async () => {
      try {
        this.start()
        const rootUri = pathToFileURL(this.root).href
        const result = await this.send("initialize", {
          processId: process.pid,
          rootUri,
          ...(this.initialization ? { initializationOptions: this.initialization } : {}),
          workspaceFolders: [{ uri: rootUri, name: path.basename(this.root) }],
          capabilities: {
            workspace: { configuration: true, workspaceFolders: true },
            window: { workDoneProgress: true },
            textDocument: {
              synchronization: {},
              publishDiagnostics: {},
              definition: {},
              references: {},
              hover: {},
            },
          },
        })
        this.pull = Boolean(record(record(result)?.capabilities)?.diagnosticProvider)
        this.notify({ jsonrpc: "2.0", method: "initialized", params: {} })
      } catch (error) {
        this.dead = true
        this.dispose()
        throw error
      }
    })()
    return this.ready
  }

  async check(file: string, timeoutMs = this.timeoutMs) {
    await this.initialize()
    const uri = pathToFileURL(file).href
    if (this.pull) {
      await this.sync(file)
      return this.pollDiagnostics(uri, timeoutMs)
    }
    const wait = this.waitForDiagnostics(uri, timeoutMs, { fresh: true })
    await this.sync(file)
    return wait
  }

  async position(file: string, line: number, character: number) {
    await this.sync(file)
    return {
      textDocument: { uri: pathToFileURL(file).href },
      position: { line: line - 1, character: character - 1 },
    }
  }

  async request(method: string, params: unknown, timeoutMs = this.timeoutMs) {
    await this.initialize()
    return this.send(method, params, timeoutMs)
  }

  private async send(method: string, params: unknown, timeoutMs = this.timeoutMs) {
    const id = this.nextId++
    return new Promise<unknown>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        reject(new Error(`${method} timed out after ${timeoutMs}ms`))
      }, timeoutMs)
      this.pending.set(id, { resolve, reject, timer })
      try {
        this.write({ jsonrpc: "2.0", id, method, params })
      } catch (error) {
        clearTimeout(timer)
        this.pending.delete(id)
        reject(error instanceof Error ? error : new Error(String(error)))
      }
    })
  }

  private write(message: unknown) {
    if (!this.child || !this.child.stdin.writable) throw new Error("language server is not running")
    this.child.stdin.write(frame(message))
  }

  private notify(message: unknown) {
    this.write(message)
  }

  private fail(error: Error) {
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(error)
    }
    this.pending.clear()
    for (const [uri, resolve] of this.waiters) {
      this.waiters.delete(uri)
      resolve(null)
    }
  }

  private stderrTail() {
    return this.stderr
      .trim()
      .split("\n")
      .filter(Boolean)
      .slice(-3)
      .join(" | ")
  }

  private handle(value: unknown) {
    const message = record(value)
    if (!message) return
    if (typeof message.method === "string") {
      if (message.method === "textDocument/publishDiagnostics") {
        const params = record(message.params)
        const uri = params?.uri
        if (typeof uri !== "string") return
        const diagnostics = Array.isArray(params?.diagnostics) ? params.diagnostics : []
        this.diagnostics.set(uri, diagnostics)
        const waiter = this.waiters.get(uri)
        if (waiter) {
          this.waiters.delete(uri)
          waiter(diagnostics)
        }
        return
      }
      if (message.id !== undefined) {
        const params = record(message.params)
        const result =
          message.method === "workspace/configuration" && Array.isArray(params?.items)
            ? params.items.map(() => null)
            : null
        this.notify({ jsonrpc: "2.0", id: message.id, result })
      }
      return
    }
    if (typeof message.id !== "number") return
    const pending = this.pending.get(message.id)
    if (!pending) return
    this.pending.delete(message.id)
    clearTimeout(pending.timer)
    if (message.error) {
      const error = record(message.error)
      pending.reject(new Error(typeof error?.message === "string" ? error.message : "language server request failed"))
      return
    }
    pending.resolve(message.result)
  }

  private async open(file: string) {
    await this.initialize()
    const uri = pathToFileURL(file).href
    if (this.opened.has(uri)) return uri
    const text = readFileSync(file, "utf8")
    this.notify({
      jsonrpc: "2.0",
      method: "textDocument/didOpen",
      params: {
        textDocument: { uri, languageId: this.language(file), version: 1, text },
      },
    })
    this.opened.add(uri)
    this.versions.set(uri, 1)
    return uri
  }

  private async sync(file: string) {
    const uri = pathToFileURL(file).href
    if (!this.opened.has(uri)) return this.open(file)
    if (this.refresh === "change") {
      const version = (this.versions.get(uri) ?? 1) + 1
      this.versions.set(uri, version)
      this.notify({
        jsonrpc: "2.0",
        method: "textDocument/didChange",
        params: {
          textDocument: { uri, version },
          contentChanges: [{ text: readFileSync(file, "utf8") }],
        },
      })
      return uri
    }
    this.notify({ jsonrpc: "2.0", method: "textDocument/didClose", params: { textDocument: { uri } } })
    this.opened.delete(uri)
    this.diagnostics.delete(uri)
    return this.open(file)
  }

  private async pollDiagnostics(uri: string, timeoutMs: number) {
    const deadline = Date.now() + timeoutMs
    for (;;) {
      let diagnostics: unknown[] | null = null
      try {
        const result = await this.send(
          "textDocument/diagnostic",
          { textDocument: { uri } },
          Math.max(1000, deadline - Date.now()),
        )
        const items = record(result)?.items
        diagnostics = Array.isArray(items) ? items : []
      } catch {
        // rust-analyzer cancels the request while it is still loading the crate.
      }
      if (diagnostics !== null && diagnostics.length > 0) return diagnostics
      if (Date.now() + 1000 > deadline) return diagnostics ?? []
      await new Promise((resolve) => setTimeout(resolve, 250))
    }
  }

  private waitForDiagnostics(uri: string, timeoutMs: number, options: { fresh?: boolean } = {}) {
    if (!options.fresh && this.diagnostics.has(uri)) return Promise.resolve(this.diagnostics.get(uri) ?? [])
    return new Promise<unknown[]>((resolve) => {
      const timer = setTimeout(() => {
        this.waiters.delete(uri)
        resolve([])
      }, timeoutMs)
      this.waiters.set(uri, (value) => {
        clearTimeout(timer)
        resolve(value ?? [])
      })
    })
  }
}
