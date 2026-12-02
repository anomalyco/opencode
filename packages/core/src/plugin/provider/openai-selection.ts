export * as OpenAISelection from "./openai-selection.js"

import { makeGlobalNode, makeLocationNode } from "@opencode/util/effect/app-node"
import { Cause, Context, Effect, Layer, Option, PubSub, Ref, Schema, Semaphore, Stream } from "effect"
import { isDeepStrictEqual } from "node:util"
import { Credential } from "../../credential.js"
import { Database } from "../../database/database.js"
import { Bus } from "../../bus.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { ManagedPolicy } from "../../managed-policy.js"
import { Provider } from "../../provider.js"

export interface Snapshot {
  readonly codex?: { readonly accountID?: string }
  readonly capped: boolean
  readonly sharing?: {
    readonly source: IntegrationConnection.Info
    readonly metadata?: { readonly clientID: string; readonly scopes?: readonly string[]; readonly email?: string }
  }
  readonly account?: string
}

const metadata = Schema.decodeUnknownOption(
  Schema.Struct({
    clientID: Schema.String,
    scopes: Schema.optional(Schema.Array(Schema.String)),
    email: Schema.optional(Schema.String),
  }),
)

const project = (selected: Credential.Info | undefined): Snapshot => {
  const value = selected?.value
  const account = value?.type === "oauth" ? value.metadata?.accountID : undefined
  const codex =
    value?.type === "oauth" && (value.methodID === "chatgpt-browser" || value.methodID === "chatgpt-headless")
      ? { accountID: typeof account === "string" ? account : undefined }
      : undefined
  const sharing =
    selected && value?.type === "oauth" && value.methodID === "chatgpt-token-sharing"
      ? {
          source: { type: "credential" as const, id: selected.id, label: selected.label, method: value.type },
          metadata: Option.getOrUndefined(metadata(value.metadata)),
        }
      : undefined
  return {
    codex,
    capped: !!codex || !!sharing,
    sharing,
    account: value ? ManagedPolicy.account(value) : undefined,
  }
}

export interface Interface {
  readonly current: () => Snapshot | undefined
  readonly refresh: Effect.Effect<void>
  readonly changes: Stream.Stream<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/OpenAISelection") {}

class Source extends Context.Service<
  Source,
  {
    readonly sample: Effect.Effect<void>
    readonly latest: Effect.Effect<Option.Option<Snapshot>>
    readonly changes: Stream.Stream<void>
  }
>()("@opencode/OpenAISelection/Source") {}

const source = makeGlobalNode({
  service: Source,
  deps: [Credential.node, Database.node, Bus.node],
  layer: Layer.effect(
    Source,
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const integrationID = Integration.ID.make("openai")
      const state = yield* Ref.make<Option.Option<Snapshot>>(Option.none())
      const changes = yield* PubSub.sliding<void>({ capacity: 1, replay: 1 })
      yield* Effect.addFinalizer(() => PubSub.shutdown(changes))
      const mutex = Semaphore.makeUnsafe(1)
      const sample = mutex.withPermit(
        Effect.gen(function* () {
          const selected = (yield* credentials.list(integrationID, { selectedOnly: true })).at(-1)
          const next = project(selected)
          const previous = yield* Ref.get(state)
          if (Option.isSome(previous) && isDeepStrictEqual(previous.value, next)) return
          yield* Effect.uninterruptible(
            Ref.set(state, Option.some(next)).pipe(Effect.andThen(PubSub.publish(changes, undefined))),
          )
        }).pipe(
          Effect.catchCause((cause) =>
            Cause.hasInterrupts(cause) ? Effect.interrupt : Effect.logWarning("OpenAI selection sampling failed"),
          ),
        ),
      )
      yield* bus.subscribe(Credential.Event.Switched).pipe(
        Stream.filter((event) => event.data.integrationID === integrationID),
        Stream.runForEach(() => sample),
        Effect.forkScoped({ startImmediately: true }),
      )
      if (credentials.valueChanges)
        yield* credentials.valueChanges.pipe(
          Stream.filter((id) => id === integrationID),
          Stream.runForEach(() => sample),
          Effect.forkScoped({ startImmediately: true }),
        )
      if (database.fileBacked)
        yield* Effect.sleep("2 seconds").pipe(Effect.andThen(sample), Effect.forever, Effect.forkScoped)
      return Source.of({ sample, latest: Ref.get(state), changes: Stream.fromPubSub(changes) })
    }),
  ),
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const shared = yield* Source
    const provider = yield* Provider.Service
    let current: Snapshot | undefined
    const mutex = Semaphore.makeUnsafe(1)
    let pending = false
    const apply = (next: Snapshot) =>
      provider
        .reload(() => {
          current = next
        })
        .pipe(
          Effect.as(true),
          Effect.catchCause((cause) =>
            Cause.hasInterrupts(cause)
              ? Effect.interrupt
              : Effect.logWarning("OpenAI selection notification failed").pipe(Effect.as(false)),
          ),
        )

    const update = mutex.withPermit(
      Effect.gen(function* () {
        const next = yield* shared.latest
        if (Option.isNone(next) || (!pending && isDeepStrictEqual(current, next.value))) return
        pending = true
        pending = !(yield* apply(next.value))
      }),
    )
    yield* shared.changes.pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          while (true) {
            yield* update
            if (!pending) return
            yield* Effect.sleep("2 seconds")
          }
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    return Service.of({
      refresh: shared.sample.pipe(Effect.andThen(update)),
      current: () => current,
      changes: shared.changes,
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [source, Provider.node] })
