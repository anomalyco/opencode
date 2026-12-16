export * as Lsp from "./lsp.js"

import { existsSync } from "node:fs"
import path from "node:path"
import { Lsp as Schema } from "@opencode/schema/lsp"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer } from "effect"
import { Location } from "./location.js"
import { make } from "./lsp/builtins.js"
import { Client } from "./lsp/client.js"
import { State } from "./state.js"

const LANGUAGE_IDS: Record<string, string> = {
  ".ts": "typescript",
  ".mts": "typescript",
  ".cts": "typescript",
  ".tsx": "typescriptreact",
  ".js": "javascript",
  ".mjs": "javascript",
  ".cjs": "javascript",
  ".jsx": "javascriptreact",
  ".py": "python",
  ".pyi": "python",
  ".rs": "rust",
  ".go": "go",
  ".php": "php",
  ".phtml": "php",
}

type Data = {
  servers: Schema.Server[]
}

export type Editor = {
  list: () => readonly Schema.Server[]
  get: (name: string) => Schema.Server | undefined
  set: (server: Schema.Server) => void
  remove: (name: string) => void
}

export interface Interface extends State.Transformable<Editor> {
  readonly status: () => readonly Schema.Status[]
  readonly diagnostics: (input: Schema.DiagnosticsInput) => Effect.Effect<readonly Schema.Diagnostic[], Schema.Error>
  readonly definition: (input: Schema.PositionInput) => Effect.Effect<readonly Schema.Location[], Schema.Error>
  readonly references: (input: Schema.ReferencesInput) => Effect.Effect<readonly Schema.Location[], Schema.Error>
  readonly hover: (input: Schema.PositionInput) => Effect.Effect<Schema.Hover | null, Schema.Error>
  readonly request: (input: Schema.RequestInput) => Effect.Effect<unknown, Schema.Error>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/v2/LSP") {}

function findRoot(file: string, boundary: string, markers?: readonly string[]) {
  const directory = path.dirname(file)
  const relative = path.relative(boundary, directory)
  if (relative.startsWith("..") || path.isAbsolute(relative)) return directory
  if (!markers?.length) return boundary
  let current = directory
  while (true) {
    if (markers.some((marker) => existsSync(path.join(current, marker)))) return current
    if (current === boundary) return boundary
    const parent = path.dirname(current)
    if (parent === current) return boundary
    const up = path.relative(boundary, parent)
    if (up.startsWith("..") || path.isAbsolute(up)) return boundary
    current = parent
  }
}

function fail(cause: unknown, server?: string, file?: string) {
  return new Schema.Error({
    message: cause instanceof Error ? cause.message : String(cause),
    ...(server ? { server } : {}),
    ...(file ? { file } : {}),
  })
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const location = yield* Location.Service
    const state = State.create<Data, Editor>({
      name: "lsp",
      initial: () => ({ servers: make() }),
      editor: (editor) => ({
        list: () => editor.servers,
        get: (name) => editor.servers.find((server) => server.name === name),
        set: (server) => {
          const index = editor.servers.findIndex((item) => item.name === server.name)
          if (index === -1) editor.servers.push(server)
          else editor.servers[index] = server
        },
        remove: (name) => {
          editor.servers = editor.servers.filter((server) => server.name !== name)
        },
      }),
    })
    const clients = new Map<string, { client: Client; server: Schema.Server }>()
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => {
        for (const entry of clients.values()) entry.client.dispose()
        clients.clear()
      }),
    )

    const target = (file: string) =>
      Effect.gen(function* () {
        const resolved = path.resolve(location.directory, file)
        if (!existsSync(resolved)) {
          return yield* Effect.fail(new Schema.Error({ message: `File not found: ${file}`, file: resolved }))
        }
        const extension = path.extname(resolved).toLowerCase()
        const server = state.get().servers.find((item) => (item.extensions ?? []).includes(extension))
        if (!server) {
          return yield* Effect.fail(
            new Schema.Error({
              message: `No language server handles ${extension || file}. Add one to lsp in the config or from a plugin.`,
              file: resolved,
            }),
          )
        }
        const root = findRoot(resolved, location.project.directory, server.markers)
        const key = `${server.name}\0${root}\0${server.command.join("\0")}`
        const existing = clients.get(key)
        if (existing?.client.usable) return { ...existing, file: resolved, root }
        const client = new Client({
          command: server.command,
          root,
          env: server.env,
          initialization: server.initialization,
          refresh: server.refresh,
          language: (input) => {
            const ext = path.extname(input).toLowerCase()
            return server.languageIds?.[ext] ?? LANGUAGE_IDS[ext] ?? (ext.slice(1) || "plaintext")
          },
        })
        const entry = { client, server }
        clients.set(key, entry)
        return { ...entry, file: resolved, root }
      })

    const run = <A>(input: string, operation: (client: Client, file: string) => Promise<A>) =>
      Effect.gen(function* () {
        const found = yield* target(input)
        const value = yield* Effect.tryPromise({
          try: () => operation(found.client, found.file),
          catch: (cause) => fail(cause, found.server.name, found.file),
        })
        return value
      })

    const diagnostics = Effect.fn("LSP.diagnostics")(function* (input: Schema.DiagnosticsInput) {
      const result = yield* run(input.file, (client, file) => client.check(file, input.timeoutMs))
      return result as readonly Schema.Diagnostic[]
    })

    const locate = Effect.fnUntraced(function* (input: Schema.PositionInput) {
      const found = yield* target(input.file)
      const params = yield* Effect.tryPromise({
        try: () => found.client.position(found.file, input.line, input.character),
        catch: (cause) => fail(cause, found.server.name, found.file),
      })
      return { found, params }
    })

    const at = (input: Schema.PositionInput, method: string, params: (value: unknown) => unknown, timeoutMs?: number) =>
      Effect.gen(function* () {
        const located = yield* locate(input)
        return yield* Effect.tryPromise({
          try: () => located.found.client.request(method, params(located.params), timeoutMs),
          catch: (cause) => fail(cause, located.found.server.name, located.found.file),
        })
      })

    const definition = Effect.fn("LSP.definition")(function* (input: Schema.PositionInput) {
      const result = yield* at(input, "textDocument/definition", (value) => value)
      return (Array.isArray(result) ? result : result ? [result] : []) as readonly Schema.Location[]
    })

    const references = Effect.fn("LSP.references")(function* (input: Schema.ReferencesInput) {
      const result = yield* at(input, "textDocument/references", (value) => ({
        ...(value as Record<string, unknown>),
        context: { includeDeclaration: input.includeDeclaration ?? true },
      }))
      return (Array.isArray(result) ? result : result ? [result] : []) as readonly Schema.Location[]
    })

    const hover = Effect.fn("LSP.hover")(function* (input: Schema.PositionInput) {
      const result = yield* at(input, "textDocument/hover", (value) => value)
      return (result ?? null) as Schema.Hover | null
    })

    const request = Effect.fn("LSP.request")(function* (input: Schema.RequestInput) {
      if (input.line !== undefined && input.character !== undefined) {
        return yield* at(
          { file: input.file, line: input.line, character: input.character },
          input.method,
          (value) => input.params ?? (value as Record<string, unknown>).position,
          input.timeoutMs,
        )
      }
      const found = yield* target(input.file)
      return yield* Effect.tryPromise({
        try: async () => {
          await found.client.initialize()
          return found.client.request(input.method, input.params, input.timeoutMs)
        },
        catch: (cause) => fail(cause, found.server.name, found.file),
      })
    })

    const status = () => {
      const running = [...clients.values()].filter((entry) => entry.client.running)
      return state.get().servers.map((server) => ({
        name: server.name,
        running: running.filter(
          (entry) => entry.server.name === server.name && entry.server.command.join("\0") === server.command.join("\0"),
        ).length,
      }))
    }

    return Service.of({
      transform: state.transform,
      reload: state.reload,
      status,
      diagnostics,
      definition,
      references,
      hover,
      request,
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Location.node],
})
