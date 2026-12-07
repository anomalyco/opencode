import { Predicate } from "effect"
import { logOrigin, type PageLogWrite } from "./page-log"
import { TunnelUpgradeError } from "./tunnel-client"

const DEDUPE_WINDOW_MS = 30_000

const MAX_DEDUPE_KEYS = 64

type Field = string | number | boolean | undefined

/**
 * Reduces a tunnel or proxy error to a bounded, privacy-safe token.
 * Never returns raw `error.message`, which can contain server directory paths, tickets, or URLs.
 */
export function safeTunnelCause(error: Error): string {
  if (error instanceof TunnelUpgradeError) {
    return error.statusCode !== undefined ? `${error.kind}_http_${error.statusCode}` : error.kind
  }

  if (
    Predicate.hasProperty(error, "code") &&
    Predicate.isString(error.code) &&
    /^[A-Za-z0-9_]{1,40}$/.test(error.code)
  ) {
    return error.code.toLowerCase()
  }

  const msg = error.message.toLowerCase()

  if (msg.includes("policy") || msg.includes("rebinding") || msg.includes("blocked")) return "policy_denied"

  if (msg.includes("stream limit") || msg.includes("pending connect")) return "stream_limit"

  if (msg.includes("timed out") || msg.includes("timeout")) return "timeout"

  if (msg.includes("closed")) return "closed"

  return "connect_failed"
}

/**
 * Per-attachment structured logger writing strictly primitive, redacted tunnel diagnostics to
 * Desktop's `main.log` via `ctx.log.write`, collapsing repeated proxy rejections inside a 30 s window.
 */
export function createTunnelLog(write: PageLogWrite, serverUrl: string) {
  const server = logOrigin(serverUrl)
  const dedupe = new Map<string, { firstAt: number; count: number }>()

  const emit = (level: "info" | "warn" | "error", event: string, data: Readonly<Record<string, Field>>) => {
    write(level, event, { server, ...data })
  }

  const flushExpired = (now: number) => {
    for (const [key, entry] of dedupe) {
      if (now - entry.firstAt < DEDUPE_WINDOW_MS) continue
      dedupe.delete(key)

      if (entry.count > 0) {
        emit("warn", "browser tunnel repeated", { key, repeated: entry.count })
      }
    }
  }

  return {
    prewarmStarted(attempt: number) {
      emit("info", "browser tunnel prewarm started", { attempt })
    },
    prewarmSucceeded(attempt: number) {
      emit("info", "browser tunnel prewarm succeeded", { attempt })
    },
    prewarmRetrying(attempt: number, delayMs: number, error: TunnelUpgradeError) {
      emit("warn", "browser tunnel prewarm retrying", {
        attempt,
        delayMs,
        kind: error.kind,
        status: error.statusCode,
        cause: safeTunnelCause(error),
      })
    },
    prewarmFailed(attempt: number, error: TunnelUpgradeError, retryable: boolean) {
      emit("error", "browser tunnel prewarm failed", {
        attempt,
        kind: error.kind,
        status: error.statusCode,
        cause: safeTunnelCause(error),
        retryable,
      })
    },
    muxClosed(code: number, replaced: boolean) {
      emit(replaced ? "info" : "warn", "browser tunnel stream closed", { code, replaced })
    },
    proxyRejected(input: {
      readonly method: "HTTP" | "CONNECT" | "WS"
      readonly host: string
      readonly port: number
      readonly mode: string
      readonly error: Error
    }) {
      const now = Date.now()
      flushExpired(now)
      const cause = safeTunnelCause(input.error)
      const key = `${input.method}|${input.host}:${input.port}|${input.mode}|${cause}`
      const existing = dedupe.get(key)

      if (existing) {
        existing.count += 1

        return
      }

      if (dedupe.size >= MAX_DEDUPE_KEYS) {
        for (const [k, e] of dedupe) {
          if (e.count > 0) emit("warn", "browser tunnel repeated", { key: k, repeated: e.count })
        }

        dedupe.clear()
      }

      dedupe.set(key, { firstAt: now, count: 0 })
      emit("warn", "browser tunnel proxy rejected", {
        status: 502,
        method: input.method,
        host: input.host,
        port: input.port,
        mode: input.mode,
        cause,
      })
    },
    flush() {
      for (const [key, entry] of dedupe) {
        if (entry.count > 0) {
          emit("warn", "browser tunnel repeated", { key, repeated: entry.count })
        }
      }

      dedupe.clear()
    },
  }
}
