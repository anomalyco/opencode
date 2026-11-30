import type { SessionModel } from "./model"

/** Reactive session data exposed to the Jobo2 chat surface. */
export interface Jobo2ChatSession {
  id: () => string | undefined
  title: () => string | undefined
  status: () => "busy" | "idle"
  working: () => boolean
  messages: SessionModel["history"]["messages"]
}

/** Adapts the app's live SessionModel instead of maintaining separate preview-only chat state. */
export function createJobo2ChatSession(session: SessionModel): Jobo2ChatSession {
  return {
    id: session.identity.sessionID,
    title: () => session.data.info()?.title,
    status: () => session.data.status().type,
    working: session.data.working,
    messages: session.history.messages,
  }
}
