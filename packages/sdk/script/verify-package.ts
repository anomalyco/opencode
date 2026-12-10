#!/usr/bin/env bun

import { $ } from "bun"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { fileURLToPath } from "node:url"

const root = fileURLToPath(new URL("../../..", import.meta.url))
const names = [
  "schema",
  "codemode",
  "ai",
  "util",
  "protocol",
  "client",
  "plugin",
  "plugin-browser",
  "core",
  "simulation",
  "server",
  "sdk",
]
const temporary = await mkdtemp(join(tmpdir(), "opencode-sdk-package-"))
const archives = new Map<string, string>()

try {
  for (const name of names) {
    const directory = join(root, "packages", name)
    await $`bun run build`.cwd(directory)
    const original = await Bun.file(join(directory, "package.json")).text()
    // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion -- package manifests are validated by their package builds.
    const pkg = JSON.parse(original) as {
      name: string
      dependencies?: Record<string, string>
      exports?: Record<string, string | { types: string; import: string }>
      imports?: Record<string, Record<string, string>>
    }
    const archive = join(temporary, `${name}.tgz`)

    if (pkg.dependencies) {
      const unpacked = Object.entries(pkg.dependencies)
        .filter(([dependency, version]) => version.startsWith("workspace:") && !archives.has(dependency))
        .map(([dependency]) => dependency)
      if (unpacked.length > 0)
        throw new Error(`${pkg.name} has unpacked workspace dependencies: ${unpacked.join(", ")}`)
      pkg.dependencies = Object.fromEntries(
        Object.entries(pkg.dependencies).map(([dependency, version]) => {
          const local = archives.get(dependency)
          return [dependency, local ? `file:${local}` : version]
        }),
      )
    }
    if (pkg.exports) {
      pkg.exports = Object.fromEntries(
        Object.entries(pkg.exports).map(([key, value]) => {
          if (typeof value !== "string") return [key, value]
          return [key, { types: output(name, value, true), import: output(name, value) }]
        }),
      )
    }
    if (pkg.imports) {
      pkg.imports = Object.fromEntries(
        Object.entries(pkg.imports).map(([key, conditions]) => [
          key,
          Object.fromEntries(
            Object.entries(conditions).map(([condition, value]) => [
              condition,
              output(name, value, condition === "types"),
            ]),
          ),
        ]),
      )
    }

    await Bun.write(join(directory, "package.json"), JSON.stringify(pkg, null, 2) + "\n")
    try {
      await $`bun pm pack --filename ${archive} --ignore-scripts --quiet`.cwd(directory)
    } finally {
      await Bun.write(join(directory, "package.json"), original)
    }
    archives.set(pkg.name, archive)
  }

  const consumer = join(temporary, "consumer")
  await Bun.write(
    join(consumer, "package.json"),
    JSON.stringify({ name: "opencode-sdk-consumer", private: true, type: "module" }),
  )
  await Promise.all([
    Bun.write(
      join(consumer, "wrangler.jsonc"),
      JSON.stringify({
        name: "opencode-sdk-packed-consumer",
        main: "worker.js",
        compatibility_date: "2026-07-15",
        compatibility_flags: ["nodejs_compat"],
        durable_objects: { bindings: [{ name: "OPENCODE", class_name: "OpenCodeDO" }] },
        migrations: [{ tag: "v1", new_sqlite_classes: ["OpenCodeDO"] }],
      }),
    ),
    Bun.write(
      join(consumer, "worker.js"),
      `import { bodyDigest } from "@opencode/core/models-dev"
import { EnvironmentDriver, WorkspaceProvider } from "@opencode/sdk/environment"
import { OpenCodeWorkerd } from "@opencode/sdk/workerd"

export class OpenCodeDO {
  constructor(state) {
    this.configurations = 0
    this.opencode = state.blockConcurrencyWhile(() => OpenCodeWorkerd.create({
      storage: state.storage,
      app: { version: "packed-workerd" },
      password: "packed-secret",
      models: { fetch: false },
      instances: {
        key: session => String(session.metadata.thread),
        configure: key => {
          this.configurations++
          return {
            plugins: [{
              id: "packed-instance",
              async setup(ctx) {
                if (ctx.app.version !== "packed-workerd" || ctx.location.directory !== "/workspace") {
                  throw new Error("Selected instance did not inherit the host configuration")
                }
                await ctx.session.hook("prompt", event => {
                  event.prompt.text += ":" + key
                })
              },
            }],
          }
        },
      },
    }))
  }

  async fetch() {
    if (typeof WorkspaceProvider.define !== "function" || typeof EnvironmentDriver.memory !== "function") {
      throw new Error("Packed @opencode/sdk/environment exports missing")
    }
    if (bodyDigest("packed-workerd") !== "5fc174bf63e8dd108ebb6c53d85e7bbc4525b2f4c1c43280364cdbfd9b37aaf5") {
      throw new Error("Packed workerd SHA-256 mismatch")
    }
    const opencode = await this.opencode
    const sessions = await Promise.all([1, 2].map(() => opencode.sessions.create({
      location: { directory: "/workspace" },
      metadata: { thread: "packed-thread" },
    })))
    const admitted = await Promise.all(sessions.map(session => opencode.sessions.prompt({
      sessionID: session.id,
      text: "Packed prompt",
      resume: false,
    })))
    if (this.configurations !== 1 || admitted.some(item => item.payload.text !== "Packed prompt:packed-thread")) {
      throw new Error("Packed instance configuration did not share or prepare prompts correctly")
    }
    await opencode.alarm()
    // Outside requests need the password; the in-process client below carries it itself.
    const served = await opencode.fetch(new Request("http://opencode.local/api/info"))
    if (served.status !== 401) throw new Error("Packed workerd fetch without a password returned " + served.status)
    return Response.json(await opencode.server.info())
  }

  async alarm() {
    const opencode = await this.opencode
    await opencode.alarm()
  }
}

export default {
  fetch(request, env) {
    return env.OPENCODE.get(env.OPENCODE.idFromName("packed-consumer")).fetch(request)
  },
}
`,
    ),
    Bun.write(
      join(consumer, "boot.mjs"),
      `import { Miniflare } from "miniflare"
import { fileURLToPath } from "node:url"

const miniflare = new Miniflare({
  compatibilityDate: "2026-07-15",
  compatibilityFlags: ["nodejs_compat"],
  modules: true,
  scriptPath: fileURLToPath(new URL("./dist/worker.js", import.meta.url)),
  durableObjects: { OPENCODE: { className: "OpenCodeDO", useSQLite: true } },
})

try {
  const response = await miniflare.dispatchFetch("http://opencode.local/health")
  if (response.status !== 200) throw new Error(
    "Packed workerd health returned " + response.status + ": " + await response.text(),
  )
  const body = await response.json()
  if (body.version !== "packed-workerd" || body.pid !== 1 || !Array.isArray(body.urls)) {
    throw new Error("Unexpected packed workerd health: " + JSON.stringify(body))
  }
} finally {
  await miniflare.dispose()
}
`,
    ),
    Bun.write(
      join(consumer, "imports.mjs"),
      `const modules = await Promise.all([
  import("@opencode/sdk"),
  import("@opencode/sdk/effect"),
  import("@opencode/sdk/workerd"),
  import("@opencode/sdk/workerd/effect"),
])

for (const module of modules) {
  const api = module.OpenCode ?? module.OpenCodeWorkerd
  if (typeof api?.create !== "function") throw new Error("Packed SDK entrypoint is missing create()")
}

const envModules = await Promise.all([
  import("@opencode/sdk/environment"),
  import("@opencode/sdk/environment/effect"),
])

for (const module of envModules) {
  if (typeof module.WorkspaceProvider?.define !== "function" || typeof module.EnvironmentDriver?.memory !== "function") {
    throw new Error("Packed SDK environment entrypoint is missing WorkspaceProvider.define or EnvironmentDriver.memory")
  }
}
`,
    ),
  ])

  const sdk = archives.get("@opencode/sdk")
  if (!sdk) throw new Error("Packed SDK archive was not created")
  await $`npm install --ignore-scripts --no-audit --no-fund --package-lock=false ${sdk} wrangler@4.110.0`.cwd(consumer)
  const runtimes = (await $`npm ls effect --all --parseable`.cwd(consumer).text()).trim().split("\n")
  if (runtimes.length !== 1) {
    throw new Error(`Packed SDK consumer resolved multiple Effect runtimes:\n${runtimes.join("\n")}`)
  }
  await $`bun imports.mjs`.cwd(consumer)
  await $`node imports.mjs`.cwd(consumer)
  await $`bun --conditions=workerd imports.mjs`.cwd(consumer)
  await $`node_modules/.bin/wrangler deploy --dry-run --config wrangler.jsonc --outdir dist`.cwd(consumer)

  const transpiler = new Bun.Transpiler({ loader: "js" })
  const bundled = await Bun.file(join(consumer, "dist/worker.js")).text()
  // Quoted strings and one-line template literals are skipped: an error message naming `Bun.write` isn't a reference
  // to the global. A template's `${...}` interpolations are still code, so they're kept and scanned. One line at a
  // time, because over the whole ~28 MB bundle the regex stops matching partway and leaves later strings in place.
  const strip = (line: string): string =>
    line.replace(/"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|`(?:[^`\\\n$]|\\.|\$(?!\{)|\$\{[^{}\n]*\})*`/g, (literal) =>
      literal.startsWith("`")
        ? Array.from(literal.matchAll(/\$\{([^{}]*)\}/g), (match) => strip(match[1])).join(";")
        : '""',
    )
  const code = bundled.split("\n").map(strip).join("\n")
  const bunGlobals = Array.from(new Set(code.match(/\bBun\.[A-Za-z_$][\w$]*/g) ?? []))
  if (bunGlobals.length > 0) throw new Error(`Packed workerd bundle references Bun globals: ${bunGlobals.join(", ")}`)
  const leaked = [
    ...transpiler
      .scanImports(bundled)
      .filter((imported) => imported.kind !== "dynamic-import")
      .map((imported) => imported.path),
    ...Array.from(bundled.matchAll(/\brequire\(\s*["']([^"']+)["']\s*\)/g), (match) => match[1]),
  ].filter((specifier) => specifier === "bun" || specifier.startsWith("bun:"))
  if (leaked.length > 0) throw new Error(`Packed workerd bundle statically imports Bun builtins: ${leaked.join(", ")}`)

  // Verify @opencode/sdk/environment public declarations never leak @opencode/core/* imports.
  const sdkDist = join(root, "packages", "sdk", "dist")
  const queue = [join(sdkDist, "environment", "index.d.ts")]
  const seenDts = new Set<string>()
  while (queue.length > 0) {
    const file = queue.pop()
    if (!file || seenDts.has(file)) continue
    seenDts.add(file)
    const dts = await Bun.file(file).text()
    if (dts.includes("@opencode/core")) {
      throw new Error(`Public @opencode/sdk/environment declaration leaks @opencode/core: ${file}`)
    }
    for (const match of dts.matchAll(/(?:from\s+|import\()["'](\.\.?\/[^"']+)["']/g)) {
      const base = join(file, "..", match[1])
      const direct = `${base}.d.ts`
      const indexed = join(base, "index.d.ts")
      if (await Bun.file(direct).exists()) {
        queue.push(direct)
      } else if (await Bun.file(indexed).exists()) {
        queue.push(indexed)
      } else {
        throw new Error(`Unresolved relative declaration reference "${match[1]}" in ${file}`)
      }
    }
  }

  // Boot in workerd to catch eager Node initializers; lazy createRequire calls
  // in native-only code are valid and must not fail a bundle-wide text check.
  await $`node boot.mjs`.cwd(consumer)
  console.log("packed SDK consumer OK")
} finally {
  await rm(temporary, { recursive: true, force: true })
}

function output(name: string, value: string, types = false) {
  const root = name === "core" && types ? "./dist/types/" : "./dist/"
  return value.replace("./src/", root).replace(/\.ts$/, types ? ".d.ts" : ".js")
}
