import { describe, expect, test } from "bun:test"
import { normalizeSettingsUrl, windowBootstrapArgument, windowBootstrapFromArguments } from "./window-bootstrap"

describe("window bootstrap", () => {
  test("round-trips through argv and keeps unknown values absent", () => {
    const bootstrap = { id: "win a/b ü", firstLaunchPending: false, packaged: true }
    expect(windowBootstrapFromArguments(["electron", windowBootstrapArgument(bootstrap)])).toEqual(bootstrap)

    const settings = {
      id: "settings",
      kind: "settings" as const,
      initialUrl: "/settings?tab=appearance",
      firstLaunchPending: false,
      packaged: true,
    }

    expect(windowBootstrapFromArguments(["electron", windowBootstrapArgument(settings)])).toEqual(settings)
    // Absent means "ask over IPC", so a value must not appear on the way through.
    expect(windowBootstrapFromArguments([windowBootstrapArgument({ id: "x" })])).toEqual({ id: "x" })
    expect(() => windowBootstrapFromArguments(["electron"])).toThrow("Window bootstrap argument not found")
  })

  test("normalizes settings window URLs to /settings paths", () => {
    expect(normalizeSettingsUrl("/settings")).toBe("/settings")
    expect(normalizeSettingsUrl("/settings?tab=appearance&server=local")).toBe("/settings?tab=appearance&server=local")
    expect(normalizeSettingsUrl("/settings#hash")).toBe("/settings")
    expect(normalizeSettingsUrl("/")).toBe("/settings")
    expect(normalizeSettingsUrl("/server/local/session/abc")).toBe("/settings")
    expect(normalizeSettingsUrl("/settings/extra")).toBe("/settings")
    expect(normalizeSettingsUrl("//evil.com/settings")).toBe("/settings")
    expect(normalizeSettingsUrl("https://evil.com/settings?tab=general")).toBe("/settings")
  })
})
