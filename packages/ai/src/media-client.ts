import { Effect, Stream } from "effect"
import {
  polling,
  resultEvents,
  wait,
  type AwaitOptions,
  type Job,
  type JobOptions,
  type Observation,
  type Status,
} from "./generation.js"
import type { Api } from "./api.js"
import { routeOf } from "./media-model.js"
import type { Model } from "./model.js"
import { isUnexecuted, retryEffect, retryStream, type RetryOptions } from "./retry.js"
import type { MediaRoute } from "./route/media.js"
import { AIError, type ProviderID } from "./schema/index.js"

/** A media request: its model's API runs it. */
export interface ModelRequest extends MediaRoute.MediaRequest {
  readonly model: Model<Api.MediaKind>
}

/** `start`, `status`, `result` and `cancel` fail with `Unsupported` on inline and stream routes. */
export interface Interface<Req extends ModelRequest, Event, Response> {
  readonly generate: (
    request: Req,
    options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
  ) => Effect.Effect<Response, AIError>
  readonly stream: (
    request: Req,
    options?: AwaitOptions & { readonly retry?: boolean | RetryOptions },
  ) => Stream.Stream<Event | Observation, AIError>
  readonly start: (request: Req, options?: { readonly retry?: boolean | RetryOptions }) => Effect.Effect<Job, AIError>
  readonly status: (model: Req["model"], id: string, options?: JobOptions) => Effect.Effect<Status, AIError>
  readonly result: (model: Req["model"], id: string, options?: JobOptions) => Effect.Effect<Response, AIError>
  readonly cancel: (model: Req["model"], id: string, options?: JobOptions) => Effect.Effect<void, AIError>
}

export interface Input<Event, Response> {
  readonly modality: string
  /** A completed response expanded into the streaming event shape. */
  readonly responseEvents: (response: Response) => ReadonlyArray<Event>
  /** A finished event stream folded into its response, for streamed APIs. */
  readonly collect: (events: ReadonlyArray<Event>) => Effect.Effect<Response, AIError>
}

/** `${modality}.${operation}` on a route that is not queued. */
export const notQueued = (
  modality: string,
  route: { readonly provider: ProviderID; readonly id: string },
  operation: string,
) =>
  new AIError({
    reason: new AIError.Unsupported({
      operation: `${modality}.${operation}`,
      provider: route.provider,
      route: route.id,
      message: `${route.provider}/${route.id} is not a queued route; use generate or stream`,
    }),
  })

/** One modality's operations over an executor, dispatching each request on its route's `kind`. */
export const operations = <Req extends ModelRequest, Event, Response>(
  execute: MediaRoute.Execute,
  input: Input<Event, Response>,
): Interface<Req, Event, Response> => {
  const routeFor = (model: Req["model"], apiKey?: Req["apiKey"]) =>
    routeOf<Req, Event, Response>(model, input.collect, apiKey)
  const start = (request: Req) => {
    const route = routeFor(request.model, request.apiKey)
    if (route.kind !== "queued") return Effect.fail(notQueued(input.modality, route, "start"))
    return route.start(request, execute)
  }
  const generation = `${/^[aeiou]/.test(input.modality) ? "an" : "a"} ${input.modality} generation`
  const attach = (model: Req["model"], id: string, operation: string, options: JobOptions | undefined) => {
    const route = routeFor(model, options?.apiKey)
    if (route.kind !== "queued") return Effect.fail(notQueued(input.modality, route, operation))
    return route.attach(model, id, execute)
  }
  return {
    generate: (request, options) => {
      const route = routeFor(request.model, request.apiKey)
      if (route.kind !== "queued") return retryEffect(route.generate(request, execute), options?.retry, isUnexecuted)
      return polling(options).pipe(
        Effect.flatMap((poll) =>
          retryEffect(route.start(request, execute), options?.retry, isUnexecuted).pipe(
            Effect.flatMap((started) => wait(started, poll)),
          ),
        ),
      )
    },
    stream: (request, options) => {
      const route = routeFor(request.model, request.apiKey)
      if (route.kind === "stream") return retryStream(route.stream(request, execute), options?.retry, isUnexecuted)
      if (route.kind === "queued")
        return Stream.unwrap(
          polling(options).pipe(
            Effect.flatMap((poll) =>
              retryEffect(route.start(request, execute), options?.retry, isUnexecuted).pipe(
                Effect.map((started) => resultEvents(started, input.responseEvents, poll)),
              ),
            ),
          ),
        )
      return Stream.fromIterableEffect(
        Effect.map(retryEffect(route.generate(request, execute), options?.retry, isUnexecuted), input.responseEvents),
      )
    },
    start: (request, options) =>
      retryEffect(start(request), options?.retry, isUnexecuted).pipe(Effect.map((started) => ({ id: started.id }))),
    status: (model, id, options) => attach(model, id, "status", options).pipe(Effect.flatMap((route) => route.status)),
    result: (model, id, options) => attach(model, id, "result", options).pipe(Effect.flatMap((route) => route.result)),
    cancel: (model, id, options) =>
      attach(model, id, "cancel", options).pipe(
        Effect.flatMap(
          (route) =>
            route.cancel ??
            Effect.fail(
              new AIError({
                reason: new AIError.Unsupported({
                  operation: `${input.modality}.cancel`,
                  provider: model.provider,
                  route: model.api.name,
                  message: `${model.provider}/${model.api.name} has no way to cancel ${generation}`,
                }),
              }),
            ),
        ),
      ),
  }
}

export * as MediaClient from "./media-client.js"
