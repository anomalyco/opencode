import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { Config } from "../src/config.js"
import { ConfigAgent } from "../src/config/agent.js"
import { ConfigFlag } from "../src/config/flag.js"
import { ConfigMCP } from "../src/config/mcp.js"
import { ConfigPolicy } from "../src/config/policy.js"
import { ConfigProvider } from "../src/config/provider.js"
import { Mcp } from "../src/mcp.js"
import { Provider } from "../src/provider.js"
import { AbsolutePath } from "../src/schema.js"
import { WebSearch } from "../src/websearch.js"

describe("Config.Entry", () => {
  test("round-trips tool.use and rejects unsupported action spellings", () => {
    const input = {
      experimental: {
        policies: [
          { action: "tool.use", resource: "shell:*", effect: "deny" },
          { action: "tool.use", resource: "shell:git *", effect: "allow" },
        ],
      },
    } as const
    const decoded = Schema.decodeUnknownSync(Config.Info)(input)
    expect(Schema.encodeSync(Config.Info)(decoded)).toEqual(input)
    for (const action of ["permission", "tool.execute"])
      expect(() =>
        Schema.decodeUnknownSync(Config.Info)({
          experimental: { policies: [{ action, resource: "*", effect: "deny" }] },
        }),
      ).toThrow()
  })

  test("round-trips websearch.use statements", () => {
    const input = {
      policies: [
        { action: "websearch.use", resource: "*", effect: "deny" },
        { action: "websearch.use", resource: "opencode", effect: "allow" },
      ],
    } as const
    expect(Schema.encodeSync(Config.Info)(Schema.decodeUnknownSync(Config.Info)(input))).toEqual(input)
  })

  test("normalizes legacy prefixed integration.use statements into mcp.use, skill.use and plugin.use", () => {
    const decode = Schema.decodeUnknownSync(Schema.Array(ConfigPolicy.Info))
    expect(
      decode([
        { action: "integration.use", resource: "mcp:*", effect: "deny" },
        { action: "integration.use", resource: "mcp:github", effect: "allow" },
        { action: "integration.use", resource: "skill:team:review", effect: "deny" },
        { action: "integration.use", resource: "plugin:@acme/plugin", effect: "deny" },
        { action: "integration.use", resource: "*", effect: "deny" },
        { action: "integration.use", resource: "opencode#org_01", effect: "allow" },
        { action: "integration.use", resource: "https://ai.acme.com", effect: "allow" },
        { action: "integration.use", resource: "constructor:x", effect: "allow" },
        { action: "integration.connect", resource: "mcp:x", effect: "allow" },
      ]),
    ).toEqual([
      { action: "mcp.use", resource: "*", effect: "deny" },
      { action: "mcp.use", resource: "github", effect: "allow" },
      { action: "skill.use", resource: "team:review", effect: "deny" },
      { action: "plugin.use", resource: "@acme/plugin", effect: "deny" },
      // A bare wildcard keeps its action, which now means every integration.
      { action: "integration.use", resource: "*", effect: "deny" },
      { action: "integration.use", resource: "opencode#org_01", effect: "allow" },
      { action: "integration.use", resource: "https://ai.acme.com", effect: "allow" },
      { action: "integration.use", resource: "constructor:x", effect: "allow" },
      { action: "integration.connect", resource: "mcp:x", effect: "allow" },
    ])
    // Config documents decode through the same schema, top-level and experimental alike.
    const config = Schema.decodeUnknownSync(Config.Info)({
      policies: [{ action: "integration.use", resource: "skill:deploy", effect: "deny" }],
      experimental: { policies: [{ action: "integration.use", resource: "plugin:local", effect: "deny" }] },
    })
    expect(config.policies).toEqual([{ action: "skill.use", resource: "deploy", effect: "deny" }])
    expect(config.experimental?.policies).toEqual([{ action: "plugin.use", resource: "local", effect: "deny" }])
  })

  test("accepts directory-only worktree config and omits it when absent", () => {
    const decode = Schema.decodeUnknownSync(Config.Info)
    const input = { worktree: { directory: "../worktrees" } }
    expect(Schema.encodeSync(Config.Info)(decode(input))).toEqual(input)
    expect(Schema.encodeSync(Config.Info)(new Config.Info({ worktree: undefined }))).not.toHaveProperty("worktree")
    expect(() => decode({ worktree: {} })).toThrow()
    expect(() => decode({ worktree: { directory: " " } })).toThrow()
    expect(() => decode({ worktree: { directory: false } })).toThrow()
  })
  test("round-trips canonical provider IDs without changing config keys", () => {
    const input = { providers: { "console-anthropic": { canonical: "anthropic" } } }
    const decoded = Schema.decodeUnknownSync(Config.Info)(input)
    expect(decoded.providers?.["console-anthropic"]?.canonical).toBe(Provider.ID.anthropic)
    expect(Schema.encodeSync(Config.Info)(decoded)).toEqual(input)
    expect(() => Schema.decodeUnknownSync(Config.Info)({ providers: { custom: { canonical: 1 } } })).toThrow()
  })

  test("round-trips disabled and numeric provider HTTP timeouts", () => {
    const input = {
      providers: { custom: { settings: { timeout: 900_000, headerTimeout: 600_000, chunkTimeout: false } } },
    } as const
    const decoded = Schema.decodeUnknownSync(Config.Info)(input)
    expect(Schema.encodeSync(Config.Info)(decoded)).toEqual(input)
    expect(Schema.decodeUnknownSync(Provider.Settings)(decoded.providers?.custom?.settings)).toMatchObject({
      timeout: 900_000,
      headerTimeout: 600_000,
      chunkTimeout: false,
    })
    expect(Schema.decodeUnknownSync(Provider.Settings)({ headerTimeout: false, chunkTimeout: 600_000 })).toMatchObject({
      headerTimeout: false,
      chunkTimeout: 600_000,
    })
  })

  test("accepts disabled, fixed, and random web search selection", () => {
    const decode = Schema.decodeUnknownSync(Config.Info)

    expect(decode({ websearch: false }).websearch).toBe(false)
    expect(decode({ websearch: { provider: "exa" } }).websearch).toEqual({ provider: WebSearch.ID.make("exa") })
    expect(decode({ websearch: { provider: "random" } }).websearch).toEqual({ provider: "random" })
  })

  test("round-trips every configuration entry type", () => {
    const entries = [
      new Config.Document({
        type: "document",
        path: AbsolutePath.make("/project/opencode.json"),
        info: new Config.Info({
          permissions: [
            { action: "shell", resource: "*", effect: "ask" },
            { action: "shell", resource: "git status", effect: "allow" },
          ],
        }),
      }),
      new Config.Document({ type: "document", info: new Config.Info({ shell: "/bin/zsh" }) }),
      new Config.Directory({ type: "directory", path: AbsolutePath.make("/project/.opencode") }),
    ]

    const encoded = Schema.encodeSync(Schema.Array(Config.Entry))(entries)
    const decoded = Schema.decodeUnknownSync(Schema.Array(Config.Entry))(encoded)

    expect(decoded).toEqual(entries)
    expect(decoded[0]).toBeInstanceOf(Config.Document)
    expect(decoded[1]).not.toHaveProperty("path")
    expect(decoded.map((entry) => entry.type)).toEqual(["document", "document", "directory"])
    expect(decoded[0]?.type === "document" ? decoded[0].info.permissions : undefined).toEqual([
      { action: "shell", resource: "*", effect: "ask" },
      { action: "shell", resource: "git status", effect: "allow" },
    ])
  })

  test("has a stable public identifier", () => {
    expect(Config.Entry.ast.annotations?.identifier).toBe("Config.Entry")
  })

  test("omits undefined optional properties while encoding", () => {
    const entry = new Config.Document({
      type: "document",
      path: undefined,
      info: new Config.Info({
        default_agent: undefined,
        agents: { reviewer: new ConfigAgent.Info({ description: undefined }) },
        mcp: new ConfigMCP.Info({
          timeout: undefined,
          servers: {
            docs: new Mcp.RemoteConfig({
              type: "remote",
              url: "https://example.com/mcp",
              headers: undefined,
              oauth: new Mcp.OAuthConfig({ client_id: undefined }),
            }),
          },
        }),
        providers: { custom: new ConfigProvider.Info({ canonical: undefined, headers: undefined }) },
      }),
    })
    const encoded = Schema.encodeSync(Config.Entry)(entry)
    if (encoded.type !== "document") throw new Error("Expected a config document")

    expect(encoded).not.toHaveProperty("path")
    expect(encoded.info).not.toHaveProperty("default_agent")
    expect(encoded.info.agents?.reviewer).not.toHaveProperty("description")
    expect(encoded.info.mcp).not.toHaveProperty("timeout")
    const docs = encoded.info.mcp?.servers?.docs
    if (docs?.type !== "remote" || docs.oauth === false) throw new Error("Expected a remote MCP server")
    expect(docs).not.toHaveProperty("headers")
    expect(docs.oauth).not.toHaveProperty("client_id")
    expect(encoded.info.providers?.custom).not.toHaveProperty("headers")
    expect(encoded.info.providers?.custom).not.toHaveProperty("canonical")
  })
})

