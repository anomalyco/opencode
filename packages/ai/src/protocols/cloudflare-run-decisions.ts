import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { SystemOne } from "./system-one.js"

const ID = "cloudflare-run-decisions"
const NAME = "Cloudflare Run"

// Workers AI models answer with the System One response; third-party models such as TypeSafe Jev wrap it in a
// completed run record.
const Envelope = Schema.Struct({
  result: Schema.Union([
    SystemOne.Response,
    Schema.Struct({ state: Schema.Literal("Completed"), result: SystemOne.Response }),
  ]),
})

const route = MediaProtocol.identity({ id: ID, name: NAME, provider: "cloudflare-workers-ai" })
const decodeEnvelope = route.decodeJson(Envelope)

/** Posts `{ model, input }` to Cloudflare's `/ai/run` with the System One body as `input`; media defaults to Clef's top-level lists. */
export const protocol: Api.Decision["protocol"] = {
  ...MediaProtocol.inline(route, {
    body: {
      from: (request) =>
        SystemOne.encodeBody(request, "root").pipe(
          Effect.map((input) => MediaProtocol.json({ model: request.model.id, input })),
        ),
    },
    response: {
      decode: (response, context) =>
        decodeEnvelope(response).pipe(
          Effect.flatMap((output) =>
            SystemOne.toResponse(
              "answers" in output.value.result ? output.value.result : output.value.result.result,
              context.request,
              MediaProtocol.metadataKey(context.request.model),
              output.invalid,
            ),
          ),
        ),
    },
  }),
  inlineMedia: true,
}

/** The API any host of this format binds with its own base URL and auth. */
export const api = Api.http({
  name: "cloudflare-run-decisions",
  kind: "decision",
  protocol,
  path: "",
})

export const CloudflareRunDecisions = { protocol, api } as const
