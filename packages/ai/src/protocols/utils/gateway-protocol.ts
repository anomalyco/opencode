import { Effect, Option, Schema } from "effect"
import { Protocol } from "../../route/protocol.js"
import { StreamEvent, mergeJsonRecords, type AIError, type TextRequest } from "../../schema/index.js"
import { JsonObject, lenient } from "../shared.js"

interface ParserState<Inner> {
  readonly inner: Inner
  readonly gateway?: Record<string, unknown>
}

const GatewayHolder = Schema.Struct({
  provider_metadata: lenient(
    Schema.Struct({
      gateway: lenient(JsonObject),
    }),
  ),
})

const GatewayEvent = Schema.Struct({
  ...GatewayHolder.fields,
  response: lenient(GatewayHolder),
  choices: lenient(
    Schema.Array(
      Schema.Struct({
        delta: lenient(GatewayHolder),
      }),
    ),
  ),
})
const decodeGatewayEvent = Schema.decodeUnknownOption(GatewayEvent)

function attachGatewayMetadata(
  events: ReadonlyArray<StreamEvent>,
  gateway: Record<string, unknown> | undefined,
): ReadonlyArray<StreamEvent> {
  if (!gateway || !events.some((event) => event.type === "finish")) return events
  return events.map((event) => (event.type === "finish" ? { ...event, native: { ...event.native, gateway } } : event))
}

export function gatewayProtocol<Body, Event, State>(
  protocol: Protocol<Body, string, Event, State>,
  input: {
    readonly id: string
    readonly prepare: (
      request: TextRequest,
    ) => Effect.Effect<{ readonly request: TextRequest; readonly body: Record<string, unknown> }, AIError>
    /** The `native` keys `prepare` reads. */
    readonly nativeKeys: ReadonlyArray<string>
  },
) {
  const initial = (request: TextRequest): ParserState<State> => ({
    inner: protocol.stream.initial(request),
  })
  const onHalt = protocol.stream.onHalt

  return Protocol.extend(protocol, {
    id: input.id,
    nativeKeys: input.nativeKeys,
    from: Effect.fnUntraced(function* (request: TextRequest, base) {
      const prepared = yield* input.prepare(request)
      const body = yield* base(prepared.request)
      return { ...body, ...prepared.body }
    }),
    stream: {
      event: protocol.stream.event,
      initial,
      step: Effect.fnUntraced(function* (state: ParserState<State>, event: Event) {
        const decoded = Option.getOrUndefined(decodeGatewayEvent(event))
        const gateway = decoded
          ? mergeJsonRecords(
              state.gateway,
              decoded.provider_metadata?.gateway,
              decoded.response?.provider_metadata?.gateway,
              ...(decoded.choices ?? []).map((choice) => choice.delta?.provider_metadata?.gateway),
            )
          : state.gateway
        const [inner, events] = yield* protocol.stream.step(state.inner, event)
        return [{ inner, gateway }, attachGatewayMetadata(events, gateway)] as const
      }),
      terminal: protocol.stream.terminal,
      onHalt: onHalt
        ? (state) => onHalt(state.inner).pipe(Effect.map((events) => attachGatewayMetadata(events, state.gateway)))
        : undefined,
    },
  })
}
