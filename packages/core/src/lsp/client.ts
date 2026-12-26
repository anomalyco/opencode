import type { PlatformPath } from "node:path"
import { encodeFilePath } from "@opencode/util/path"

export interface Session {
  readonly write: (data: string) => void
  readonly kill: () => void
}

export interface SpawnInput {
  readonly command: readonly string[]
  readonly root: string
  readonly env: Record<string, string>
  readonly onStdout: (chunk: Uint8Array) => void
  readonly onStderr: (chunk: Uint8Array) => void
  readonly onExit: () => void
}

export interface Options {
  readonly command: readonly string[]
  readonly root: string
  readonly env?: Record<string, string>
  readonly initialization?: Record<string, unknown>
  readonly refresh?: "reopen" | "change"
  readonly timeoutMs?: number
  readonly path: PlatformPath
  readonly language: (file: string) => string
  readonly readFile: (file: string) => Promise<string>
  readonly spawn: (input: SpawnInput) => Promise<Session>
}

type Pending = {
  readonly resolve: (value: unknown) => void
  readonly reject: (error: Error) => void
  readonly timer: ReturnType<typeof setTimeout>
}

type Waiter = {
  readonly resolve: (value: unknown[]) => void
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

function isTransient(error: unknown) {
  if (!(error instanceof Error)) return false
  if ("code" in error && (error.code === -32801 || error.code === -32802)) return true
  return /content modified|server cancelled/i.test(error.message)
}

// One process per project root. The client speaks just enough JSON-RPC for diagnostics, definition,
// references and hover, matching the tools OpenCode v2 otherwise lacks.
export class Client {
  readonly command: readonly string[]
  readonly root: string
  private readonly path: PlatformPath
  private readonly language: (file: string) => string
  private readonly env: Record<string, string>
  private readonly initializationOptions?: Record<string, unknown>
  private readonly refresh: "reopen" | "change"
  private readonly timeoutMs: number
  private readonly readFile: (file: string) => Promise<string>
  private readonly spawn: (input: SpawnInput) => Promise<Session>
  private session: Session | null = null
  private readonly state = { buffer: Buffer.alloc(0) }
  private nextId = 1
  private readonly pending = new Map<number, Pending>()
  private readonly diagnostics = new Map<string, unknown[]>()
  private readonly versions = new Map<string, number>()
  private readonly waiters = new Map<string, Set<Waiter>>()
  private readonly opened = new Set<string>()
  private stderr = ""
  private initializing: Promise<void> | undefined
  private pull = false
  private dead = false
  private retired = false
  private active = 0

  constructor(options: Options) {
    this.command = options.command
    this.root = options.root
    this.path = options.path
    this.env = options.env ?? {}
    this.initializationOptions = options.initialization
    this.refresh = options.refresh ?? "reopen"
    this.timeoutMs = options.timeoutMs ?? 30_000
    this.language = options.language
    this.readFile = options.readFile
    this.spawn = options.spawn
  }

  get running() {
    return this.session !== null && this.usable
  }

  get usable() {
    return !this.dead && !this.retired
  }

  private uri(file: string) {
    return `file://${encodeFilePath(file)}`
  }

  private async start() {
    if (this.session) return this.session
    this.stderr = ""
    let handle: Session | undefined
    let exited = false
    const session = await this.spawn({
      command: this.command,
      root: this.root,
      env: this.env,
      onStdout: (chunk) => {
        for (const message of readFrames(this.state, Buffer.from(chunk))) this.handle(message)
      },
      onStderr: (chunk) => {
        this.stderr = (this.stderr + Buffer.from(chunk).toString()).slice(-2000)
      },
      onExit: () => {
        exited = true
        if (!handle || this.session !== handle) return
        this.session = null
        this.fail(new Error(`language server exited. ${this.stderrTail()}`))
      },
    })
    if (this.dead || this.retired) {
      session.kill()
      throw new Error("language server is no longer available")
    }
    if (exited) {
      session.kill()
      throw new Error(`language server exited. ${this.stderrTail()}`)
    }
    handle = session
    this.session = session
    return session
  }

  dispose() {
    this.dead = true
    const session = this.session
    if (!session) {
      this.fail(new Error("language server disposed"))
      return
    }
    try {
      this.write({ jsonrpc: "2.0", id: this.nextId++, method: "shutdown", params: null })
      this.write({ jsonrpc: "2.0", method: "exit", params: null })
    } catch {
      // The server may already be gone; killing below covers it.
    }
    this.session = null
    this.fail(new Error("language server disposed"))
    setTimeout(() => session.kill(), 300).unref()
  }

  retire() {
    if (this.retired || this.dead) return
    this.retired = true
    if (this.active === 0) this.dispose()
  }

  private async use<T>(operation: () => Promise<T>) {
    if (this.dead || this.retired) throw new Error("language server is no longer available")
    this.active++
    try {
      return await operation()
    } finally {
      this.active--
      if (this.retired && this.active === 0) this.dispose()
    }
  }

  initialize() {
    return this.use(() => this.initializeSession())
  }

  private initializeSession() {
    if (this.initializing) return this.initializing
    this.initializing = (async () => {
      try {
        await this.start()
        const rootUri = this.uri(this.root)
        const result = await this.send("initialize", {
          processId: process.pid,
          rootUri,
          ...(this.initializationOptions ? { initializationOptions: this.initializationOptions } : {}),
          workspaceFolders: [{ uri: rootUri, name: this.path.basename(this.root) }],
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
    return this.initializing
  }

  check(file: string, timeoutMs = this.timeoutMs) {
    return this.use(() => this.checkFile(file, timeoutMs))
  }

  private async checkFile(file: string, timeoutMs: number) {
    await this.initializeSession()
    const uri = this.uri(file)
    if (this.pull) {
      await this.sync(file)
      return this.pollDiagnostics(uri, timeoutMs)
    }
    const wait = this.waitForDiagnostics(uri, timeoutMs, { fresh: true })
    await this.sync(file)
    return wait
  }

  position(file: string, line: number, character: number) {
    return this.use(() => this.positionFile(file, line, character))
  }

  private async positionFile(file: string, line: number, character: number) {
    await this.sync(file)
    return {
      textDocument: { uri: this.uri(file) },
      position: { line: line - 1, character: character - 1 },
    }
  }

  request(method: string, params: unknown, timeoutMs = this.timeoutMs) {
    return this.use(() => this.requestMethod(method, params, timeoutMs))
  }

  private async requestMethod(method: string, params: unknown, timeoutMs: number) {
    await this.initializeSession()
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
    if (!this.session) throw new Error("language server is not running")
    this.session.write(frame(message))
  }

  private notify(message: unknown) {
    this.write(message)
  }

  private fail(error: Error) {
    this.dead = true
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(error)
    }
    this.pending.clear()
    for (const [uri, set] of this.waiters) {
      for (const waiter of set) {
        clearTimeout(waiter.timer)
        waiter.reject(error)
      }
      this.waiters.delete(uri)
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

  private addWaiter(uri: string, waiter: Waiter) {
    const set = this.waiters.get(uri)
    if (set) {
      set.add(waiter)
      return
    }
    this.waiters.set(uri, new Set([waiter]))
  }

  private removeWaiter(uri: string, waiter: Waiter) {
    const set = this.waiters.get(uri)
    if (!set) return
    set.delete(waiter)
    if (set.size === 0) this.waiters.delete(uri)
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
        const waiters = this.waiters.get(uri)
        if (waiters) {
          this.waiters.delete(uri)
          for (const waiter of waiters) {
            clearTimeout(waiter.timer)
            waiter.resolve(diagnostics)
          }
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
      const failure = new Error(typeof error?.message === "string" ? error.message : "language server request failed")
      if (typeof error?.code === "number") Object.assign(failure, { code: error.code })
      pending.reject(failure)
      return
    }
    pending.resolve(message.result)
  }

  private async open(file: string) {
    await this.initializeSession()
    const uri = this.uri(file)
    if (this.opened.has(uri)) return uri
    const text = await this.readFile(file)
    if (this.opened.has(uri)) return uri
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
    const uri = this.uri(file)
    if (!this.opened.has(uri)) return this.open(file)
    if (this.refresh === "change") {
      const version = (this.versions.get(uri) ?? 1) + 1
      const text = await this.readFile(file)
      this.versions.set(uri, version)
      this.notify({
        jsonrpc: "2.0",
        method: "textDocument/didChange",
        params: {
          textDocument: { uri, version },
          contentChanges: [{ text }],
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
      try {
        const result = await this.send(
          "textDocument/diagnostic",
          { textDocument: { uri } },
          Math.max(1000, deadline - Date.now()),
        )
        const items = record(result)?.items
        if (!Array.isArray(items)) throw new Error("language server returned an invalid diagnostic report")
        return items
      } catch (error) {
        if (!isTransient(error)) throw error
        const remaining = deadline - Date.now()
        if (remaining <= 0) throw error
        await new Promise((resolve) => setTimeout(resolve, Math.min(250, remaining)))
      }
    }
  }

  private waitForDiagnostics(uri: string, timeoutMs: number, options: { fresh?: boolean } = {}) {
    if (!options.fresh && this.diagnostics.has(uri)) return Promise.resolve(this.diagnostics.get(uri) ?? [])
    return new Promise<unknown[]>((resolve, reject) => {
      const waiter: Waiter = {
        resolve,
        reject,
        timer: setTimeout(() => {
          this.removeWaiter(uri, waiter)
          reject(new Error(`No diagnostics from language server within ${timeoutMs}ms`))
        }, timeoutMs),
      }
      this.addWaiter(uri, waiter)
    })
  }
}
