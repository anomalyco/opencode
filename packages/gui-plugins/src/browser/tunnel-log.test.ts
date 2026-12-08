import { afterEach, describe, expect, setSystemTime, test } from "bun:test"
import { createTunnelLog, safeTunnelCause } from "./tunnel-log"
import { TunnelUpgradeError } from "./tunnel-client"

afterEach(() => {
  setSystemTime()
})

describe("tunnel-log privacy redaction and repeat collapsing", () => {
  test("never leaks paths, tickets, or query strings from adversarial errors", () => {
    const entries: Array<{
      readonly level: string
      readonly message: string
      readonly data: Readonly<Record<string, string | number | boolean | undefined>>
    }> = []

    const log = createTunnelLog(
      (level, message, data) => entries.push({ level, message, data }),
      "https://opencode.example/path?token=secret",
    )

    const hostile = new Error(
      "POST /api/rpc/experimental.browser/tunnel.ticket?location%5Bdirectory%5D=%2FUsers%2Falice%2Fsecret&ticket=tkt_123 failed",
    )

    const upgradeErr = new TunnelUpgradeError("transport", hostile.message, 502)

    expect(safeTunnelCause(upgradeErr)).toBe("transport_http_502")
    expect(safeTunnelCause(hostile)).toBe("connect_failed")

    log.prewarmRetrying(1, 1_000, upgradeErr)
    log.proxyRejected({ method: "CONNECT", host: "anoma-ly.slack.com", port: 443, mode: "failed", error: hostile })

    const serialized = JSON.stringify(entries)
    expect(serialized).not.toContain("alice")
    expect(serialized).not.toContain("tkt_123")
    expect(serialized).not.toContain("token=secret")
    expect(serialized).not.toContain("/api/rpc")
    expect(entries[0]?.data.server).toBe("https://opencode.example")
    expect(entries[1]?.data.host).toBe("anoma-ly.slack.com")
    expect(entries[1]?.data.status).toBe(502)
    expect(entries[1]?.data.mode).toBe("failed")
  })

  test("collapses repeated identical proxy rejections inside 30s and emits summary after window", () => {
    setSystemTime(new Date("2026-12-03T00:00:00.000Z"))

    const entries: Array<{
      readonly level: string
      readonly message: string
      readonly data: Readonly<Record<string, string | number | boolean | undefined>>
    }> = []

    const log = createTunnelLog((level, message, data) => entries.push({ level, message, data }), "https://opencode.example")
    const err = new TunnelUpgradeError("transport", "disconnected")

    for (let i = 0; i < 5; i += 1) {
      log.proxyRejected({ method: "CONNECT", host: "app.example", port: 443, mode: "failed", error: err })
    }

    expect(entries).toHaveLength(1)

    setSystemTime(new Date("2026-12-03T00:00:31.000Z"))
    log.proxyRejected({ method: "CONNECT", host: "app.example", port: 443, mode: "failed", error: err })

    expect(entries).toHaveLength(3)
    expect(entries[1]?.message).toBe("browser tunnel repeated")
    expect(entries[1]?.data.repeated).toBe(4)
    expect(entries[2]?.message).toBe("browser tunnel proxy rejected")
  })
})
