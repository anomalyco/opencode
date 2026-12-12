import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { AbsolutePath } from "@opencode/core/schema"
import { Voice } from "@opencode/core/voice"
import { InvalidRequestError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { HttpServerRequest } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { locationErrors } from "../location"

function voiceLocation(request: HttpServerRequest.HttpServerRequest, fallback: string) {
  const query = new URL(request.url, "http://localhost").searchParams
  const header = request.headers["x-opencode-directory"]
  const raw = query.get("location[directory]") || header
  if (!raw) return Location.Ref.make({ directory: AbsolutePath.make(fallback) })
  let directory = raw
  if (raw === header) {
    try {
      directory = decodeURIComponent(raw)
    } catch {
      directory = raw
    }
  }
  return Location.Ref.make({ directory: AbsolutePath.make(directory) })
}

export const VoiceHandler = HttpApiBuilder.group(Api, "server.voice", (handlers) =>
  Effect.gen(function* () {
    const global = yield* Global.Service
    const locations = yield* LocationServiceMap.Service
    const withVoice = <A, E>(run: (voice: Voice.Interface) => Effect.Effect<A, E>) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest
        const services = locations.get(voiceLocation(request, global.config))
        return yield* Voice.Service.use(run).pipe(Effect.provide(services))
      }).pipe(locationErrors)
    return handlers
      .handle(
        "voice.models",
        Effect.fn("server.voice.models")(function* () {
          return { data: yield* withVoice((voice) => voice.models()) }
        }),
      )
      .handle(
        "voice.session",
        Effect.fn("server.voice.session")(function* (request) {
          const transport = yield* withVoice((voice) =>
            voice
              .session(request.payload)
              .pipe(
                Effect.mapError((error) =>
                  error._tag === "Voice.InvalidRequestError"
                    ? new InvalidRequestError({ message: error.message })
                    : new ServiceUnavailableError({ message: error.message, service: error.service }),
                ),
              ),
          )
          return { data: { transport } }
        }),
      )
  }),
)
