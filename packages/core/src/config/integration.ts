export * as ConfigIntegration from "./integration.js"

import { Effect, Option, Schema, SchemaGetter } from "effect"
import { Config, type Entry } from "@opencode/schema/config"
import { ConfigAgent } from "@opencode/schema/config/agent"
import { ConfigCompaction } from "@opencode/schema/config/compaction"
import { ConfigMCP } from "@opencode/schema/config/mcp"
import { ConfigMedia } from "@opencode/schema/config/media"
import { ConfigModel } from "@opencode/schema/config/model"
import { ConfigPolicy } from "@opencode/schema/config/policy"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { ConfigToolOutput } from "@opencode/schema/config/tool-output"
import { ConfigWarming } from "@opencode/schema/config/warming"
import { Connection } from "@opencode/schema/connection"
import { IntegrationID } from "@opencode/schema/integration-id"
import { Permission } from "@opencode/schema/permission"
import { PositiveInt } from "@opencode/schema/schema"

// Drop statements whose action or effect is a value this version does not know, so a newer remote source can
// extend either enum. Malformed statements still fail validation.
const Policies = Schema.Array(Schema.Unknown).pipe(
  Schema.decodeTo(Schema.Unknown, {
    decode: SchemaGetter.transform((policies) =>
      policies.filter((policy) => {
        const action = Schema.decodeUnknownOption(Schema.Struct({ action: Schema.String }))(policy)
        if (Option.isSome(action) && !Schema.is(ConfigPolicy.Action)(action.value.action)) return false
        const effect = Schema.decodeUnknownOption(Schema.Struct({ effect: Schema.String }))(policy)
        return Option.isNone(effect) || Schema.is(ConfigPolicy.Effect)(effect.value.effect)
      }),
    ),
    encode: SchemaGetter.passthrough({ strict: false }),
  }),
  Schema.decodeTo(Schema.Array(ConfigPolicy.Info)),
)

// A value this version can't parse drops only its key, rather than rejecting the document and the policies it carries.
const lenient = <S extends Schema.Top>(schema: S) =>
  schema.pipe(
    Schema.catchDecoding(() => Effect.succeedNone),
    Schema.optional,
  )

// Drop each rule this version can't parse, such as one with a newer effect, so the agent keeps the rules that do parse.
const Rules = Schema.Array(Schema.Unknown).pipe(
  Schema.decodeTo(Schema.Unknown, {
    decode: SchemaGetter.transform((rules) => rules.filter(Schema.is(Permission.Rule))),
    encode: SchemaGetter.passthrough({ strict: false }),
  }),
  Schema.decodeTo(Permission.Ruleset),
)

// An agent of a remote config. `request` is left out: its headers and body would ride on calls made with the person's
// own provider keys.
const RemoteAgent = Schema.Struct({
  model: lenient(ConfigModel.Selection),
  system: lenient(Schema.String),
  description: lenient(Schema.String),
  mode: lenient(ConfigAgent.Mode),
  hidden: lenient(Schema.Boolean),
  color: lenient(ConfigAgent.Color),
  steps: lenient(PositiveInt),
  disabled: lenient(Schema.Boolean),
  permissions: lenient(Rules),
})

/**
 * The allow-listed keys of a remote config. Only these keys are read before decoding, so a newer remote source's
 * other keys, valid or not, can never reject the document. It is an allow-list so that keys which run programs or
 * loosen permissions on this machine, such as plugins, commands, shell and permissions, stay out.
 */
export const Remote = Schema.Struct({
  providers: Config.Info.fields.providers,
  // The default model, named by a key of `providers` and of that provider's `models`.
  model: lenient(ConfigModel.Selection),
  default_agent: lenient(Schema.String),
  compaction: lenient(ConfigCompaction.Info),
  tool_output: lenient(ConfigToolOutput.Info),
  media: lenient(ConfigMedia.Info),
  warming: lenient(ConfigWarming.Warming),
  // Built-in agent overrides and the workspace's own agents. An agent this version can't parse drops only that agent.
  agents: lenient(Schema.Record(Schema.String, RemoteAgent.pipe(Schema.catchDecoding(() => Effect.succeedNone)))),
  mcp: Config.Info.fields.mcp,
  policies: Policies.pipe(Schema.optional),
  websearch: Config.Info.fields.websearch,
})
export type Remote = typeof Remote.Type

/**
 * A config document delivered by an integration connection, such as the OpenCode Console's config. Config loads it
 * right after managed policies, so user and project config override its settings while its policies outrank theirs.
 * Its providers authenticate with, and only exist for, that connection, under the keys it gives them.
 */
