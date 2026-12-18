import { describe, expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { Environment } from "@opencode/core/environment/index"
import { McpStdio } from "@opencode/core/mcp/stdio"
import { Global } from "@opencode/util/global"
import { Effect, Layer } from "effect"
import { hostEnvironmentLayer } from "../fixture/environment"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { DIRECTORIES, stdio, world, type Configuration } from "./harness"

const it = testEffect(Layer.empty)

// Exercise config provenance and the fixed-cwd default through real connections, recording every spawn cwd.
const configuredLocal = (
  fields: Partial<ConfigMCP.Local> = {},
  options: {
    readonly era?: "modern" | "legacy"
    readonly global?: boolean
    readonly project?: (directory: string) => string[]
    readonly local?: boolean
  } = {},
) =>
  Effect.gen(function* () {
    const cwdFile = path.join((yield* tmpdirScoped()).path, "cwds")
    const config = stdio(
      { era: options.era ?? "modern" },
      { ...fields, environment: { ...fields.environment, MCP_CWD_FILE: cwdFile } },
    )
    const globalPath = path.join(Global.Path.config, "opencode.json")
    const environment =
      options.local === false
        ? Layer.effect(
            Environment.Service,
            Effect.gen(function* () {
              const current = yield* Environment.Service
              return Environment.Service.of({ ...current, local: false })
            }),
          ).pipe(Layer.provide(hostEnvironmentLayer))
        : hostEnvironmentLayer
    const places = yield* world
    const locations = yield* Effect.forEach(
      DIRECTORIES,
      (directory) => {
        const documents: Configuration[] = []
        if (options.global !== false) documents.push({ path: globalPath, servers: { fixture: config } })
        for (const file of options.project?.(directory) ?? [])
          documents.push({ path: file, servers: { fixture: config } })
        return places.open({ directory, documents, environment })
      },
      { concurrency: "unbounded" },
    )
    for (const location of locations) expect(yield* location.settled("fixture")).toEqual({ status: "connected" })
    const cwds = (yield* Effect.promise(() => fs.readFile(cwdFile, "utf8").catch(() => "")))
      .trim()
      .split("\n")
      .filter(Boolean)
      .sort()
    for (const location of locations) yield* location.close
    return { cwds, count: cwds.length }
  })

describe("MCP config defaults", () => {
  it.live("shares one user-global local server in the host home across Locations", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal()
      expect(result.count).toBe(1)
      expect(result.cwds).toEqual([Global.Path.home])
    }),
  )

  for (const cwd of ["~", DIRECTORIES[0]])
    it.live(`shares a user-global local server with explicit cwd: ${cwd}`, () =>
      Effect.gen(function* () {
        const result = yield* configuredLocal({ cwd })
        expect(result.count).toBe(1)
        expect(result.cwds).toEqual([McpStdio.resolveCwd(DIRECTORIES[0], cwd)])
      }),
    )

  it.live("keeps an explicit relative cwd scoped to each Location", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal({ cwd: "." })
      expect(result.count).toBe(2)
      expect(result.cwds).toEqual(DIRECTORIES.slice().sort())
    }),
  )

  for (const folder of [".", ".opencode"])
    it.live(`a project config in ${folder} replaces the global server's scope`, () =>
      Effect.gen(function* () {
        const result = yield* configuredLocal(
          {},
          { project: (directory) => [path.join(directory, folder, "opencode.json")] },
        )
        expect(result.count).toBe(2)
        expect(result.cwds).toEqual(DIRECTORIES.slice().sort())
      }),
    )

  it.live("keeps pool:false user-global servers in each workspace", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal({ pool: false })
      expect(result.count).toBe(2)
      expect(result.cwds).toEqual(DIRECTORIES.slice().sort())
    }),
  )

  it.live("returns to the workspace cwd after a user-global pooled handshake negotiates legacy", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal({}, { era: "legacy" })
      expect(result.count).toBe(3)
      expect(result.cwds).toEqual([Global.Path.home, ...DIRECTORIES].sort())
    }),
  )

  it.live("keeps user-global local servers in their remote workspace", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal({}, { local: false })
      expect(result.count).toBe(2)
      expect(result.cwds).toEqual(DIRECTORIES.slice().sort())
    }),
  )

  for (const cwd of ["~", DIRECTORIES[0]])
    it.live(`shares a project-local server with fixed cwd by default: ${cwd}`, () =>
      Effect.gen(function* () {
        const result = yield* configuredLocal(
          { cwd },
          {
            global: false,
            project: (directory) => [path.join(directory, ".opencode/opencode.json")],
          },
        )
        expect(result.count).toBe(1)
        expect(result.cwds).toEqual([McpStdio.resolveCwd(DIRECTORIES[0], cwd)])
      }),
    )

  it.live("keeps a project-local server without cwd in each workspace by default", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal(
        {},
        { global: false, project: (directory) => [path.join(directory, ".opencode/opencode.json")] },
      )
      expect(result.count).toBe(2)
      expect(result.cwds).toEqual(DIRECTORIES.slice().sort())
    }),
  )

  it.live("keeps a project-local fixed-cwd server private when pool is false", () =>
    Effect.gen(function* () {
      const result = yield* configuredLocal(
        { pool: false, cwd: DIRECTORIES[0] },
        { global: false, project: (directory) => [path.join(directory, ".opencode/opencode.json")] },
      )
      expect(result.count).toBe(2)
      expect(result.cwds).toEqual([DIRECTORIES[0], DIRECTORIES[0]])
    }),
  )
})
