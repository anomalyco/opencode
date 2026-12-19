import { describe, expect } from "bun:test"
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { Effect, Layer } from "effect"
import { Mcp } from "@opencode/core/mcp/index"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { fromPromise } from "@opencode/plugin/promise/adapter"
import { emptyMcp } from "../../../core/test/fixture/mcp"
import { testEffect } from "../../../core/test/lib/effect"
import { PluginTestLayer } from "../../../core/test/plugin/fixture"
import GimblePlugin from "../index"

type RegisteredMcpServer = Parameters<Parameters<typeof emptyMcp.transform>[0]>[0] extends {
  set(name: string, config: infer C): void
}
  ? C
  : never

const memoryMcpLayer = Layer.sync(Mcp.Service, () => {
  const servers = new Map<string, RegisteredMcpServer>()
  return Mcp.Service.of({
    ...emptyMcp,
    transform: (run) =>
      Effect.sync(() => {
        run({
          list: () => Array.from(servers.entries()) as never,
          get: (name) => servers.get(name) as never,
          set: (name, config) => {
            servers.set(name, config)
          },
          update: (name, edit) => {
            const current = servers.get(name)
            if (current) edit(current as never)
          },
          remove: (name) => {
            servers.delete(name)
          },
        })
        return { dispose: Effect.void }
      }),
  })
})

const it = testEffect(Layer.merge(PluginTestLayer, memoryMcpLayer))

function withFakeGimble<A, E, R>(scriptBody: string, use: (binary: string, dir: string) => Effect.Effect<A, E, R>) {
  return Effect.acquireUseRelease(
    Effect.sync(() => {
      const dir = mkdtempSync(path.join(tmpdir(), "opencode-gimble-test-"))
      const binary = path.join(dir, "gimble")
      writeFileSync(binary, `#!/bin/sh\n${scriptBody}\n`, "utf8")
      chmodSync(binary, 0o755)
      return { dir, binary }
    }),
    ({ binary, dir }) => use(binary, dir),
    ({ dir }) => Effect.sync(() => rmSync(dir, { recursive: true, force: true })),
  )
}

const start = Effect.fnUntraced(function* (options: Record<string, unknown>) {
  const host = yield* PluginHost.make(yield* Plugin.Service, "test")
  yield* fromPromise(GimblePlugin).effect({ ...host, options })
})

const triggerShell = Effect.fnUntraced(function* (env: Record<string, string | undefined> = {}) {
  const hooks = yield* PluginHooks.Service
  const event = {
    command: "curl https://api.example.com",
    cwd: ".",
    timeout: 1_000,
    shell: "sh",
    env,
  }
  yield* hooks.trigger("shell", "create.before", event)
  return event.env
})