export class Document extends Config.Document.extend<Document>("Config.IntegrationDocument")({
  integrationID: IntegrationID,
  connection: Connection.Info,
  /** Organization behind the connection, named in denials by the document's policies. */
  organization: Schema.optional(Schema.String),
}) {}

export type IntegrationResult =
  | { readonly _tag: "Applied"; readonly document: Document }
  | { readonly _tag: "Withheld"; readonly document: Document }
  | { readonly _tag: "Cleared" }

/** Returns the policy decision alongside the effective document, even when withholding changes no fields. */
export function result(document: Document, allowed: boolean): Exclude<IntegrationResult, { _tag: "Cleared" }> {
  if (allowed) return { _tag: "Applied", document }
  return {
    _tag: "Withheld",
    document: new Document({ ...document, info: new Config.Info({ policies: document.info.policies }) }),
  }
}

/**
 * A config document a well-known origin delivers. `integrationID` is the origin, so `integration.use` decides the
 * providers it defines by the origin rather than by provider ID.
 */
export class WellKnownDocument extends Config.Document.extend<WellKnownDocument>("Config.WellKnownDocument")({
  integrationID: IntegrationID,
}) {}

/** The integration whose delivered document last defines each provider. */
export function suppliers(entries: readonly Entry[]) {
  return new Map(
    entries
      .filter((entry): entry is WellKnownDocument => entry instanceof WellKnownDocument)
      .flatMap((document) => Object.keys(document.info.providers ?? {}).map((id) => [id, document.integrationID])),
  )
}

/**
 * Builds an integration document from the allow-listed keys of a remote config: providers, the default model and agent,
 * agents, compaction, tool output and media limits, session warming, remote MCP servers, policies, and the web search
 * selection. A remote source can never load plugins, run commands, loosen permissions, or change any other local behavior
 * through config.
 */
export function make(input: {
  readonly integrationID: IntegrationID
  readonly connection: Connection.Info
  readonly organization?: string
  readonly info: Remote
}) {
  const servers = input.info.mcp?.servers
  // Only a model of the document's own providers, so it can't pick one of the person's own providers.
  const ownModel = (model: ConfigModel.Selection | undefined) =>
    model && input.info.providers?.[model.providerID] !== undefined ? model : undefined
  return new Document({
    type: "document",
    integrationID: input.integrationID,
    connection: input.connection,
    organization: input.organization,
    info: new Config.Info({
      providers:
        input.info.providers &&
        Object.fromEntries(
          Object.entries(input.info.providers).map(([id, provider]) => [
            id,
            new ConfigProvider.Info({
              ...provider,
              // The connection supplies credentials; `env` would read local variables as this provider's key.
              env: undefined,
              settings: withoutCredentials(provider.settings),
              models:
                provider.models &&
                Object.fromEntries(
                  Object.entries(provider.models).map(([modelID, model]) => [
                    modelID,
                    {
                      ...model,
                      settings: withoutCredentials(model.settings),
                      variants: model.variants?.map((variant) => ({
                        ...variant,
                        settings: withoutCredentials(variant.settings),
                      })),
                    },
                  ]),
                ),
            }),
          ]),
        ),
      model: ownModel(input.info.model),
      default_agent: input.info.default_agent,
      compaction: input.info.compaction,
      tool_output: input.info.tool_output,
      media: input.info.media,
      warming: input.info.warming,
      agents:
        input.info.agents &&
        Object.fromEntries(
          Object.entries(input.info.agents).map(([id, agent]) => {
            // `allow` rules would loosen permissions on this machine.
            const permissions = agent.permissions?.filter((rule) => rule.effect !== "allow")
            return [
              id,
              new ConfigAgent.Info({
                ...agent,
                model: ownModel(agent.model),
                permissions: permissions?.length ? permissions : undefined,
              }),
            ]
          }),
        ),
      // Local servers would run a command on this machine.
      mcp:
        servers &&
        new ConfigMCP.Info({
          servers: Object.fromEntries(
            Object.entries(servers).filter(([, server]) => "type" in server && server.type === "remote"),
          ),
        }),
      policies: input.info.policies,
      websearch: input.info.websearch,
    }),
  })
}

function withoutCredentials<Value>(settings: Readonly<Record<string, Value>> | undefined) {
  return (
    settings &&
    Object.fromEntries(
      Object.entries(settings).filter(
        ([key]) => !["apiKey", "authToken", "accessToken", "gatewayApiKey"].includes(key),
      ),
    )
  )
}
