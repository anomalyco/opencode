export * as Instructions from "./index.js"

import { createHash } from "crypto"
import { Instruction } from "@opencode/schema/instruction"
import { Data, Effect, Option, Schema } from "effect"
import { canonicalJson } from "../util/canonical-json.js"

export const Key = Instruction.Key
export type Key = Instruction.Key
export const Hash = Instruction.Hash
export type Hash = Instruction.Hash
export const Values = Instruction.Values
export type Values = Instruction.Values
export const Delta = Instruction.Delta
export type Delta = Instruction.Delta

type NonValue = Data.TaggedEnum<{ Unavailable: {}; Removed: {} }>
const NonValue = Data.taggedEnum<NonValue>()

/** The read failed temporarily; the stored value stands. */
export const unavailable = NonValue.Unavailable()
export type Unavailable = typeof unavailable

/** An observed absence: the source exists but its value is gone. */
export const removed = NonValue.Removed()
export type Removed = typeof removed

/**
 * One composable instruction source over canonical JSON — the same
 * representation that is hashed, stored, and replayed. `make` builds one from
 * a typed definition; renderers returning `undefined` skip (undecodable or
 * unrenderable historical values).
 */
export interface Source {
  readonly key: Key
  readonly read: Effect.Effect<Schema.Json | Unavailable | Removed>
  readonly initial: (value: Schema.Json) => string | undefined
  readonly changed: (previous: Schema.Json, current: Schema.Json) => string | undefined
  readonly removed: (previous: Schema.Json) => string | undefined
  /** A change this source has nothing to say about still advances the stored value. */
  readonly advanceUntold: boolean
}

export declare namespace Source {
  /** The typed definition supplied when constructing a source. */
  export interface Definition<A> {
    readonly key: Key
    readonly codec: Schema.Codec<A, Schema.Json>
    readonly read: Effect.Effect<A | Unavailable | Removed>
    readonly render: {
      readonly initial: (current: A) => string
      readonly changed: (previous: A, current: A) => string | undefined
      readonly removed?: (previous: A) => string | undefined
    }
    /**
     * Set when the source's silent changes change nothing the model needs, such as a reordering, so the stored value
     * (and the baseline after a compaction) follows them. Otherwise only what the model was told advances.
     */
    readonly advanceUntold?: boolean
  }
}

/** Ordered sources; identical values render identical bytes. */
export type List = ReadonlyArray<Source>

export type ReadResult = ReadonlyArray<{
  readonly key: Key
  readonly value: Schema.Json | Unavailable | Removed
}>

export interface Admission {
  readonly delta: Delta
  readonly blobs: Readonly<Record<string, Schema.Json>>
}

export class InitializationBlocked extends Schema.TaggedError<InitializationBlocked>()(
  "Instructions.InitializationBlocked",
  { keys: Schema.Array(Key) },
) {
  override get message() {
    return `Instruction initialization blocked by unavailable sources: ${this.keys.join(", ")}`
  }
}

export class DuplicateKeyError extends Schema.TaggedError<DuplicateKeyError>()("Instructions.DuplicateKeyError", {
  key: Key,
}) {
  override get message() {
    return `Duplicate instruction key: ${this.key}`
  }
}

export const empty: List = []

/** Closes a typed definition into one `Source`, so differently typed sources compose. */
export function make<A>(source: Source.Definition<A>): List {
  const decode = Schema.decodeUnknownOption(source.codec)
  const encode = Schema.encodeSync(source.codec)
  const initial = (value: A) => requireText(source.key, "initial", source.render.initial(value))
  const decodeValue = (value: Schema.Json) => Option.getOrUndefined(decode(value))
  return [
    {
      key: source.key,
      advanceUntold: source.advanceUntold === true,
      read: source.read.pipe(
        Effect.map((value) => {
          if (isUnavailable(value)) return unavailable
          if (isRemoved(value)) return removed
          return encode(value)
        }),
      ),
      initial: (value) => {
        const decoded = decodeValue(value)
        return decoded === undefined ? undefined : initial(decoded)
      },
      changed: (previous, current) => {
        const before = decodeValue(previous)
        const after = decodeValue(current)
        if (after === undefined) return undefined
        if (before === undefined) return initial(after)
        const text = source.render.changed(before, after)
        return text === undefined ? undefined : requireText(source.key, "changed", text)
      },
      removed: (previous) => {
        const decoded = decodeValue(previous)
        if (decoded === undefined || source.render.removed === undefined) return undefined
        const text = source.render.removed(decoded)
        return text === undefined ? undefined : requireText(source.key, "removed", text)
      },
    },
  ]
}

export function combine(values: ReadonlyArray<List>): List {
  const sources = values.flat()
  const keys = new Set<Key>()
  for (const source of sources) {
    if (keys.has(source.key)) throw new DuplicateKeyError({ key: source.key })
    keys.add(source.key)
  }
  return sources
}

export function read(value: List): Effect.Effect<ReadResult> {
  return Effect.forEach(
    value,
    (source) => source.read.pipe(Effect.map((observed) => ({ key: source.key, value: observed }))),
    { concurrency: "unbounded" },
  )
}