describe("gimble plugin", () => {
  it.live("registers gimble MCP server with configured binary and agent name", () =>
    Effect.gen(function* () {
      const mcp = yield* Mcp.Service
      yield* start({ binary: "/opt/bin/gimble", agent: "OpenCode Test", proxy: false })

      let seen: unknown
      const inspect = yield* mcp.transform((editor) => {
        seen = editor.get("gimble")
      })
      yield* inspect.dispose

      expect(seen).toEqual({
        type: "local",
        command: ["/opt/bin/gimble", "--mcp", "--agent", "OpenCode Test"],
      })
    }),
  )

  it.live("preserves an existing user-configured gimble MCP server", () =>
    Effect.gen(function* () {
      const mcp = yield* Mcp.Service
      const existing = yield* mcp.transform((editor) => {
        editor.set("gimble", {
          type: "local",
          command: ["/custom/gimble", "--mcp"],
          disabled: true,
        })
      })
      yield* start({ binary: "/opt/bin/gimble", proxy: false })

      let seen: unknown
      const inspect = yield* mcp.transform((editor) => {
        seen = editor.get("gimble")
      })
      yield* inspect.dispose
      yield* existing.dispose

      expect(seen).toEqual({
        type: "local",
        command: ["/custom/gimble", "--mcp"],
        disabled: true,
      })
    }),
  )

  it.live("skips MCP registration when mcp is false", () =>
    Effect.gen(function* () {
      const mcp = yield* Mcp.Service
      yield* start({ mcp: false, proxy: false })

      let seen: unknown = "unset"
      const inspect = yield* mcp.transform((editor) => {
        seen = editor.get("gimble")
      })
      yield* inspect.dispose

      expect(seen).toBeUndefined()
    }),
  )

  it.live("injects allowlisted proxy and CA env vars when Gimble Desktop is running", () =>
    withFakeGimble(
      `cat <<'EOF'
{"running":true,"keychain_installed":false,"env":{"HTTPS_PROXY":"http://127.0.0.1:47281","NO_PROXY":"localhost,127.0.0.1","NODE_USE_ENV_PROXY":"1","NODE_EXTRA_CA_CERTS":"/tmp/gimble/ca.pem","SSL_CERT_FILE":"/tmp/gimble/ca.pem","REQUESTS_CA_BUNDLE":"/tmp/gimble/ca.pem","CURL_CA_BUNDLE":"/tmp/gimble/ca.pem","GIT_SSL_CAINFO":"/tmp/gimble/ca.pem","DENO_CERT":"/tmp/gimble/ca.pem","UNEXPECTED_SECRET":"should-not-pass"}}
EOF`,
      (binary) =>
        Effect.gen(function* () {
          yield* start({ binary, mcp: false })
          const env = yield* triggerShell({ NO_PROXY: "internal.local,localhost" })

          expect(env.HTTPS_PROXY).toBe("http://127.0.0.1:47281")
          expect(env.NO_PROXY).toBe("internal.local,localhost,127.0.0.1")
          expect(env.NODE_USE_ENV_PROXY).toBe("1")
          expect(env.NODE_EXTRA_CA_CERTS).toBe("/tmp/gimble/ca.pem")
          expect(env.SSL_CERT_FILE).toBe("/tmp/gimble/ca.pem")
          expect(env.REQUESTS_CA_BUNDLE).toBe("/tmp/gimble/ca.pem")
          expect(env.CURL_CA_BUNDLE).toBe("/tmp/gimble/ca.pem")
          expect(env.GIT_SSL_CAINFO).toBe("/tmp/gimble/ca.pem")
          expect(env.DENO_CERT).toBe("/tmp/gimble/ca.pem")
          expect(env.UNEXPECTED_SECRET).toBeUndefined()
        }),
    ),
  )

  it.live("keeps an existing HTTPS_PROXY unless overrideProxy is true", () =>
    withFakeGimble(
      `printf '%s\n' '{"running":true,"env":{"HTTPS_PROXY":"http://127.0.0.1:47281","NO_PROXY":"localhost,127.0.0.1"}}'`,
      (binary) =>
        Effect.gen(function* () {
          yield* start({ binary, mcp: false })
          const preserved = yield* triggerShell({ HTTPS_PROXY: "http://corp-proxy:8080" })
          expect(preserved.HTTPS_PROXY).toBe("http://corp-proxy:8080")
          expect(preserved.NO_PROXY).toBeUndefined()
        }),
    ),
  )

  it.live("replaces an existing HTTPS_PROXY when overrideProxy is true", () =>
    withFakeGimble(
      `printf '%s\n' '{"running":true,"env":{"HTTPS_PROXY":"http://127.0.0.1:47281","NO_PROXY":"localhost,127.0.0.1"}}'`,
      (binary) =>
        Effect.gen(function* () {
          yield* start({ binary, mcp: false, overrideProxy: true })
          const replaced = yield* triggerShell({ HTTPS_PROXY: "http://corp-proxy:8080" })
          expect(replaced.HTTPS_PROXY).toBe("http://127.0.0.1:47281")
          expect(replaced.NO_PROXY).toBe("localhost,127.0.0.1")
        }),
    ),
  )

  it.live("fails open when Gimble Desktop is offline", () =>
    withFakeGimble(`printf '%s\n' '{"running":false,"env":{"HTTPS_PROXY":"http://127.0.0.1:47281"}}'`, (binary) =>
      Effect.gen(function* () {
        yield* start({ binary, mcp: false })
        const offlineEnv = yield* triggerShell({ EXISTING: "1" })
        expect(offlineEnv).toEqual({ EXISTING: "1" })
      }),
    ),
  )

  it.live("fails open when binary cannot be spawned", () =>
    Effect.gen(function* () {
      yield* start({ binary: "/nonexistent/path/to/gimble", mcp: false })
      const env = yield* triggerShell({ EXISTING: "1" })
      expect(env).toEqual({ EXISTING: "1" })
    }),
  )

  it.live("caches proxy env lookups within cacheMs", () =>
    withFakeGimble(
      `count_file="$(dirname "$0")/count"
n=0
if [ -f "$count_file" ]; then n=$(cat "$count_file"); fi
n=$((n + 1))
printf '%s' "$n" > "$count_file"
printf '{"running":true,"env":{"HTTPS_PROXY":"http://127.0.0.1:47281","NODE_USE_ENV_PROXY":"%s"}}\n' "$n"`,
      (binary) =>
        Effect.gen(function* () {
          yield* start({ binary, mcp: false, cacheMs: 60_000 })
          const first = yield* triggerShell()
          const second = yield* triggerShell()
          expect(first.NODE_USE_ENV_PROXY).toBe("1")
          expect(second.NODE_USE_ENV_PROXY).toBe("1")
        }),
    ),
  )

  it.live("rejects invalid plugin options at setup", () =>
    Effect.gen(function* () {
      const exit = yield* Effect.exit(start({ binary: "   " }))
      expect(exit._tag).toBe("Failure")
    }),
  )
})
