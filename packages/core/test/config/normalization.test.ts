import { describe, expect, test } from "bun:test"
import { Arbitrary, Duration, Effect, Schema } from "effect"
import { ConfigNormalize } from "@opencode/core/config/normalize"
import { Info } from "@opencode/schema/config"

const options = { errors: "all", onExcessProperty: "ignore" } as const

function normalized(input: unknown) {
  const result = ConfigNormalize.normalize(input)
  expect(result.type).toBe("normalized")
  if (result.type !== "normalized") throw new Error("expected normalized config")
  return result
}

function decoded(input: unknown) {
  return Schema.decodeUnknownSync(Info, options)(normalized(input).encoded)
}

// WHY (K02): the schema alone permits any PositiveInt warn triple and a custom mode
// without include, while decode() requires notice < strong < stop <= 100 and a
// non-empty include for custom. The round-trip property therefore generates only
// semantically valid skill settings (derived deterministically from the generated
// values) instead of feeding configurations the product must reject fail-loud.
function withValidSkillSettings(input: Record<string, unknown>) {
  const result = structuredClone(input)
  if (typeof result.compaction !== "object" || result.compaction === null || Array.isArray(result.compaction)) return result
  const compaction = result.compaction as Record<string, unknown>
  if (typeof compaction.skills !== "object" || compaction.skills === null || Array.isArray(compaction.skills)) return result
  const skills = compaction.skills as Record<string, unknown>
  if (skills.mode === "custom") {
    const custom = skills.custom
    const include =
      typeof custom === "object" && custom !== null && !Array.isArray(custom)
        ? (custom as Record<string, unknown>).include
        : undefined
    if (!Array.isArray(include) || include.length === 0 || !include.every((id) => typeof id === "string" && id.length > 0))
      skills.custom = { include: ["todo"] }
  }
  if (typeof skills.warn === "object" && skills.warn !== null && !Array.isArray(skills.warn)) {
    const warn = skills.warn as Record<string, unknown>
    const mapped = [warn.notice, warn.strong, warn.stop].map((value) =>
      typeof value === "number" && Number.isFinite(value) ? 1 + ((Math.abs(Math.trunc(value)) - 1) % 100) : 50,
    )
    const [first, second, third] = [...mapped].sort((a, b) => a - b)
    const notice = Math.min(Math.max(first, 1), 98)
    const strong = Math.min(Math.max(second, notice + 1), 99)
    const stop = Math.min(Math.max(third, strong + 1), 100)
    skills.warn = { notice, strong, stop }
  }
  return result
}

function withoutEmptyCompatibilityContainers(input: Record<string, unknown>) {
  const result = structuredClone(input)
  if (typeof result.mcp === "object" && result.mcp !== null && !Array.isArray(result.mcp)) {
    const mcp = result.mcp as Record<string, unknown>
    const originallyEmpty = !Object.keys(mcp).length
    for (const key of ["servers", "timeout"]) {
      if (
        typeof mcp[key] === "object" &&
        mcp[key] !== null &&
        !Array.isArray(mcp[key]) &&
        !Object.keys(mcp[key]).length
      )
        delete mcp[key]
    }
    if (!originallyEmpty && !Object.keys(mcp).length) delete result.mcp
  }
  if (typeof result.compaction === "object" && result.compaction !== null && !Array.isArray(result.compaction)) {
    const compaction = result.compaction as Record<string, unknown>
    const originallyEmpty = !Object.keys(compaction).length
    if (
      typeof compaction.keep === "object" &&
      compaction.keep !== null &&
      !Array.isArray(compaction.keep) &&
      !Object.keys(compaction.keep).length
    )
      delete compaction.keep
    if (!originallyEmpty && !Object.keys(compaction).length) delete result.compaction
  }
  // Deprecated experimental policies normalize into top-level policies.
  if (typeof result.experimental === "object" && result.experimental !== null && !Array.isArray(result.experimental)) {
    const experimental = result.experimental as Record<string, unknown>
    if (Array.isArray(experimental.policies)) {
      result.policies = [...experimental.policies, ...(Array.isArray(result.policies) ? result.policies : [])]
      delete experimental.policies
      if (!Object.keys(experimental).length) delete result.experimental
    }
  }
  return result
}

