#!/usr/bin/env bun
/**
 * Writes what follows from the provider modules in `src/providers/`: `package.json` exports, the `src/providers.ts`
 * barrel and each entry file under `src/providers/<provider>/`.
 *
 *   bun script/providers.ts          writes them
 *   bun script/providers.ts --check  lists where they, or the paths core's models.dev snapshot names, disagree
 *
 * Every file in `src/providers/` that serves a provider or exports `model` is a package path. An entry file builds its
 * provider's model on the API its name picks: `chat`, `gemini` and `mistral` name `chat-completions`,
 * `generate-content` and `mistral-chat`; a kind's plural (`images`, `transcriptions`, ...) names that kind's first API;
 * any other name is a language API's. An entry file that starts with a comment is hand-written and left alone.
 */
import path from "node:path"

const LANGUAGE: Record<string, string> = {
  chat: "chat-completions",
  gemini: "generate-content",
  mistral: "mistral-chat",
}
const KINDS: Record<string, string> = {
  images: "image",
  videos: "video",
  speech: "speech",
  transcriptions: "transcription",
  decisions: "decision",
  embeddings: "embedding",
}

const root = path.join(import.meta.dir, "..")
const scan = (pattern: string) =>
  [...new Bun.Glob(pattern).scanSync(root)].map((name) => name.replaceAll("\\", "/")).sort()
const read = (name: string) =>
  Bun.file(path.join(root, name))
    .text()
    .catch(() => undefined)

/** Every generated file's contents, by its path in the package, and the entry files that name no API. */
export async function generate() {
  const modules = await Promise.all(
    scan("src/providers/*.ts").map(async (name) => {
      const module: Record<string, unknown> = await import(path.join(root, name))
      const provider = Object.entries(module).flatMap(([key, value]) => {
        const built = key !== "model" && typeof value === "function" ? attempt(() => value({})) : undefined
        return typeof built === "object" && built !== null && "apis" in built
          ? [{ name: key, apis: built.apis as Record<string, { name: string } | ReadonlyArray<{ name: string }>> }]
          : []
      })[0]
      return {
        key: name.slice("src/providers/".length, -".ts".length),
        provider,
        path: provider !== undefined || "model" in module,
      }
    }),
  )
  const providers = new Map(
    modules.flatMap((module) => (module.provider ? [[module.key, module.provider] as const] : [])),
  )
  const entries = scan("src/providers/*/**/*.ts")
  const keys = [...modules.filter((module) => module.path).map((module) => module.key), ...entries.map(keyOf)].sort()
  const manifest = await Bun.file(path.join(root, "package.json")).json()
  manifest.exports = Object.fromEntries([
    ...Object.entries(manifest.exports).filter(([key]) => !key.startsWith("./providers/")),
    ...keys.map((key) => [`./providers/${key}`, `./src/providers/${key}.ts`]),
  ])
  const files = new Map([
    ["package.json", JSON.stringify(manifest, null, 2) + "\n"],
    [
      "src/providers.ts",
      [...[...providers].map(([key, provider]) => `export { ${provider.name} } from "./providers/${key}.js"`), ""].join(
        "\n",
      ),
    ],
  ])
  const problems: string[] = []
  for (const name of entries) {
    if ((await read(name))?.startsWith("//")) continue
    const owner = keyOf(name).split("/")[0]
    const provider = providers.get(owner)
    const base = path.posix.basename(name, ".ts")
    const apis = (kind: string) => [provider?.apis[kind] ?? []].flat().map((api) => api.name)
    const api = KINDS[base] ? apis(KINDS[base])[0] : apis("language").find((api) => api === (LANGUAGE[base] ?? base))
    if (provider === undefined || api === undefined) {
      problems.push(`${name} names no API ${owner === undefined ? "" : `${owner} serves`}`)
      continue
    }
    const from = (target: string) => {
      const relative = path.posix.relative(path.posix.dirname(name), target).replace(/\.ts$/, ".js")
      return JSON.stringify(relative.startsWith(".") ? relative : `./${relative}`)
    }
    files.set(
      name,
      [
        `import { Provider } from ${from("src/provider.ts")}`,
        `import { ${provider.name} } from ${from(`src/providers/${owner}.ts`)}`,
        `export type Settings = Provider.SettingsOf<typeof ${provider.name}, "${api}">`,
        `export const model = Provider.entrypoint(${provider.name}, { api: "${api}" })`,
        "",
      ].join("\n"),
    )
  }
  return { files, problems }
}

/** Where the package's files and the paths core's models.dev snapshot names disagree with the provider modules. */
export async function check() {
  const generated = await generate()
  const exported = Object.keys(JSON.parse(generated.files.get("package.json")!).exports)
  const snapshot = (await read("../core/src/models-dev/snapshot.txt")) ?? ""
  const named = new Set([...snapshot.matchAll(/"@opencode\/ai(\/[^"]*)?"/g)].map((match) => `.${match[1] ?? ""}`))
  const stale = await Promise.all(
    [...generated.files].map(async ([name, text]) =>
      (await read(name))?.replaceAll("\r\n", "\n") === text ? [] : [`${name} is out of date`],
    ),
  )
  return [
    ...generated.problems,
    ...stale.flat(),
    ...[...named]
      .filter((key) => !exported.includes(key))
      .map((key) => `models.dev names @opencode/ai${key.slice(1)}, which isn't exported`),
  ]
}

const keyOf = (name: string) => name.slice("src/providers/".length, -".ts".length)

const attempt = <A>(f: () => A) => {
  try {
    return f()
  } catch {
    return undefined
  }
}

if (import.meta.main) {
  if (!process.argv.includes("--check"))
    for (const [name, text] of (await generate()).files) await Bun.write(path.join(root, name), text)
  const problems = await check()
  for (const problem of problems) console.error(problem)
  if (problems.length > 0) process.exit(1)
}
