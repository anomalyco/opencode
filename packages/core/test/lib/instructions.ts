import { Effect, Option, Schema } from "effect"
import { Instructions } from "@opencode/core/instructions/index"

export interface State {
  readonly values: Readonly<Record<string, Schema.Json>>
}

export const state = (values: Readonly<Record<string, Schema.Json>>): State => ({ values })

const hashes = (values: Readonly<Record<string, Schema.Json>>): Instructions.Values =>
  Object.fromEntries(Object.entries(values).map(([key, value]) => [key, Instructions.hash(value)]))

export const readInitial = (instructions: Instructions.List) =>
  Effect.gen(function* () {
    const admission = yield* Instructions.read(instructions).pipe(Effect.flatMap(Instructions.diff))
    const current = state(
      Object.fromEntries(
        Object.entries(admission.delta).flatMap(([key, hash]) =>
          hash === "removed" ? [] : [[key, admission.blobs[hash]]],
        ),
      ),
    )
    return { ...current, text: Instructions.join(Instructions.renderInitial(instructions, current.values)) }
  })

export const readUpdate = (instructions: Instructions.List, previous: State) =>
  Effect.gen(function* () {
    const admission = yield* Instructions.read(instructions).pipe(
      Effect.flatMap((observed) => Instructions.diff(observed, hashes(previous.values))),
    )
    const delta = Object.fromEntries(
      Object.entries(admission.delta).map(([key, hash]) => [
        key,
        hash === "removed" ? Option.none() : Option.some(admission.blobs[hash]),
      ]),
    ) as Readonly<Record<string, Option.Option<Schema.Json>>>
    const rendered = Instructions.renderUpdate(instructions, previous.values, delta)
    // Like InstructionState.commit, only sources that said something, or that opt in, advance.
    const advanced = new Set<string>([
      ...rendered.map((part) => part.key),
      ...instructions.flatMap((source) => (source.advanceUntold ? [source.key] : [])),
    ])
    const values: Record<string, Schema.Json> = { ...previous.values }
    for (const [key, value] of Object.entries(delta)) {
      if (!advanced.has(key)) continue
      if (Option.isNone(value)) delete values[key]
      else values[key] = value.value
    }
    return {
      values,
      text: Instructions.join(rendered),
      changed: Object.keys(admission.delta).length > 0,
    }
  })
