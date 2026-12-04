import { expect, test } from "bun:test"
import type { AutomationInfo } from "@opencode/client/promise"
import { dict } from "@/runtime/i18n/en"
import { triggerLabel } from "./format"

// SAFETY: triggerLabel reads only the language's intl() and t() for cron triggers.
const language = {
  intl: () => "en-US",
  t: (key: keyof typeof dict, params: Record<string, string | number> = {}) =>
    dict[key].replace(/\{\{(\w+)\}\}/g, (_, name: string) => String(params[name])),
} as Parameters<typeof triggerLabel>[1]

// SAFETY: triggerLabel reads only the trigger of a cron automation.
const row = (cron: string) => ({ trigger: { type: "cron", cron, tz: "UTC" }, tz: "UTC" }) as AutomationInfo

const label = (cron: string) => triggerLabel(row(cron), language)

test("labels minute lists that cover the whole hour as an interval", () => {
  expect(label("0,15,30,45 * * * *")).toBe("Every 15 minutes")
  expect(label("*/5 * * * *")).toBe("Every 5 minutes")
  expect(label("0,30 * * * *")).toBe("Every 30 minutes")
})

test("keeps the cron text when evenly spaced minutes skip part of the hour", () => {
  expect(label("0,15,30 * * * *")).toBe("0,15,30 * * * *")
  expect(label("0,20 * * * *")).toBe("0,20 * * * *")
})
