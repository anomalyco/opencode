export * as ConfigVariable from "./variable.js"

import path from "path"
import { Effect } from "effect"
import { type ParseError, parse } from "jsonc-parser"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"

type ParseSource =
  | {
      type: "path"
      path: string
    }
  | {
      type: "virtual"
      source: string
      dir: string
    }

type SubstituteInput = ParseSource & {
  text: string
  env?: Record<string, string | undefined>
  // Text keeps env values verbatim; file values retain V1's JSON-string escaping.
  format?: "text"
  /** Collects the resolved path of every {file:path} the text reads. */
  references?: Set<string>
  /** Runs before each file read so consumers can install watches without a read-before-watch gap. */
  beforeRead?: (path: string) => Effect.Effect<void>
}

const replaceEnv = (text: string, env: Record<string, string | undefined> | undefined, escape: boolean) =>
  text.replace(/\{env:([^}]+)\}/g, (_, name: string) => {
    const value = (env?.[name] ?? process.env[name]) || ""
    return escape ? JSON.stringify(value).slice(1, -1) : value
  })

/** Apply {env:VAR} substitutions to JSON/JSONC config text, escaping only when raw values break JSON. */
export function substituteEnv(text: string, env?: Record<string, string | undefined>): string {
  if (!text.includes("{env:")) return text
  const raw = replaceEnv(text, env, false)
  const errors: ParseError[] = []
  parse(raw, errors, { allowTrailingComma: true })
  if (!errors.length) return raw
  return replaceEnv(text, env, true)
}

/** Apply {env:VAR} and {file:path} substitutions to config text. */
export const substitute = Effect.fn("ConfigVariable.substitute")(function* (input: SubstituteInput) {
  if (!input.text.includes("{file:"))
    return input.format === "text" ? replaceEnv(input.text, input.env, false) : substituteEnv(input.text, input.env)
  // Build both env variants in one pass so substituted values cannot introduce new tokens.
  // Escape only when raw values break the JSON (e.g. Windows paths), so configs that parse today keep their meaning.
  const result = yield* substituteTokens(input)
  // Markdown prompts are not JSON: keep environment values verbatim, as in V1.
  if (input.format === "text") return result.raw
  const errors: ParseError[] = []
  if (input.text.includes("{env:")) parse(result.raw, errors, { allowTrailingComma: true })
  if (!errors.length) return result.raw
  return result.escaped
})

const substituteTokens = Effect.fnUntraced(function* (input: SubstituteInput) {
  const fs = yield* FSUtil.Service
  const configDir = input.type === "path" ? path.dirname(input.path) : input.dir
  const configSource = input.type === "path" ? input.path : input.source
  let raw = ""
  let escaped = ""
  let cursor = 0

  for (const match of input.text.matchAll(/\{file:((?:\{env:[^}]+\}|[^}])+)\}|\{env:([^}]+)\}/g)) {
    const token = match[0]
    const index = match.index
    const preceding = input.text.slice(cursor, index)
    raw += preceding
    escaped += preceding

    if (match[2] !== undefined) {
      const value = (input.env?.[match[2]] ?? process.env[match[2]]) || ""
      raw += value
      escaped += JSON.stringify(value).slice(1, -1)
      cursor = index + token.length
      continue
    }

    const lineStart = input.text.lastIndexOf("\n", index - 1) + 1
    const prefix = input.text.slice(lineStart, index).trimStart()
    if (prefix.startsWith("//")) {
      raw += token
      escaped += token
      cursor = index + token.length
      continue
    }

    const filePath = replaceEnv(match[1], input.env, false)
    const resolvedPath = path.resolve(configDir, FSUtil.expandHome(filePath, Global.Path.home))
    input.references?.add(resolvedPath)
    if (input.beforeRead) yield* input.beforeRead(resolvedPath)
    // Like a missing {env:VAR}, a missing or unreadable file substitutes empty so one stale secret
    // reference cannot take down every Location that loads this config.
    const fileContent = yield* fs.readFileString(resolvedPath).pipe(
      Effect.catch((cause) =>
        // A text prompt's reference may contain an expanded environment value. Never log it or the error path.
        Effect.logWarning(
          "config file reference is missing or unreadable",
          input.format === "text"
            ? { source: configSource }
            : { source: configSource, reference: token, path: resolvedPath, cause },
        ).pipe(Effect.as("")),
      ),
    )

    const content = JSON.stringify(fileContent.trim()).slice(1, -1)
    raw += content
    escaped += content
    cursor = index + token.length
  }

  const remaining = input.text.slice(cursor)
  return { raw: raw + remaining, escaped: escaped + remaining }
})
