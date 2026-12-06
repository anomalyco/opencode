import type { SessionInfo } from "@opencode/client/promise"
import { isFallbackTitle } from "@opencode/util/session-title-fallback"
import type { useLanguage } from "@/runtime/i18n/language"

const pattern = /^(New session|Child session) - \d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/

export function sessionLabel(
  session: Pick<SessionInfo, "title" | "parentID">,
  language: ReturnType<typeof useLanguage>,
) {
  if (session.title && !isFallbackTitle(session.title)) return session.title

  return language.t(session.parentID ? "session.child.untitled" : "command.session.new")
}

export function sessionTitle(title?: string) {
  if (!title) return title
  const match = title.match(pattern)

  return match?.[1] ?? title
}
