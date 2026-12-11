import { describe, expect, test } from "bun:test"
import path from "node:path"
import ts from "typescript"
import { createProgramScanner, formatLeaks } from "../script/promise-surface.js"

const ROOT = path.resolve("/virtual/packages/ai")

function createVirtualScanner(files: Record<string, string>) {
  const normalized = new Map<string, string>(
    Object.entries(files).map(([rel, content]) => [path.resolve(ROOT, rel), content]),
  )
  const options: ts.CompilerOptions = {
    target: ts.ScriptTarget.ESNext,
    module: ts.ModuleKind.NodeNext,
    moduleResolution: ts.ModuleResolutionKind.NodeNext,
    strict: true,
    noEmit: true,
    noLib: true,
    skipLibCheck: true,
    types: [],
  }
  const host: ts.CompilerHost = {
    getSourceFile(fileName, languageVersion) {
      const content = normalized.get(path.resolve(fileName))
      if (content === undefined) return undefined
      return ts.createSourceFile(fileName, content, languageVersion, true)
    },
    getDefaultLibFileName: () => path.resolve(ROOT, "node_modules/typescript/lib/lib.es5.d.ts"),
    writeFile: () => {},
    getCurrentDirectory: () => ROOT,
    getCanonicalFileName: (fileName) => fileName,
    useCaseSensitiveFileNames: () => true,
    getNewLine: () => "\n",
    fileExists: (fileName) => normalized.has(path.resolve(fileName)),
    readFile: (fileName) => normalized.get(path.resolve(fileName)),
    directoryExists: () => true,
    getDirectories: () => [],
  }
  const program = ts.createProgram([...normalized.keys()], options, host)
  return createProgramScanner(program, ROOT)
}

const BASE_FILES: Record<string, string> = {
  "node_modules/typescript/lib/lib.es5.d.ts": `
    interface Array<T> { length: number }
    interface ReadonlyArray<T> { readonly length: number }
    interface Promise<T> { then<R>(onfulfilled?: (value: T) => R): Promise<R> }
    interface Error { name: string; message: string }
    interface ErrorConstructor { new (message?: string): Error }
    declare var Error: ErrorConstructor
  `,
  "node_modules/effect/package.json": JSON.stringify({
    name: "effect",
    exports: {
      ".": { types: "./Effect.d.ts" },
      "./ErrorReporter": { types: "./ErrorReporter.d.ts" },
    },
  }),
  "node_modules/effect/Effect.d.ts": `
    export interface Effect<A, E = never, R = never> {
      readonly _A: A
      readonly _E: E
      readonly _R: R
    }
    export interface Duration {
      readonly _tag: "Duration"
    }
    export type DurationInput = number | Duration
  `,
  "node_modules/effect/ErrorReporter.d.ts": `
    declare global {
      interface Error {
        readonly effectCause?: unknown
      }
    }
    export {}
  `,
  "src/effect.ts": `
    export interface InternalRuntime {
      readonly tag: "runtime"
    }
  `,
  "src/api.ts": `
    export interface Http {
      readonly kind: "http"
    }
    export interface PublicApi {
      readonly name: string
    }
  `,
  "src/route/transport/websocket.ts": `
    export interface Channel {
      readonly open: boolean
    }
  `,
}

describe("promise-surface guard", () => {
  test("passes on a clean Promise-facing entry point including Error subclasses", () => {
    const scan = createVirtualScanner({
      ...BASE_FILES,
      "src/index.ts": `
        import type { PublicApi } from "./api.js"
        export class ClientError extends Error {
          readonly code: string = "E"
        }
        export interface Result {
          readonly text: string
          readonly api: PublicApi
          readonly error?: ClientError
        }
        export function run(prompt: string): Promise<Result> {
          throw new ClientError(prompt)
        }
      `,
    })

    const result = scan([[".", "./src/index.ts"]])
    expect(result.entryCount).toBe(1)
    expect(result.leaks).toEqual([])
  })

  test("catches planted Effect types in return values, parameters, properties, and type aliases", () => {
    const scan = createVirtualScanner({
      ...BASE_FILES,
      "src/index.ts": `
        import type { Effect, DurationInput } from "effect"
        export interface BadOptions {
          readonly timeout: DurationInput
          readonly optionalTimeout?: DurationInput
        }
        export function leaky(options: BadOptions): Promise<Effect<string, Error, never>> {
          throw new Error(String(options))
        }
      `,
    })

    const result = scan([[".", "./src/index.ts"]])
    expect(result.leaks).toEqual([
      {
        entry: "@opencode/ai",
        path: "leaky › (options) › timeout",
        target: "DurationInput",
        source: "effect/Effect.d.ts",
      },
      {
        entry: "@opencode/ai",
        path: "leaky › (options) › optionalTimeout",
        target: "Duration",
        source: "effect/Effect.d.ts",
      },
      {
        entry: "@opencode/ai",
        path: "leaky › ()",
        target: "Effect<string, Error, never>",
        source: "effect/Effect.d.ts",
      },
      {
        entry: "@opencode/ai",
        path: "type BadOptions › timeout",
        target: "DurationInput",
        source: "effect/Effect.d.ts",
      },
      {
        entry: "@opencode/ai",
        path: "type BadOptions › optionalTimeout",
        target: "Duration",
        source: "effect/Effect.d.ts",
      },
    ])
    expect(formatLeaks(result.entryCount, result.leaks)).toContain(
      "@opencode/ai › leaky › () › Effect<string, Error, never> [effect/Effect.d.ts]",
    )
  })

  test("catches planted Effect-only package internals", () => {
    const scan = createVirtualScanner({
      ...BASE_FILES,
      "src/apis.ts": `
        import type { InternalRuntime } from "./effect.js"
        import type { Http } from "./api.js"
        import type { Channel } from "./route/transport/websocket.js"
        export interface LeakedInternals {
          readonly runtime: InternalRuntime
          readonly http: Http
          readonly channel: Channel
        }
      `,
    })

    const result = scan([["./apis", "./src/apis.ts"]])
    expect(result.leaks).toEqual([
      {
        entry: "@opencode/ai/apis",
        path: "type LeakedInternals › runtime",
        target: "InternalRuntime",
        source: "internal:effect.ts",
      },
      {
        entry: "@opencode/ai/apis",
        path: "type LeakedInternals › http",
        target: "Http",
        source: "internal:api.ts#Http",
      },
      {
        entry: "@opencode/ai/apis",
        path: "type LeakedInternals › channel",
        target: "Channel",
        source: "internal:route/transport/websocket.ts#Channel",
      },
    ])
  })

  test("ignores value-side statics on type-only re-exports", () => {
    const scan = createVirtualScanner({
      ...BASE_FILES,
      "src/schema-holder.ts": `
        import type { Effect } from "effect"
        export class ValueWithEffectStatic {
          readonly text: string = ""
          static readonly decode: Effect<string> = undefined as never
        }
      `,
      "src/index.ts": `
        export type { ValueWithEffectStatic } from "./schema-holder.js"
      `,
    })

    const result = scan([[".", "./src/index.ts"]])
    expect(result.leaks).toEqual([])
  })
})