describe("ConfigNormalize", () => {
  test("accepts tool.use without losing statement order", () => {
    const policies = [
      { action: "tool.use", effect: "deny", resource: "shell:*" },
      { action: "tool.use", effect: "allow", resource: "shell:git *" },
      { action: "tool.use", effect: "deny", resource: "shell:git push *" },
    ] as const
    const result = normalized({ experimental: { policies } })
    expect(result.diagnostics).toEqual([])
    expect(Schema.decodeUnknownSync(Info)(result.encoded).policies).toEqual(policies)
  })

  test("drops unsupported policy actions without losing supported policies", () => {
    const supported = { action: "tool.use", effect: "deny", resource: "shell:*" } as const
    const result = normalized({
      experimental: {
        policies: [
          { action: "permission", effect: "allow", resource: "*" },
          supported,
          { action: "future.use", effect: "deny", resource: "*" },
        ],
      },
    })
    expect(Schema.decodeUnknownSync(Info)(result.encoded).policies).toEqual([supported])
    expect(result.diagnostics.map((diagnostic) => diagnostic.path)).toEqual([
      ["experimental", "policies", "0"],
      ["experimental", "policies", "2"],
    ])
  })

  test("rejects every non-object root with one root diagnostic", () => {
    for (const input of [null, [], "config", true, 1]) {
      expect(ConfigNormalize.normalize(input)).toEqual({
        type: "rejected",
        diagnostics: [
          {
            kind: "invalid",
            path: ["$"],
            message: "rejected configuration because its root is not an object",
          },
        ],
      })
    }
  })

  test("keeps unrelated native fields when a legacy field is present", () => {
    const result = decoded({ snapshot: false, agents: { reviewer: { system: "Use V2" } } })
    expect(result.snapshots).toBe(false)
    expect(result.agents?.reviewer?.system).toBe("Use V2")
  })

  test("canonicalizes transformed native values through decode then encode", () => {
    const result = normalized({ warming: { interval: "4 minutes", duration: "30 minutes" } })
    expect(result.encoded.warming).toEqual({ interval: "240000 millis", duration: "1800000 millis" })
    const info = Schema.decodeUnknownSync(Info)(result.encoded)
    if (typeof info.warming === "boolean" || info.warming === undefined) throw new Error("expected warming info")
    const interval = info.warming.interval
    expect(interval === "auto" ? interval : Duration.toMillis(interval ?? Duration.zero)).toBe(240_000)
    expect(Duration.toMillis(info.warming.duration ?? Duration.zero)).toBe(1_800_000)
  })

  test("preserves arbitrary JSON-round-tripped native configuration", () => {
    const result = Effect.runSync(
      Arbitrary.checkEffect(
        Arbitrary.schema(Info),
        (info) => {
          const source = withValidSkillSettings(JSON.parse(JSON.stringify(Schema.encodeSync(Info)(info))))
          const result = normalized(source)
          expect(Schema.decodeUnknownSync(Info)(result.encoded)).toEqual(
            Schema.decodeUnknownSync(Info)(withoutEmptyCompatibilityContainers(source)),
          )
          return true
        },
        { runs: 100 },
      ),
    )
    expect(Arbitrary.formatCheckFailure(result)).toBeUndefined()
  })

  test("merges named maps by entry and gives valid native entries precedence", () => {
    const result = normalized({
      reference: { legacy: { path: "../legacy" }, duplicate: { path: "../old" } },
      references: { native: { path: "../native" }, duplicate: { path: "../new" } },
      command: { legacy: { template: "legacy" }, duplicate: { template: "old" } },
      commands: { native: { template: "native" }, duplicate: { template: "new" } },
    })
    expect(result.encoded.references).toEqual({
      legacy: { path: "../legacy" },
      native: { path: "../native" },
      duplicate: { path: "../new" },
    })
    expect(result.encoded.commands).toEqual({
      legacy: { template: "legacy" },
      native: { template: "native" },
      duplicate: { template: "new" },
    })
    expect(result.diagnostics.filter((item) => item.kind === "conflict").map((item) => item.path)).toEqual([
      ["references", "duplicate"],
      ["commands", "duplicate"],
    ])
  })

  test("does not report canonical-equal duplicates as conflicts", () => {
    const result = normalized({
      snapshot: false,
      snapshots: false,
      reference: { docs: { path: "../docs" } },
      references: { docs: { path: "../docs" } },
      agent: { reviewer: { prompt: "same" } },
      agents: { reviewer: { system: "same" } },
      provider: { custom: { name: "same" } },
      providers: { custom: { name: "same" } },
      compaction: { preserve_recent_tokens: 1000, keep: { tokens: 1000 } },
    })
    expect(result.diagnostics.filter((item) => item.kind === "conflict")).toEqual([])
  })

  test("uses agent then mode then native agent precedence", () => {
    const result = normalized({
      agent: { reviewer: { prompt: "agent" }, agentOnly: { prompt: "agent-only" } },
      mode: { reviewer: { prompt: "mode" }, modeOnly: { prompt: "mode-only" } },
      agents: { reviewer: { system: "native" }, nativeOnly: { system: "native-only" } },
    })
    expect(result.encoded.agents).toEqual({
      reviewer: { system: "native" },
      agentOnly: { system: "agent-only" },
      modeOnly: { system: "mode-only", mode: "primary" },
      nativeOnly: { system: "native-only" },
    })
    expect(result.diagnostics.filter((item) => item.kind === "conflict").map((item) => item.path)).toEqual([
      ["agents", "reviewer"],
      ["agents", "reviewer"],
    ])
    expect(() => Schema.decodeUnknownSync(Info)(result.encoded)).not.toThrow()
  })

  test("renames legacy provider IDs in the top-level model", () => {
    expect(normalized({ model: "google-vertex-anthropic/claude#high" }).encoded.model).toEqual({
      providerID: "google-vertex",
      model: "claude",
      variant: "high",
    })
    expect(
      normalized({ model: { providerID: "azure-cognitive-services", model: "deployment" } }).encoded.model,
    ).toEqual({ providerID: "azure", model: "deployment" })
    expect(normalized({ model: "anthropic/claude" }).encoded.model).toEqual({
      providerID: "anthropic",
      model: "claude",
    })
  })

  test("keeps an inline variant in legacy model references", () => {
    const result = normalized({
      small_model: "anthropic/claude-haiku-4-5#low",
      agent: { reviewer: { model: "anthropic/claude#high", variant: "low" } },
      command: { review: { template: "review", model: "anthropic/claude#high" } },
    })
    expect(result.encoded.agents).toEqual({
      reviewer: { model: { providerID: "anthropic", model: "claude", variant: "high" } },
      title: { model: { providerID: "anthropic", model: "claude-haiku-4-5", variant: "low" } },
    })
    expect(result.encoded.commands).toEqual({
      review: { template: "review", model: { providerID: "anthropic", model: "claude", variant: "high" } },
    })
    expect(result.diagnostics).toEqual([])
  })

  test("migrates the legacy small model to the title agent", () => {
    const result = normalized({ small_model: "anthropic/claude-haiku-4-5" })
    expect(result.encoded.agents).toEqual({
      title: {
        model: { providerID: "anthropic", model: "claude-haiku-4-5" },
      },
    })
    expect(result.diagnostics).toEqual([])
  })

  test("merges the legacy small model with the title agent", () => {
    const result = normalized({
      small_model: "anthropic/claude-haiku-4-5",
      agent: { title: { prompt: "Custom title prompt" } },
    })
    expect(result.encoded.agents).toEqual({
      title: {
        model: { providerID: "anthropic", model: "claude-haiku-4-5" },
        system: "Custom title prompt",
      },
    })
    expect(result.diagnostics).toEqual([])
  })

  test("omits an invalid legacy small model without exposing its value", () => {
    const secret = "do-not-log-this-value"
    const result = normalized({ small_model: secret })
    expect(result.encoded.agents).toBeUndefined()
    expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([["unsupported", ["small_model"]]])
    expect(JSON.stringify(result.diagnostics)).not.toContain(secret)
  })

  test("recovers malformed named entries and retains a valid legacy collision", () => {
    const result = normalized({
      command: { fallback: { template: "legacy" } },
      commands: {
        fallback: { template: 1 },
        valid: { template: "native" },
        invalid: { template: false },
      },
      providers: {
        valid: { name: "Valid" },
        invalid: { env: [1] },
      },
    })
    expect(result.encoded.commands).toEqual({ fallback: { template: "legacy" }, valid: { template: "native" } })
    expect(result.encoded.providers).toEqual({ valid: { name: "Valid" } })
    expect(result.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["commands", "fallback"],
      ["commands", "invalid"],
      ["providers", "invalid"],
    ])
  })

  test("accepts partial model capabilities without reporting a diagnostic", () => {
    const result = normalized({
      providers: {
        demo: { name: "Demo", models: { demo: { name: "Demo", capabilities: { input: ["text"], output: ["text"] } } } },
      },
    })
    expect(result.diagnostics).toEqual([])
    expect(result.encoded.providers).toEqual({
      demo: { name: "Demo", models: { demo: { name: "Demo", capabilities: { input: ["text"], output: ["text"] } } } },
    })
  })

  test("uses a valid retired provider alias when the canonical legacy entry is malformed", () => {
    const result = normalized({
      provider: {
        "azure-cognitive-services": { models: { deployment: {} } },
        azure: { env: [1] },
      },
    })
    expect(result.encoded.providers).toHaveProperty("azure.models.deployment")
    expect(result.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toContainEqual([
      "provider",
      "azure",
    ])
  })

  test("preserves permission source order and appends native rules", () => {
    expect(
      normalized({
        tools: { bash: true, write: false },
        permission: { read: "allow", custom: { first: "deny", second: "ask" }, task: "allow" },
        permissions: [{ action: "native", resource: "*", effect: "deny" }],
      }).encoded.permissions,
    ).toEqual([
      { action: "shell", resource: "*", effect: "allow" },
      { action: "edit", resource: "*", effect: "deny" },
      { action: "read", resource: "*", effect: "allow" },
      { action: "custom", resource: "first", effect: "deny" },
      { action: "custom", resource: "second", effect: "ask" },
      { action: "subagent", resource: "*", effect: "allow" },
      { action: "native", resource: "*", effect: "deny" },
    ])
  })

  test("maps the media tools' old experimental names in native rules", () => {
    const rule = { action: "experimental_image_generate", resource: "*", effect: "deny" }
    const result = normalized({
      permissions: [rule],
      agents: { build: { permissions: [{ ...rule, action: "experimental_video_generate" }] } },
    }).encoded
    expect(result.permissions).toEqual([{ ...rule, action: "generate_image" }])
    expect(result.agents).toMatchObject({ build: { permissions: [{ ...rule, action: "generate_video" }] } })
  })

  test.each(["agent", "mode"])("preserves legacy %s permission source order", (key) => {
    const build = {
      tools: { write: false, read: true },
      permission: { "*": "allow", bash: "ask", custom: "deny", edit: "allow" },
    }
    // An agent's permission overrides its tools in place, like Object.assign.
    expect(normalized({ [key]: { build } }).encoded.agents).toMatchObject({
      build: {
        permissions: [
          { action: "edit", resource: "*", effect: "allow" },
          { action: "read", resource: "*", effect: "allow" },
          { action: "*", resource: "*", effect: "allow" },
          { action: "shell", resource: "*", effect: "ask" },
          { action: "custom", resource: "*", effect: "deny" },
        ],
      },
    })
  })

  test("redacts permission resource keys from invalid diagnostics", () => {
    const result = normalized({
      permission: { bash: { "curl -H Authorization:Bearer TOPSECRET *": "bogus" } },
    })
    expect(result.diagnostics).toEqual([
      {
        kind: "invalid",
        path: ["permission", "bash", "0"],
        message: "skipped malformed recognized value",
      },
    ])
    expect(JSON.stringify(result.diagnostics)).not.toContain("TOPSECRET")
  })

  test("recovers list items for skills, instructions, and permissions", () => {
    const result = normalized({
      skills: { paths: ["./skills", 1], urls: [false, "https://example.com/skills"] },
      instructions: ["one", 2, "three"],
      permissions: [
        { action: "read", resource: "*", effect: "allow" },
        { action: "read", resource: "*", effect: "invalid" },
      ],
    })
    expect(result.encoded.skills).toEqual(["./skills", "https://example.com/skills"])
    expect(result.encoded.instructions).toEqual(["one", "three"])
    expect(result.encoded.permissions).toEqual([{ action: "read", resource: "*", effect: "allow" }])
    expect(result.diagnostics.filter((item) => item.kind === "invalid")).toHaveLength(4)
  })

  test("omits malformed collection roots instead of synthesizing empty values", () => {
    const result = normalized({
      commands: [],
      providers: "invalid",
      references: false,
      agents: 1,
      permissions: {},
      instructions: {},
    })
    expect(result.encoded).toEqual({})
    expect(result.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["references"],
      ["commands"],
      ["agents"],
      ["providers"],
      ["permissions"],
      ["instructions"],
    ])
  })

  test("omits all-invalid formatter and LSP maps while preserving explicit empty maps", () => {
    const invalid = normalized({
      formatter: { prettier: { command: [1] } },
      lsp: { typescript: { command: [1] } },
    })
    expect(invalid.encoded).not.toHaveProperty("formatter")
    expect(invalid.encoded).not.toHaveProperty("lsp")
    expect(invalid.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["formatter", "prettier"],
      ["lsp", "typescript"],
    ])

    expect(normalized({ formatter: {}, lsp: {} }).encoded).toMatchObject({ formatter: {}, lsp: {} })
  })

  test("combines legacy and native MCP servers and merges timeout leaves", () => {
    const result = normalized({
      experimental: { mcp_timeout: 5000 },
      mcp: {
        legacy: { type: "local", command: ["legacy"] },
        duplicate: { type: "remote", url: "https://legacy.example.com" },
        servers: {
          native: { type: "local", command: ["native"] },
          duplicate: { type: "remote", url: "https://native.example.com" },
          invalid: { type: "local", command: [1] },
        },
        timeout: { startup: 1000, catalog: 6000 },
      },
    })
    expect(result.encoded.mcp).toEqual({
      timeout: { catalog: 6000, execution: 5000, startup: 1000 },
      servers: {
        legacy: { type: "local", command: ["legacy"], disabled: undefined, timeout: undefined },
        duplicate: { type: "remote", url: "https://native.example.com" },
        native: { type: "local", command: ["native"] },
      },
    })
    expect(
      result.diagnostics.some((item) => item.kind === "conflict" && item.path.join(".") === "mcp.servers.duplicate"),
    ).toBe(true)
    expect(
      result.diagnostics.some((item) => item.kind === "conflict" && item.path.join(".") === "mcp.timeout.catalog"),
    ).toBe(true)
    expect(
      result.diagnostics.some((item) => item.kind === "invalid" && item.path.join(".") === "mcp.servers.invalid"),
    ).toBe(true)
  })

  test.each([
    { type: "local", command: ["example"] },
    { type: "remote", url: "https://example.com/mcp" },
  ])("preserves codemode: false for legacy $type MCP servers", (server) => {
    const result = normalized({ mcp: { example: { ...server, codemode: false } } })
    expect(result.diagnostics).toEqual([])
    expect(Schema.decodeUnknownSync(Info)(result.encoded).mcp?.servers?.example?.codemode).toBe(false)
  })

  test.each([
    { type: "local", command: ["example"] },
    { type: "remote", url: "https://example.com/mcp" },
  ])("leaves codemode unset for legacy $type MCP servers when omitted", (server) => {
    const result = normalized({ mcp: { example: server } })
    expect(result.diagnostics).toEqual([])
    expect(Schema.decodeUnknownSync(Info)(result.encoded).mcp?.servers?.example?.codemode).toBeUndefined()
  })

  test.each([
    { type: "local", command: ["example"] },
    { type: "remote", url: "https://example.com/mcp" },
  ])("preserves protocol for legacy $type MCP servers (#68432)", (server) => {
    const result = normalized({ mcp: { example: { ...server, protocol: "legacy" } } })
    expect(result.diagnostics).toEqual([])
    expect(Schema.decodeUnknownSync(Info)(result.encoded).mcp?.servers?.example?.protocol).toBe("legacy")
  })

  test("reads snake_case oauth keys on legacy remote MCP servers (#55335)", () => {
    const oauth = (value: Record<string, unknown>) =>
      Schema.decodeUnknownSync(Info)(
        normalized({ mcp: { example: { type: "remote", url: "https://example.com/mcp", oauth: value } } }).encoded,
      ).mcp?.servers?.example
    expect(
      oauth({
        client_id: "client",
        client_secret: "secret",
        callback_port: 19876,
        redirect_uri: "http://127.0.0.1/cb",
      }),
    ).toMatchObject({
      oauth: {
        client_id: "client",
        client_secret: "secret",
        callback_port: 19876,
        redirect_uri: "http://127.0.0.1/cb",
      },
    })
    expect(oauth({ clientId: "camel", client_id: "snake" })).toMatchObject({ oauth: { client_id: "camel" } })
  })

  test("expands numeric MCP timeouts to every phase", () => {
    const result = normalized({
      mcp: {
        timeout: 4000,
        servers: {
          local: { type: "local", command: ["local"], timeout: 6000 },
          remote: { type: "remote", url: "https://remote.example.com", timeout: 8000 },
          structured: { type: "local", command: ["structured"], timeout: { catalog: 9000 } },
          invalid: { type: "local", command: ["invalid"], timeout: -1 },
        },
      },
    })
    expect(result.encoded.mcp).toEqual({
      timeout: { startup: 4000, catalog: 4000, execution: 4000 },
      servers: {
        local: { type: "local", command: ["local"], timeout: { startup: 6000, catalog: 6000, execution: 6000 } },
        remote: {
          type: "remote",
          url: "https://remote.example.com",
          timeout: { startup: 8000, catalog: 8000, execution: 8000 },
        },
        structured: { type: "local", command: ["structured"], timeout: { catalog: 9000 } },
      },
    })
    expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([
      ["invalid", ["mcp", "servers", "invalid"]],
    ])
  })

  test("uses raw MCP discriminators for reserved server names", () => {
    const result = normalized({
      mcp: {
        servers: { type: "local", command: ["reserved-servers"] },
        timeout: { type: "remote", url: "https://reserved.example.com" },
      },
    })
    expect((result.encoded.mcp as { servers: Record<string, unknown> }).servers).toEqual({
      servers: { type: "local", command: ["reserved-servers"], disabled: undefined, timeout: undefined },
      timeout: { type: "remote", url: "https://reserved.example.com", disabled: undefined, timeout: undefined },
    })

    const enabledOnly = normalized({ mcp: { servers: { enabled: true }, timeout: { enabled: false } } })
    expect(enabledOnly.encoded.mcp).toBeUndefined()
    expect(enabledOnly.diagnostics.map((item) => [item.kind, item.path])).toEqual([
      ["unsupported", ["mcp", "servers"]],
      ["unsupported", ["mcp", "timeout"]],
    ])
  })

  test("normalizes MCP timeout fields in schema order with per-leaf recovery", () => {
    const result = normalized({ mcp: { timeout: { execution: 3000, startup: "invalid", catalog: 2000 } } })

    expect(result.encoded.mcp).toEqual({ timeout: { catalog: 2000, execution: 3000 } })
    expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([
      ["invalid", ["mcp", "timeout", "startup"]],
    ])
    expect(normalized({ mcp: { timeout: {} } }).encoded.mcp).toBeUndefined()

    const unknown = normalized({ mcp: { timeout: { unknown: 1000 } } })
    expect(unknown.encoded.mcp).toBeUndefined()
    expect(unknown.diagnostics.map((item) => [item.kind, item.path])).toEqual([["invalid", ["mcp", "timeout"]]])
  })

  test("merges bounded compaction leaves and omits unsupported leaves", () => {
    const result = normalized({
      compaction: {
        auto: false,
        preserve_recent_tokens: 1000,
        keep: { tokens: 2000 },
        reserved: 3000,
        buffer: 4000,
        tail_turns: 2,
        prune: true,
      },
    })
    expect(result.encoded.compaction).toEqual({ auto: false, keep: { tokens: 2000 }, buffer: 4000 })
    expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([
      ["unsupported", ["compaction", "tail_turns"]],
      ["unsupported", ["compaction", "prune"]],
      ["conflict", ["compaction", "keep", "tokens"]],
      ["conflict", ["compaction", "buffer"]],
    ])

    expect(normalized({ compaction: { buffer: "12.5%" } }).encoded.compaction).toEqual({ buffer: "12.5%" })
    for (const buffer of ["0%", "100%", "150%"]) {
      const result = normalized({ compaction: { buffer } })
      expect(result.encoded.compaction).toBeUndefined()
      expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([["invalid", ["compaction", "buffer"]]])
    }
  })

  // WHY (pQp): the classes are user configuration, so one malformed entry must fail loudly instead
  // of silently narrowing the automatic trigger.
  test("decodes context-size classes for compaction and rejects a malformed class", () => {
    expect(
      normalized({
        compaction: { thresholds: [{ context: 250_000, percent: "80%" }, { context: 500_000, percent: "50%" }] },
      }).encoded.compaction,
    ).toEqual({ thresholds: [{ context: 250_000, percent: "80%" }, { context: 500_000, percent: "50%" }] })

    // WHY: a class without a usable context or share would silently widen the trigger; the whole
    // field fails with its path instead of keeping a partial rule list.
    for (const thresholds of [[{ context: 0, percent: "80%" }], [{ context: 250_000, percent: "100%" }], [{}]]) {
      const result = normalized({ compaction: { thresholds } })
      expect(result.encoded.compaction).toBeUndefined()
      expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([
        ["invalid", ["compaction", "thresholds"]],
      ])
    }
  })

  test("distinguishes empty, mixed, and wholly malformed enabled provider lists", () => {
    expect(normalized({ enabled_providers: [] }).encoded.policies).toEqual([
      { action: "provider.use", resource: "*", effect: "deny" },
    ])
    expect(normalized({ enabled_providers: [1, "anthropic", false] }).encoded.policies).toEqual([
      { action: "provider.use", resource: "*", effect: "deny" },
      { action: "provider.use", resource: "anthropic", effect: "allow" },
    ])
    expect(normalized({ enabled_providers: [1, false] }).encoded.policies).toBeUndefined()
    expect(normalized({ enabled_providers: "anthropic" }).encoded.policies).toBeUndefined()
  })

  test("merges migrated, experimental, and native policies in order", () => {
    expect(
      normalized({
        enabled_providers: ["anthropic"],
        disabled_providers: ["openai"],
        policies: [{ action: "provider.use", resource: "native", effect: "deny" }],
        experimental: {
          portable_shell_scanner: true,
          todo: true,
          media_blob: true,
          part_rows: true,
          image_generate: { model: "openai/gpt-image-2" },
          subagent_depth: 0,
          location_idle_timeout: "2 hours",
          policies: [{ action: "provider.use", resource: "custom", effect: "allow" }],
        },
      }).encoded,
    ).toMatchObject({
      experimental: {
        portable_shell_scanner: true,
        todo: true,
        media_blob: true,
        part_rows: true,
        image_generate: { model: { providerID: "openai", model: "gpt-image-2" } },
        subagent_depth: 0,
        location_idle_timeout: "7200000 millis",
      },
      policies: [
        { action: "provider.use", resource: "*", effect: "deny" },
        { action: "provider.use", resource: "anthropic", effect: "allow" },
        { action: "provider.use", resource: "openai", effect: "deny" },
        { action: "provider.use", resource: "custom", effect: "allow" },
        { action: "provider.use", resource: "native", effect: "deny" },
      ],
    })
  })

  test("normalizes the image_generate setting", () => {
    for (const [value, expected] of [
      [true, true],
      [false, false],
      [{}, {}],
      [{ model: "openai/gpt-image-2#hd" }, { model: { providerID: "openai", model: "gpt-image-2", variant: "hd" } }],
    ] as const)
      expect(normalized({ experimental: { image_generate: value } }).encoded.experimental).toEqual({
        image_generate: expected,
      })
    for (const value of ["openai/gpt-image-2", 1, { model: "no-slash" }, { model: 1 }]) {
      const result = normalized({ experimental: { image_generate: value } })
      expect(result.encoded.experimental).toBeUndefined()
      expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([
        ["invalid", ["experimental", "image_generate"]],
      ])
    }
  })

  test("normalizes flag booleans and keeps automations at the top level", () => {
    const result = normalized({
      automations: false,
      experimental: {
        todo: true,
        media_blob: false,
        artifacts: "yes",
        full_codemode: true,
        automations: false,
        schedules: false,
      },
    })
    expect(result.encoded.automations).toBe(false)
    expect(result.encoded.experimental).toEqual({ todo: true, media_blob: false, full_codemode: true })
    expect(result.diagnostics.map((item) => [item.kind, item.path])).toEqual([
      ["removed", ["experimental", "automations"]],
      ["removed", ["experimental", "schedules"]],
      ["invalid", ["experimental", "artifacts"]],
    ])
    expect(normalized({ experimental: { automations: false, schedules: false } }).encoded).toEqual({})
  })

  test("accepts deprecated codemode_vm and ignores retired codemodeVm without diagnostics", () => {
    const result = normalized({ experimental: { codemode_vm: true, codemodeVm: false } })
    expect(result.encoded.experimental).toEqual({ codemode_vm: true })
    expect(result.diagnostics).toEqual([])
  })

  test("passes experimental.all_flags through as a boolean", () => {
    expect(normalized({ experimental: { all_flags: true } }).encoded.experimental).toEqual({ all_flags: true })
    expect(normalized({ experimental: { all_flags: false } }).encoded.experimental).toEqual({ all_flags: false })
    const invalid = normalized({ experimental: { all_flags: "yes" } })
    expect(invalid.encoded.experimental).toBeUndefined()
    expect(invalid.diagnostics.map((item) => [item.kind, item.path])).toEqual([
      ["invalid", ["experimental", "all_flags"]],
    ])
  })

  test("never emits experimental policies", () => {
    expect(
      normalized({ experimental: { policies: [{ action: "provider.use", resource: "*", effect: "deny" }] } }).encoded,
    ).toEqual({ policies: [{ action: "provider.use", resource: "*", effect: "deny" }] })
  })

  test("converts legacy prefixed integration.use statements from config and MDM files", () => {
    expect(
      normalized({
        policies: [
          { action: "integration.use", resource: "mcp:github", effect: "deny" },
          { action: "integration.use", resource: "*", effect: "deny" },
        ],
      }).encoded,
    ).toEqual({
      policies: [
        { action: "mcp.use", resource: "github", effect: "deny" },
        { action: "integration.use", resource: "*", effect: "deny" },
      ],
    })
  })

  test("reports unsupported legacy settings without including their values", () => {
    const secret = "do-not-log-this-value"
    const result = normalized({
      logLevel: "DEBUG",
      agent: { reviewer: { name: secret, prompt: "review" } },
      provider: {
        custom: {
          id: secret,
          whitelist: ["model"],
          models: {
            model: {
              release_date: secret,
              status: "active",
              interleaved: true,
            },
          },
        },
      },
      experimental: { openTelemetry: true },
    })
    expect(result.diagnostics.filter((item) => item.kind === "unsupported").map((item) => item.path)).toEqual([
      ["logLevel"],
      ["agent", "reviewer", "name"],
      ["provider", "custom", "id"],
      ["provider", "custom", "whitelist"],
      ["provider", "custom", "models", "model", "release_date"],
      ["provider", "custom", "models", "model", "status"],
      ["provider", "custom", "models", "model", "interleaved"],
      ["experimental", "openTelemetry"],
    ])
    expect(JSON.stringify(result.diagnostics)).not.toContain(secret)
  })

  test("diagnoses unsupported legacy model selections without dropping their entries", () => {
    const result = normalized({
      command: {
        invalidModel: { template: "one", model: "invalid" },
        invalidVariant: { template: "two", model: "anthropic/model", variant: "bad#variant" },
        missingModel: { template: "three", variant: "high" },
      },
      agent: { invalid: { prompt: "agent", model: "invalid", variant: "" } },
    })
    expect(Object.keys(result.encoded.commands as Record<string, unknown>)).toEqual([
      "invalidModel",
      "invalidVariant",
      "missingModel",
    ])
    expect(Object.keys(result.encoded.agents as Record<string, unknown>)).toEqual(["invalid"])
    expect(result.diagnostics.filter((item) => item.kind === "unsupported").map((item) => item.path)).toEqual([
      ["command", "invalidModel", "model"],
      ["command", "invalidVariant", "variant"],
      ["command", "missingModel", "variant"],
      ["agent", "invalid", "model"],
      ["agent", "invalid", "variant"],
    ])
  })

  test("migrates the legacy thinking block-binding opt-out into model compatibility", () => {
    const result = normalized({
      provider: {
        gateway: {
          models: {
            anthropic: { options: { thinking: { type: "adaptive", blockBinding: false }, effort: "high" } },
            bedrock: { options: { reasoningConfig: { blockBinding: false } } },
            both: {
              options: {
                thinking: { type: "adaptive", blockBinding: false },
                reasoningConfig: { type: "adaptive", blockBinding: false },
              },
            },
            untouched: { options: { thinking: { type: "adaptive" } } },
          },
        },
      },
    })
    expect(result.encoded.providers).toMatchObject({
      gateway: {
        models: {
          anthropic: {
            compatibility: { supportsThinkingBlockBinding: false },
            settings: { thinking: { type: "adaptive" }, effort: "high" },
          },
          bedrock: { compatibility: { supportsThinkingBlockBinding: false }, settings: {} },
          both: {
            compatibility: { supportsThinkingBlockBinding: false },
            settings: { thinking: { type: "adaptive" }, reasoningConfig: { type: "adaptive" } },
          },
          untouched: { settings: { thinking: { type: "adaptive" } } },
        },
      },
    })
    expect(result.encoded.providers).not.toHaveProperty(["gateway", "models", "bedrock", "settings", "reasoningConfig"])
    expect(result.encoded.providers).not.toHaveProperty([
      "gateway",
      "models",
      "both",
      "settings",
      "thinking",
      "blockBinding",
    ])
    expect(result.encoded.providers).not.toHaveProperty([
      "gateway",
      "models",
      "both",
      "settings",
      "reasoningConfig",
      "blockBinding",
    ])
    expect(result.encoded.providers).not.toHaveProperty(["gateway", "models", "untouched", "compatibility"])
  })

  test("migrates the legacy setCacheKey provider option into provider compatibility", () => {
    const result = normalized({
      provider: {
        proxy: { npm: "@ai-sdk/openai-compatible", options: { baseURL: "https://proxy.test/v1", setCacheKey: true } },
        openai: { options: { setCacheKey: false } },
        untouched: { options: { baseURL: "https://untouched.test/v1" } },
      },
    })
    expect(result.encoded.providers).toMatchObject({
      proxy: { compatibility: { supportsPromptCacheKey: true }, settings: { baseURL: "https://proxy.test/v1" } },
      openai: { compatibility: { supportsPromptCacheKey: false } },
    })
    expect(result.encoded.providers).not.toHaveProperty(["proxy", "settings", "setCacheKey"])
    expect(result.encoded.providers).not.toHaveProperty(["openai", "settings", "setCacheKey"])
    expect(result.encoded.providers).not.toHaveProperty(["untouched", "compatibility"])
  })

  test("drops V1 Copilot enterpriseUrl and variant disabled flags, which aren't provider options", () => {
    const result = normalized({
      provider: {
        "github-copilot": {
          options: { enterpriseUrl: "github.example.com" },
          models: {
            "gpt-5": { variants: { high: { disabled: true }, low: { disabled: false, reasoningEffort: "low" } } },
          },
        },
      },
    })
    expect(result.encoded.providers).toMatchObject({
      "github-copilot": {
        settings: {},
        models: {
          "gpt-5": {
            variants: [
              { id: "high", settings: {} },
              { id: "low", settings: { reasoningEffort: "low" } },
            ],
          },
        },
      },
    })
    expect(result.encoded.providers).not.toHaveProperty(["github-copilot", "settings", "enterpriseUrl"])
    expect(JSON.stringify(result.encoded.providers)).not.toContain("disabled")
  })

  test("invalid legacy provider overlays skip only that provider", () => {
    const result = normalized({
      provider: {
        headers: { options: { headers: { valid: "yes", invalid: 1 } } },
        body: { options: { body: "not-an-object" } },
        valid: { options: { headers: { valid: "yes" }, body: { trace: true } } },
      },
    })
    expect(result.encoded.providers).toEqual({
      valid: { settings: {}, headers: { valid: "yes" }, body: { trace: true } },
    })
    expect(result.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["provider", "headers", "options", "headers"],
      ["provider", "body", "options", "body"],
    ])
  })

  test("preserves explicit false, zero, empty list, and empty map presence", () => {
    const result = normalized({
      snapshot: false,
      autoshare: false,
      references: {},
      commands: {},
      agents: {},
      providers: {},
      instructions: [],
      experimental: { subagent_depth: 0, location_idle_timeout: false },
    })
    expect(result.encoded).toMatchObject({
      snapshots: false,
      references: {},
      commands: {},
      agents: {},
      providers: {},
      instructions: [],
      experimental: { subagent_depth: 0, location_idle_timeout: false },
    })
    expect(result.encoded.share).toBeUndefined()
  })

  // Why: config decoding must keep valid skill adherence
  // settings end-to-end and fail loudly with a field path on malformed values.
  test("decodes compaction.skills and reports malformed values with a field path", () => {
    const valid = normalized({
      compaction: {
        skills: {
          mode: "custom",
          custom: { include: ["todo"] },
          warn: { notice: 10, strong: 25, stop: 50 },
        },
      },
    })
    expect(valid.diagnostics).toEqual([])
    expect(decoded({ compaction: valid.encoded.compaction }).compaction?.skills).toMatchObject({
      mode: "custom",
      custom: { include: ["todo"] },
      warn: { notice: 10, strong: 25, stop: 50 },
    })

    const badMode = normalized({ compaction: { skills: { mode: "unknown" } } })
    expect(badMode.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["compaction", "skills"],
    ])
    const badWarn = normalized({
      compaction: { skills: { mode: "big", warn: { notice: 30, strong: 25, stop: 50 } } },
    })
    expect(badWarn.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["compaction", "skills", "warn"],
    ])

    // WHY (K02): fixed counterexample from the property failure. The complete skills
    // field is discarded fail-loud, while an independent valid thresholds field stays.
    const thresholds = [{ context: 300000, percent: "80%" }]
    const counterexample = normalized({
      compaction: { thresholds, skills: { mode: "big", warn: { notice: 79, strong: 82, stop: 6 } } },
    })
    expect(counterexample.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["compaction", "skills", "warn"],
    ])
    // WHY: `encoded` is schemaless normalized output; narrow the compaction slice once here.
    const compactionOf = (value: unknown) =>
      value as { readonly skills?: unknown; readonly thresholds?: unknown } | undefined
    expect(compactionOf(counterexample.encoded.compaction)?.skills).toBeUndefined()
    expect(compactionOf(counterexample.encoded.compaction)?.thresholds).toEqual(thresholds)

    for (const warn of [
      { notice: 25, strong: 25, stop: 50 },
      { notice: 10, strong: 50, stop: 50 },
      { notice: 10, strong: 25, stop: 101 },
    ]) {
      const invalid = normalized({ compaction: { skills: { mode: "big", warn } } })
      expect(invalid.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
        ["compaction", "skills", "warn"],
      ])
      expect(compactionOf(invalid.encoded.compaction)?.skills).toBeUndefined()
    }

    const missingInclude = normalized({ compaction: { skills: { mode: "custom" } } })
    expect(missingInclude.diagnostics.filter((item) => item.kind === "invalid").map((item) => item.path)).toEqual([
      ["compaction", "skills", "custom", "include"],
    ])
    expect(compactionOf(missingInclude.encoded.compaction)?.skills).toBeUndefined()
  })
})
