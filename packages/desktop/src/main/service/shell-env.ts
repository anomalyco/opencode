import { spawn } from "node:child_process"
import { userInfo } from "node:os"
import { Effect, Path } from "effect"

const TIMEOUT = 5_000

type Probe = { type: "Loaded"; value: Record<string, string> } | { type: "Timeout" } | { type: "Unavailable" }

type Run =
  | { type: "Exited"; status: number | null; stdout: Buffer }
  | { type: "Error"; error: Error }
  | { type: "Timeout" }

export function resolveUserShell(envShell: string | undefined, loginShell: string | null | undefined) {
  const resolvedLoginShell = loginShell && loginShell !== "unknown" ? loginShell : undefined

  return envShell || resolvedLoginShell || "/bin/sh"
}

export function getUserShell() {
  try {
    return resolveUserShell(process.env.SHELL, userInfo().shell)
  } catch {
    return resolveUserShell(process.env.SHELL, undefined)
  }
}

// Login shells can print to stdout before running the command (a MOTD, an rc file's echo), so the probe
// prints this marker first and only what follows it is parsed as `env -0` output.
const MARKER = "__OPENCODE_SHELL_ENV__"
const COMMAND = `echo ${MARKER}; env -0`

export function parseShellEnv(out: Buffer) {
  const env: Record<string, string> = {}
  const text = out.toString("utf8")
  const start = text.indexOf(`${MARKER}\n`)
  const body = start === -1 ? text : text.slice(start + MARKER.length + 1)

  for (const line of body.split("\0")) {
    if (!line) continue
    const ix = line.indexOf("=")

    if (ix <= 0) continue
    const name = line.slice(0, ix)
    // A real variable name never holds whitespace or control characters; such an entry is stray output.
    if (/[\s\x00-\x1f\x7f]/.test(name)) continue
    env[name] = line.slice(ix + 1)
  }

  return env
}

// Async so the main thread keeps painting the window and serving renderer assets while a slow rc file runs.
const run = (shell: string, mode: "-il" | "-l") =>
  Effect.callback<Run>((resume) => {
    const child = spawn(shell, [mode, "-c", COMMAND], {
      stdio: ["ignore", "pipe", "ignore"],
      windowsHide: true,
    })

    const chunks: Buffer[] = []

    child.stdout.on("data", (chunk: Buffer) => chunks.push(chunk))
    child.on("error", (error) => resume(Effect.succeed({ type: "Error", error })))
    child.on("close", (status) => resume(Effect.succeed({ type: "Exited", status, stdout: Buffer.concat(chunks) })))

    return Effect.sync(() => {
      if (child.exitCode === null && child.signalCode === null) child.kill()
    })
  }).pipe(Effect.timeoutOrElse({ duration: TIMEOUT, orElse: () => Effect.succeed<Run>({ type: "Timeout" }) }))

const probe = Effect.fn("ShellEnv.probe")(function* (shell: string, mode: "-il" | "-l") {
  const out = yield* run(shell, mode)

  if (out.type === "Timeout") return { type: "Timeout" } satisfies Probe

  if (out.type === "Error") {
    yield* Effect.logWarning(`[server] Shell env probe failed for ${shell} ${mode}: ${out.error.message}`)

    return { type: "Unavailable" } satisfies Probe
  }

  if (out.status !== 0) {
    yield* Effect.logWarning(`[server] Shell env probe exited with non-zero status for ${shell} ${mode}`)

    return { type: "Unavailable" } satisfies Probe
  }

  const env = parseShellEnv(out.stdout)

  if (Object.keys(env).length === 0) {
    yield* Effect.logWarning(`[server] Shell env probe returned empty env for ${shell} ${mode}`)

    return { type: "Unavailable" } satisfies Probe
  }

  return { type: "Loaded", value: env } satisfies Probe
})

export const isNushell = Effect.fn("ShellEnv.isNushell")(function* (shell: string) {
  const path = yield* Path.Path
  const name = path.basename(shell).toLowerCase()
  const raw = shell.toLowerCase()

  return name === "nu" || name === "nu.exe" || raw.endsWith("\\nu.exe")
})

export const loadShellEnv = Effect.fn("ShellEnv.load")(function* (shell: string) {
  if (yield* isNushell(shell)) {
    yield* Effect.logInfo(`[server] Skipping shell env probe for nushell: ${shell}`)

    return null
  }

  const interactive = yield* probe(shell, "-il")

  if (interactive.type === "Loaded") {
    yield* Effect.logInfo(`[server] Loaded shell environment with -il (${Object.keys(interactive.value).length} vars)`)

    return interactive.value
  }

  if (interactive.type === "Timeout") {
    yield* Effect.logInfo(`[server] Interactive shell env probe timed out: ${shell}`)

    return null
  }

  const login = yield* probe(shell, "-l")

  if (login.type === "Loaded") {
    yield* Effect.logInfo(`[server] Loaded shell environment with -l (${Object.keys(login.value).length} vars)`)

    return login.value
  }

  yield* Effect.logInfo(`[server] Falling back to app environment: ${shell}`)

  return null
})
