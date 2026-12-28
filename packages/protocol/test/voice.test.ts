import { expect, test } from "bun:test"
import { OpenApi } from "effect/http-api"
import { ClientApi } from "../src/client.js"

test("the OpenAPI document states the unit of a voice token's expiresAt", () => {
  const schema = OpenApi.fromApi(ClientApi).components.schemas.VoiceWebSocketTransport
  expect(schema).toMatchObject({
    properties: { expiresAt: { type: "number", description: "When the token expires, in Unix seconds." } },
  })
})
