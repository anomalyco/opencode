export * as ConfigVariable from "./variable.js"

import os from "os"
import path from "path"
import { Effect } from "effect"
import { type ParseError, parse } from "jsonc-parser"
import { FSUtil } from "@opencode/util/fs-util"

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

const envValue = (env: Record<string, string | undefined> | undefined, name: string, escape: boolean) => {
  const value = (env?.[name] ?? process.env[name]) || ""
  return escape ? JSON.stringify(value).slice(1, -1) : value
}

// A {file:path} token may build its path from {env:VAR}, e.g. {file:{env:DIR}/secret.txt}.
const FILE_TOKEN = String.raw`\{file:((?:\{env:[^}]+\}|[^}])+)\}`

const replaceEnv = (text: string, env: Record<string, string | undefined> | undefined, escape: boolean) =>
  text.replace(/\{env:([^}]+)\}/g, (_, name: string) => envValue(env, name, escape))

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
  if (!input.text.includes("{file:")) return substituteEnv(input.text, input.env)
  // Resolve {file:path} tokens from the original text once, so substituted env values are never read as file
  // references and the escaping fallback below does not read every file again.
  const files = yield* resolveFiles(input)
  const render = (escape: boolean) =>
    input.text.replace(
      new RegExp(`${FILE_TOKEN}|\\{env:([^}]+)\\}`, "g"),
      (token, file: string | undefined, name: string | undefined, index: number) => {
        if (file !== undefined) return files.get(index) ?? token
        return envValue(input.env, name!, escape)
      },
    )
  // Escape only when raw values break the JSON (e.g. Windows paths), so configs that parse today keep their meaning.
  const raw = render(false)
  const errors: ParseError[] = []
  if (input.text.includes("{env:")) parse(raw, errors, { allowTrailingComma: true })
  if (!errors.length) return raw
  return render(true)
})

/** Read every {file:path} token outside a line comment, keyed by its offset in the text. */
const resolveFiles = Effect.fnUntraced(function* (input: SubstituteInput) {
  const fs = yield* FSUtil.Service
  const configDir = input.type === "path" ? path.dirname(input.path) : input.dir
  const configSource = input.type === "path" ? input.path : input.source
  const text = input.text
  const files = new Map<number, string>()

  for (const match of text.matchAll(new RegExp(FILE_TOKEN, "g"))) {
    const token = match[0]
    const index = match.index

    const lineStart = text.lastIndexOf("\n", index - 1) + 1
    const prefix = text.slice(lineStart, index).trimStart()
    if (prefix.startsWith("//")) continue

    // Expand {env:VAR} only inside the path, never in the values it produces elsewhere.
    const filePath = replaceEnv(match[1], input.env, false)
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

    files.set(index, JSON.stringify(fileContent.trim()).slice(1, -1))
  }

  return files
})
