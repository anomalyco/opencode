import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Form } from "@opencode/core/form"
import { Permission } from "@opencode/core/permission"
import { Session } from "@opencode/core/session"
import { Tool } from "@opencode/core/tool"
import { SecretTool } from "@opencode/core/tool/plugin/secret"
import { Credential } from "@opencode/schema/credential"
import { IntegrationID } from "@opencode/schema/integration-id"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

const sessionID = Session.ID.make("ses_secret_tool_test")
const integrationID = IntegrationID.make("acme")
const ref: Form.CredentialRef = {
  type: "credential",
  id: Credential.ID.create(),
  label: "Acme",
  integrationID,
}
let captured: Form.CreateInput | undefined
let cancelled = false
const assertions: Permission.AssertInput[] = []
const permission = permissionLayer({
  assert: (input) =>
    Effect.sync(() => assertions.push(input)),
})
const form = Layer.mock(Form.Service, {
  ask: (input: Form.CreateInput) =>
    Effect.sync(() => {
      captured = input
    }).pipe(
      Effect.as(
        (cancelled
          ? { status: "cancelled" }
          : { status: "answered", answer: { secret: ref } }) as Form.TerminalState,
      ),
    ),
})
const secretToolNode = makeLocationNode({
  name: "test/secret-tool-plugin",
  layer: Layer.effectDiscard(registerToolPlugin(SecretTool.Plugin)),
  deps: [Tool.node, Permission.node, Form.node],
})
const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Tool.node, secretToolNode]), [
    ...toolNodeReplacements(permission),
    Form.node.replace(form),
  ]),
)

describe("SecretTool", () => {
  it.effect("creates one secret form and returns only the credential reference", () =>
    Effect.gen(function* () {
      captured = undefined
      cancelled = false
      assertions.length = 0
      const registry = yield* Tool.Service
      const result = yield* executeTool(registry, {
        sessionID,
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: "call-secret",
          name: SecretTool.name,
          input: { integrationID, title: "API key", reason: "Needed for sync", label: "Acme key" },
        },
      })
      expect(result).toEqual({
        status: "completed",
        output: ref,
        content: [
          {
            type: "text",
            text: `The user saved the secret as credential "${ref.label}" (${ref.id}) for integration ${integrationID}. The secret value is not available to you; use the credential reference instead.`,
          },
        ],
        metadata: { credential: ref },
      })
      expect(captured).toEqual({
        sessionID,
        title: "API key",
        metadata: { kind: "request_secret", tool: { messageID: toolIdentity.messageID, id: "call-secret" } },
        fields: [
          {
            key: "secret",
            type: "secret",
            title: "API key",
            description: "Needed for sync",
            store: { integrationID, label: "Acme key" },
          },
        ],
      })
      expect(assertions).toMatchObject([{ sessionID, action: "question", resources: ["*"] }])
    }),
  )

  it.effect("reports cancellation without returning a credential", () =>
    Effect.gen(function* () {
      captured = undefined
      cancelled = true
      const registry = yield* Tool.Service
      const result = yield* executeTool(registry, {
        sessionID,
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: "call-secret-cancelled",
          name: SecretTool.name,
          input: { integrationID },
        },
      })
      expect(result).toMatchObject({
        status: "error",
        error: { type: "tool.execution", message: "The user cancelled the secret request" },
      })
      expect(JSON.stringify(result)).not.toContain("credential")
    }),
  )
})