test("wildcard switches are reserved flag names", () => {
  expect(ConfigFlag.registry).not.toHaveProperty("all_flags")
  expect(ConfigFlag.registry).not.toHaveProperty(ConfigFlag.wildcard)
})

describe("Config.Patch", () => {
  test("accepts agent model updates, clears, and omits undefined keys", () => {
    const decode = Schema.decodeUnknownSync(Config.Patch)
    const encode = Schema.encodeSync(Config.Patch)

    const short = decode({
      agents: {
        title: { model: "anthropic/claude-haiku-5-5" },
        explore: { model: "anthropic/claude-haiku-5-5#low" },
        general: { model: "openai/gpt-5#high" },
      },
    })
    expect(short.agents?.title?.model).toBe("anthropic/claude-haiku-5-5")
    expect(short.agents?.explore?.model).toBe("anthropic/claude-haiku-5-5#low")
    expect(short.agents?.general?.model).toBe("openai/gpt-5#high")
    expect(encode(short)).not.toHaveProperty("shell")

    const cleared = decode({ agents: { title: { model: null }, explore: { model: null } } })
    expect(cleared.agents?.title?.model).toBeNull()
    expect(cleared.agents?.explore?.model).toBeNull()
    expect(encode(cleared)).toEqual({ agents: { title: { model: null }, explore: { model: null } } })

    expect(() => decode({ agents: { title: { model: "not-a-model-ref" } } })).toThrow()
  })

  test("accepts agent subagent model and orchestrator updates and clears", () => {
    const decode = Schema.decodeUnknownSync(Config.Patch)
    const encode = Schema.encodeSync(Config.Patch)

    const set = decode({
      agents: { orchestrator: { experimental: { subagent_model: "opencode-go/deepseek-v4.1-flash#max" } } },
      experimental: { orchestrator: false },
    })
    expect(set.agents?.orchestrator?.experimental?.subagent_model).toBe("opencode-go/deepseek-v4.1-flash#max")
    expect(set.experimental?.orchestrator).toBe(false)
    expect(encode(set)).toEqual({
      agents: { orchestrator: { experimental: { subagent_model: "opencode-go/deepseek-v4.1-flash#max" } } },
      experimental: { orchestrator: false },
    })

    const cleared = decode({
      agents: { orchestrator: { experimental: { subagent_model: null } } },
      experimental: { orchestrator: null },
    })
    expect(cleared.agents?.orchestrator?.experimental?.subagent_model).toBeNull()
    expect(cleared.experimental?.orchestrator).toBeNull()
    expect(encode(cleared)).toEqual({
      agents: { orchestrator: { experimental: { subagent_model: null } } },
      experimental: { orchestrator: null },
    })

    expect(() => decode({ agents: { orchestrator: { experimental: { subagent_model: "bad" } } } })).toThrow()
    expect(() => decode({ experimental: { orchestrator: "yes" } })).toThrow()
  })

  test("accepts inherit as a subagent model in config and patches", () => {
    const info = Schema.decodeUnknownSync(Config.Info)({
      agents: { orchestrator: { experimental: { subagent_model: "inherit" } } },
    })
    expect(info.agents?.orchestrator?.experimental?.subagent_model).toBe("inherit")
    expect(Schema.encodeSync(Config.Info)(info)).toEqual({
      agents: { orchestrator: { experimental: { subagent_model: "inherit" } } },
    })

    const decodePatch = Schema.decodeUnknownSync(Config.Patch)
    const set = decodePatch({ agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } })
    expect(set.agents?.orchestrator?.experimental?.subagent_model).toBe("inherit")
    expect(Schema.encodeSync(Config.Patch)(set)).toEqual({
      agents: { orchestrator: { experimental: { subagent_model: "inherit" } } },
    })
    const clear = decodePatch({ agents: { orchestrator: { experimental: { subagent_model: null } } } })
    expect(clear.agents?.orchestrator?.experimental?.subagent_model).toBeNull()
  })
})
