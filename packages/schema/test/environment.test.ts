import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { ProjectEnvironment } from "../src/environment.js"
import { Environment } from "../src/index.js"

const decode = (input: unknown) =>
  Schema.decodeUnknownSync(ProjectEnvironment.Manifest, { onExcessProperty: "ignore" })(input)
const encode = Schema.encodeSync(ProjectEnvironment.Manifest)

const minimal = {
  schemaVersion: 1,
  isolation: { provider: "local", network: "open", filesystem: "location" },
} as const

const full = {
  schemaVersion: 1,
  isolation: {
    provider: "sandbox",
    network: "restricted",
    allow: ["registry.npmjs.org"],
    filesystem: "project",
  },
  toolchain: {
    runtime: "bun",
    packageManager: "bun",
    versions: { bun: "1.4.4", node: "22.0.0" },
  },
  commands: {
    install: "bun install",
    build: "bun run build",
    test: "bun test",
    lint: "bun run lint",
    typecheck: "bun run typecheck",
    dev: "bun run dev",
  },
  ports: [3000, 65535],
  capabilities: { skills: ["review"], plugins: ["@acme/plugin"], mcp: ["docs"] },
  variables: { DATABASE_URL: "Postgres connection string" },
  bootstrap: {
    verifiedAt: 1_700_000_000_000,
    checks: [{ command: "bun test", ok: true, durationMs: 1_250 }],
  },
} as const

describe("ProjectEnvironment.Manifest", () => {
  test("round-trips a complete manifest", () => {
    expect(encode(decode(full))).toEqual(full)
  })

  test("omits absent optional fields", () => {
    expect(encode(decode(minimal))).toEqual(minimal)
  })

  test("rejects an unsupported schema version", () => {
    expect(() => decode({ ...minimal, schemaVersion: 2 })).toThrow()
    expect(() => decode({ isolation: minimal.isolation })).toThrow()
  })

  test("rejects an unknown isolation provider", () => {
    expect(() =>
      decode({ ...minimal, isolation: { ...minimal.isolation, provider: "docker" } }),
    ).toThrow()
  })

  test("rejects ports outside the valid range", () => {
    for (const ports of [[0], [65_536], [80.5]])
      expect(() => decode({ ...minimal, ports })).toThrow()
  })

  test("ignores unknown fields at the decode boundary", () => {
    expect(encode(decode({ ...minimal, unknown: true }))).toEqual(minimal)
  })

  test("exports the canonical namespace from the barrel", () => {
    expect(Environment).toBe(ProjectEnvironment)
  })
})
