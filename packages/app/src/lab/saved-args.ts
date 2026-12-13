import { Option, Schema } from "effect"
import type { LabArgs } from "./catalog"

const Value = Schema.Union([Schema.String, Schema.Number, Schema.Boolean])

/** Per state name, the args that differ from the state's own. */
const SavedArgs = Schema.Record(Schema.String, Schema.Record(Schema.String, Value))

export type SavedArgs = typeof SavedArgs.Type

const decode = Schema.decodeUnknownOption(Schema.fromJsonString(SavedArgs))

const key = (file: string) => `opencode.lab.args.v1:${file}`

/** What a page's controls were left at, kept in this browser so a reload brings them back. */
export function loadSavedArgs(file: string): SavedArgs {
  return Option.getOrElse(decode(localStorage.getItem(key(file)) ?? ""), () => ({}))
}

export function saveArgs(file: string, state: string, changed: SavedArgs[string]) {
  const others = Object.entries(loadSavedArgs(file)).filter((entry) => entry[0] !== state)

  const next = Object.fromEntries(Object.keys(changed).length > 0 ? [...others, [state, changed]] : others)

  if (Object.keys(next).length === 0) return localStorage.removeItem(key(file))

  localStorage.setItem(key(file), JSON.stringify(next))
}

/** The values that differ from `base`. */
export function changedArgs(values: SavedArgs[string], base: LabArgs) {
  return Object.fromEntries(Object.entries(values).filter(([name, value]) => base[name] !== value))
}