export function diff(observed: ReadResult, previous?: Values): Effect.Effect<Admission, InitializationBlocked> {
  const blocked = previous ? [] : observed.flatMap((entry) => (isUnavailable(entry.value) ? [entry.key] : []))
  if (blocked.length > 0) return Effect.fail(new InitializationBlocked({ keys: blocked }))
  const delta: Record<string, Hash | Instruction.Removed> = {}
  const blobs: Record<string, Schema.Json> = {}
  for (const entry of observed) {
    if (isUnavailable(entry.value)) continue
    if (isRemoved(entry.value)) {
      if (previous && Object.hasOwn(previous, entry.key)) delta[entry.key] = Instruction.removed
      continue
    }
    const next = hash(entry.value)
    if (previous?.[entry.key] === next) continue
    delta[entry.key] = next
    blobs[next] = entry.value
  }
  return Effect.succeed({ delta, blobs })
}

/** One source's rendered text, keyed so consumers can tell the sources apart. */
export interface Rendered {
  readonly key: Key
  readonly text: string
}

export function renderInitial(value: List, values: Readonly<Record<string, Schema.Json>>): ReadonlyArray<Rendered> {
  return value.flatMap((source) => {
    if (!Object.hasOwn(values, source.key)) return []
    const text = source.initial(values[source.key])
    return text === undefined ? [] : [{ key: source.key, text }]
  })
}

/** The text models see for rendered sources. */
export function join(rendered: ReadonlyArray<Rendered>) {
  return render(rendered.map((part) => part.text))
}

/** Each changed source's update text; a source with nothing to say is left out. */
export function renderUpdate(
  value: List,
  previous: Readonly<Record<string, Schema.Json>>,
  delta: Readonly<Record<string, Option.Option<Schema.Json>>>,
): ReadonlyArray<Rendered> {
  return value.flatMap((source) => {
    if (!Object.hasOwn(delta, source.key)) return []
    const current = delta[source.key]
    const text = Option.isNone(current)
      ? Object.hasOwn(previous, source.key)
        ? source.removed(previous[source.key])
        : undefined
      : Object.hasOwn(previous, source.key)
        ? source.changed(previous[source.key], current.value)
        : source.initial(current.value)
    return text === undefined ? [] : [{ key: source.key, text }]
  })
}

export function hash(value: Schema.Json) {
  return Hash.make(createHash("sha256").update(canonicalJson(value)).digest("hex"))
}

export function applyHashDelta(values: Values, delta: Delta): Values {
  const result: Record<string, Hash> = { ...values }
  for (const [key, value] of Object.entries(delta)) {
    if (value === Instruction.removed) delete result[key]
    else result[key] = value
  }
  return result
}

export function diffByKey<A>(
  previous: ReadonlyArray<A>,
  current: ReadonlyArray<A>,
  key: (value: A) => string,
  changed: (previous: A, current: A) => boolean,
): {
  readonly added: ReadonlyArray<A>
  readonly removed: ReadonlyArray<A>
  readonly changed: ReadonlyArray<{ readonly previous: A; readonly current: A }>
} {
  const currentKeys = new Set(current.map(key))
  const previousByKey = new Map(previous.map((value) => [key(value), value] as const))
  return {
    added: current.filter((value) => !previousByKey.has(key(value))),
    removed: previous.filter((value) => !currentKeys.has(key(value))),
    changed: current.flatMap((value) => {
      const before = previousByKey.get(key(value))
      return before === undefined || !changed(before, value) ? [] : [{ previous: before, current: value }]
    }),
  }
}

/**
 * Renders a keyed list update: added, changed, and removed entries as deltas,
 * or the full list restated when no entry differs.
 */
export function listUpdate<A>(input: {
  readonly key: (value: A) => string
  readonly changed: (previous: A, current: A) => boolean
  readonly entries: (values: ReadonlyArray<A>) => ReadonlyArray<string>
  readonly render: (values: ReadonlyArray<A>) => string
  readonly text: {
    readonly replaced: string
    readonly added: string
    readonly changed: string
    readonly removed: (keys: string) => string
  }
}) {
  return (previous: ReadonlyArray<A>, current: ReadonlyArray<A>) => {
    const diff = diffByKey(previous, current, input.key, input.changed)
    if (diff.added.length === 0 && diff.changed.length === 0 && diff.removed.length === 0)
      return [input.text.replaced, input.render(current)].join("\n")
    return [
      ...(diff.added.length === 0 ? [] : [input.text.added, ...input.entries(diff.added)]),
      ...(diff.changed.length === 0
        ? []
        : [input.text.changed, ...input.entries(diff.changed.map((change) => change.current))]),
      ...(diff.removed.length === 0 ? [] : [input.text.removed(diff.removed.map(input.key).join(", "))]),
    ].join("\n")
  }
}

function render(parts: ReadonlyArray<string>) {
  return parts.join("\n\n")
}

// Reference-equality guards: `A` in a typed source may itself be JSON shaped
// like these singletons, so identity, never structure, discriminates.
function isUnavailable(value: unknown): value is Unavailable {
  return value === unavailable
}

function isRemoved(value: unknown): value is Removed {
  return value === removed
}

function requireText(key: Key, kind: string, text: string) {
  if (text.length === 0) throw new Error(`Instruction source ${key} rendered an empty ${kind}`)
  return text
}
