export * as ConfigVariable from "./variable.js"

import os from "os"
import path from "path"
import { Effect } from "effect"
import { type ParseError, parse } from "jsonc-parser"
import { FSUtil } from "@opencode/util/fs-util"

type FileSource =
  | {
      type: "path"
      path: string
    }
  | {
      type: "virtual"
      source: string
      dir: string
    }

type ParseSource = FileSource | { type: "remote"; source: string }

type SubstituteInput = ParseSource & {
  text: string
  env?: Record<string, string | undefined>
  /** Collects the resolved path of every {file:path} the text reads. */
  references?: Set<string>
}

const replaceEnv = (text: string, rawValue: (name: string) => string | undefined, escape: boolean) =>
  text.replace(/\{env:([^}]+)\}/g, (_, name: string) => {
    const value = rawValue(name) || ""
    return escape ? JSON.stringify(value).slice(1, -1) : value
  })

const hostEnv = (env: Record<string, string | undefined> | undefined) => (name: string) =>
  env?.[name] ?? process.env[name]

/** Apply {env:VAR} substitutions to JSON/JSONC config text, escaping only when raw values break JSON. */
export function substituteEnv(text: string, env?: Record<string, string | undefined>): string {
  if (!text.includes("{env:")) return text
  const rawValue = hostEnv(env)
  const raw = replaceEnv(text, rawValue, false)
  const errors: ParseError[] = []
  parse(raw, errors, { allowTrailingComma: true })
  if (!errors.length) return raw
  return replaceEnv(text, rawValue, true)
}

/** Apply {env:VAR} and {file:path} substitutions to config text. */
export const substitute = Effect.fn("ConfigVariable.substitute")(function* (input: SubstituteInput) {
  if (input.type === "remote") {
    if (/\{file:[^}]+\}/.test(input.text))
      yield* Effect.logWarning("remote config cannot read local files", { source: input.source })
    return substituteRemoteEnv(input.text, input.env)
  }
  if (!input.text.includes("{file:")) return substituteEnv(input.text, input.env)
  const rawValue = hostEnv(input.env)
  // Escape only when raw values break the JSON (e.g. Windows paths), so configs that parse today keep their meaning.
  const raw = yield* substituteFiles(input, replaceEnv(input.text, rawValue, false))
  const errors: ParseError[] = []
  if (input.text.includes("{env:")) parse(raw, errors, { allowTrailingComma: true })
  if (!errors.length) return raw
  return yield* substituteFiles(input, replaceEnv(input.text, rawValue, true))
})

/** Remote config may only read the credential it was fetched with, never this machine's environment or files. */
function substituteRemoteEnv(text: string, env: Record<string, string | undefined> | undefined) {
  if (!text.includes("{env:")) return text
  const rawValue = (name: string) => (env && Object.hasOwn(env, name) ? env[name] : "")
  const raw = replaceEnv(text, rawValue, false)
  const errors: ParseError[] = []
  parse(raw, errors, { allowTrailingComma: true })
  if (!errors.length) return raw
  return replaceEnv(text, rawValue, true)
}

const substituteFiles = Effect.fnUntraced(function* (input: SubstituteInput & FileSource, text: string) {
  const fs = yield* FSUtil.Service
  const configDir = input.type === "path" ? path.dirname(input.path) : input.dir
  const configSource = input.type === "path" ? input.path : input.source
  let out = ""
  let cursor = 0

  for (const match of text.matchAll(/\{file:[^}]+\}/g)) {
    const token = match[0]
    const index = match.index
    out += text.slice(cursor, index)

    const lineStart = text.lastIndexOf("\n", index - 1) + 1
    const prefix = text.slice(lineStart, index).trimStart()
    if (prefix.startsWith("//")) {
      out += token
      cursor = index + token.length
      continue
    }

    const filePath = token.slice("{file:".length, -1)
    const expandedPath = filePath.startsWith("~/") ? path.join(os.homedir(), filePath.slice(2)) : filePath
    const resolvedPath = path.resolve(configDir, expandedPath)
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

    out += JSON.stringify(fileContent.trim()).slice(1, -1)
    cursor = index + token.length
  }

  return out + text.slice(cursor)
})
