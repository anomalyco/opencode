export * as ConfigVariable from "./variable.js"

import path from "path"
import { Effect } from "effect"
import { createScanner, type ParseError, parse } from "jsonc-parser"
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
  /** Collects the resolved path of every {file:path} the text reads. */
  references?: Set<string>
}

// Visit placeholders in source order. A broken string must not force a valid JSON fragment or escape to change.
function envFallback(text: string) {
  const scanner = createScanner(text)
  return (value: string, offset: number) => {
    const escaped = JSON.stringify(value).slice(1, -1)
    if (escaped === value) return value
    while (scanner.getPosition() <= offset) scanner.scan()
    const start = text[scanner.getTokenOffset()]
    if (start === "/") return escaped
    if (start !== '"') return value
    const errors: ParseError[] = []
    parse(`"${value}"`, errors, { disallowComments: true })
    return errors.length ? escaped : value
  }
}

const replaceEnv = (
  text: string,
  env: Record<string, string | undefined> | undefined,
  fallback?: ReturnType<typeof envFallback>,
) =>
  text.replace(/\{env:([^}]+)\}/g, (_, name: string, offset: number) => {
    const value = (env?.[name] ?? process.env[name]) || ""
    return fallback ? fallback(value, offset) : value
  })

/** Apply {env:VAR} substitutions to JSON/JSONC config text, escaping only when raw values break JSON. */
export function substituteEnv(text: string, env?: Record<string, string | undefined>): string {
  if (!text.includes("{env:")) return text
  const raw = replaceEnv(text, env)
  const errors: ParseError[] = []
  parse(raw, errors, { allowTrailingComma: true })
  if (!errors.length) return raw
  return replaceEnv(text, env, envFallback(text))
}

/** Apply {env:VAR} and {file:path} substitutions to config text. */
export const substitute = Effect.fn("ConfigVariable.substitute")(function* (input: SubstituteInput) {
  if (!input.text.includes("{file:")) return substituteEnv(input.text, input.env)
  // Build both env variants in one pass so substituted values cannot introduce new tokens.
  // Escape only when raw values break the JSON (e.g. Windows paths), so configs that parse today keep their meaning.
  const result = yield* substituteTokens(input)
  const errors: ParseError[] = []
  if (input.text.includes("{env:")) parse(result.raw, errors, { allowTrailingComma: true })
  if (!errors.length) return result.raw
  return result.escaped
})

const substituteTokens = Effect.fnUntraced(function* (input: SubstituteInput) {
  const fs = yield* FSUtil.Service
  const configDir = input.type === "path" ? path.dirname(input.path) : input.dir
  const configSource = input.type === "path" ? input.path : input.source
  const fallback = envFallback(input.text)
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
      escaped += fallback(value, index)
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

    const filePath = replaceEnv(match[1], input.env)
    const resolvedPath = path.resolve(configDir, FSUtil.expandHome(filePath, Global.Path.home))
    input.references?.add(resolvedPath)
    // Like a missing {env:VAR}, a missing or unreadable file substitutes empty so one stale secret
    // reference cannot take down every Location that loads this config.
    const fileContent = yield* fs.readFileString(resolvedPath).pipe(
      Effect.catch((cause) =>
        Effect.logWarning("config file reference is missing or unreadable", {
          source: configSource,
          reference: token,
          path: resolvedPath,
          cause,
        }).pipe(Effect.as("")),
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
