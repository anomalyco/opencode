import { expect, test } from "bun:test"
import { dict as en } from "@/runtime/i18n/en"
import { dict as zh } from "@/runtime/i18n/zh"
import { sessionLabel } from "./title"

// SAFETY: sessionLabel reads only the language's t(), which falls back to English like the real one.
const language = (dict: Partial<Record<keyof typeof en, string>>) =>
  ({ t: (key: keyof typeof en) => dict[key] ?? en[key] }) as Parameters<typeof sessionLabel>[1]

test.each([
  ["en", {}, "New session", en],
  ["en", { title: "", parentID: "ses_parent" }, "Child session", en],
  ["en", { title: "New session - 2026-07-30T18:45:03.662Z" }, "New session", en],
  ["zh", { title: "Generated title" }, "Generated title", zh],
  ["zh", {}, "新建会话", zh],
  ["zh", { title: "New session - 2026-07-30T18:45:03.662Z" }, "新建会话", zh],
])("%s label of %j is %p", (_locale, session, expected, dict) => {
  expect(sessionLabel(session, language(dict))).toBe(expected)
})
