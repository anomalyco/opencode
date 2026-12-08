import { createEffect, createMemo, createSignal, on, onCleanup, untrack } from "solid-js"
import { Schema } from "effect"
import { isSessionNotFoundError, type JsonValue, type SessionInfo } from "@opencode/client/promise"
import type { ServerSDK } from "@/runtime/server/client"
import type { Data } from "@opencode/client/solid"
import { usePlatform } from "@/runtime/platform/platform"
import { useLanguage } from "@/runtime/i18n/language"
import type en from "@/runtime/i18n/en"
import { projectSettingsKey, useSettings } from "@/settings/model"
import { Persist, persisted, removePersisted } from "@/runtime/persistence/storage"
import { Persistence } from "@/runtime/persistence/schema"
import { playSoundById } from "@/shell/notifications/sound"
import type { createNotificationCoordinator } from "@/shell/notifications/coordinator"
import { ServerConnection } from "@/runtime/server/registry"
import { sessionIDHasOpenTab, useTabs } from "@/shell/tabs/tabs"
import { useServer } from "@/runtime/server/current"
import { uuid } from "@opencode/util/uuid"
import {
  INITIAL_LEGACY_MIGRATION_STATE,
  INITIAL_VIEW_REPORT_STATE,
  isSessionUnread,
  selectLegacyHiddenReports,
  selectSessionUnread,
  transitionLegacyMigration,
  transitionViewReport,
  type LegacyMigrationEvent,
  type LegacyViewReport,
  type ViewReportEvent,
  type ViewReportState,
} from "@/shell/notifications/machine"
import {
  INITIAL_SESSION_PHASE_STATE,
  transitionSessionPhase,
  type SessionPhaseEvent,
  type SessionPhaseState,
} from "@/shell/notifications/session-phase-machine"
import type { AnnouncementPriority } from "@/shell/notifications/announcement-machine"
import type { QueueStatus } from "@/composer/adapter"
import { sessionTabTitle } from "@/shell/titlebar/tab-title"

type NotificationTabs = Pick<ReturnType<typeof useTabs>, "addSessionTab" | "rememberSessionRoute" | "select">

const BIDI_CONTROLS = /[\u202A-\u202E\u2066-\u2069]/g

// A run starting or ending makes the group's queued progress status stale.
const STALE_ACTIVITY_EVENTS: ReadonlySet<SessionPhaseEvent["type"]> = new Set([
  "execution.started",
  "execution.ended",
  "session.deleted",
])

// How a shell command that ended without exiting on its own is reported; one that exited is judged by its code.
const shellEndings = { timeout: "shellTimedOut", killed: "shellStopped" } as const

// The events that report what a running response is doing.
const progressEvents = {
  "session.step.started": "step.started",
  "session.text.started": "text.started",
  "session.reasoning.started": "reasoning.started",
  "session.tool.called": "tool.called",
} as const

// The kinds a form request is announced under; "form" names one without a recognised kind.
const FORM_KINDS = ["question", "mcp-elicitation", "websearch.provider", "form"] as const

type FormKind = (typeof FORM_KINDS)[number]

/** A form's kind, which the server leaves free-form in `metadata.kind`, narrowed once for everything that announces it. */
export const formKind = (value: JsonValue | undefined): FormKind => FORM_KINDS.find((kind) => kind === value) ?? "form"

// Names a request's announcement. The composer announces a request it shows under the same name, so the two never
// speak for one request twice.
const requestKey = (kind: "permission" | FormKind, requestID: string) => `${kind}:${requestID}`

// What a request waits for, which names its wording: an approval for a permission, an answer for any form.
const waitingFor = (kind: "permission" | FormKind) => (kind === "permission" ? "waitingApproval" : "waitingAnswer")

const requestTitles = {
  permission: "notification.permission.title",
  question: "notification.question.title",
  "mcp-elicitation": "notification.elicitation.title",
  "websearch.provider": "notification.permission.title",
} as const

type AnnouncementKey = Extract<keyof typeof en, `session.announcement.${string}`>

// The wording for the session the user is in, the parent of the subagent shown, and a session in another tab.
const baseKeys = <Name extends string>(name: Name) =>
  ({
    active: `session.announcement.${name}`,
    parent: `session.announcement.parent.${name}`,
    background: `session.announcement.background.${name}`,
  }) as const

// The same, plus wording for a subagent in the shown session's tree, for statuses that are worth speaking there.
const scopedKeys = <Name extends string>(name: Name) =>
  ({ ...baseKeys(name), context: `session.announcement.context.${name}` }) as const

export function openNotificationSession(tabs: NotificationTabs, server: ServerConnection.Key, sessionID: string) {
  const tab = tabs.addSessionTab({ server, sessionId: sessionID })

  if (tab.type !== "session") return
  tabs.rememberSessionRoute(tab, sessionID)
  tabs.select(tab)
}

// Only direct children: a grandchild reports to its own parent, so waiting on it could mean no sound at all. Running
// shells don't count, or a session with a dev server running would never play one.
function hasRunningChild(data: Data, sessionID: string) {
  return data.session
    .family(sessionID)
    .some(
      (child) =>
        child !== sessionID &&
        data.session.get(child)?.parentID === sessionID &&
        data.session.status(child) === "running",
    )
}

// What a request asks, for the notification's second line: the permission's action and what it acts on, or the
// form's title. The server's own words, not app copy.
function requestDetail(data: Data, kind: keyof typeof requestTitles, sessionID: string, requestID: string) {
  if (kind !== "permission") return data.session.form.list(sessionID)?.find((form) => form.id === requestID)?.title

  const request = data.session.permission.list(sessionID)?.find((item) => item.id === requestID)

  if (!request) return

  // A request record without resources still says what it asks: its action.
  const resources = request.resources ?? []

  return resources.length ? `${request.action}: ${resources.join(", ")}` : request.action
}

// The list Desktop kept before unread state moved to the server. Until its viewed state reaches the server, unread
// state still honours it, so sessions read here don't light up while the server catches up.
const LegacyNotificationStore = Persistence.struct({
  list: Schema.optional(
    Persistence.array(Persistence.struct({ session: Schema.optional(Schema.String), viewed: Schema.Boolean })),
  ),
  // When this client first found the list. Sessions that went idle later are new, whatever the list says.
  started: Schema.optional(Schema.Finite),
})

const LEGACY_MIGRATION_PAGE = 200

const LEGACY_MIGRATION_CONCURRENCY = 4

// Manual unread is client-local: the server's viewed watermark can only move forwards.
const ManualUnreadStore = Persistence.struct({ sessions: Persistence.array(Schema.String) })

export function createServerNotificationState(input: {
  sdk: ServerSDK
  data: Data
  key: ServerConnection.Key
  coordinator: ReturnType<typeof createNotificationCoordinator>
  activeSession: () => string | undefined
  announcementEnabled: (sessionID: string) => boolean
  muted: (sessionID: string) => boolean
  /** The server is hidden, so it plays no sounds and shows no notifications. */
  hidden?: () => boolean
  preferencesLoaded?: Promise<unknown>
}) {
  const platform = usePlatform()
  const settings = useSettings()
  const language = useLanguage()
  const tabs = useTabs()
  const serverHidden = () => input.hidden?.() ?? false
  const disposed = { value: false }
  const connected = createMemo(() => input.sdk.connection.status() === "connected")
  let phases: SessionPhaseState = INITIAL_SESSION_PHASE_STATE

  const rootSession = (sessionID: string) => input.data.session.root(sessionID)

  // The title the tab and sidebar show, fallback included. Titles are free text, so stray direction controls are
  // dropped and the rest is isolated: its direction can't reorder the surrounding sentence.
  const sessionLabel = (sessionID: string) => {
    const fallback = language.t("session.tab.session")
    const title = sessionTabTitle(input.data.session.get(sessionID)?.title, fallback)

    return `\u2068${title.replace(BIDI_CONTROLS, "").replace(/\s+/g, " ").trim() || fallback}\u2069`
  }

  const scope = (sessionID: string) => {
    const active = input.activeSession()

    if (active === sessionID) return "active"

    if (!active || rootSession(active) !== rootSession(sessionID)) return "background"

    return rootSession(sessionID) === sessionID ? "parent" : "context"
  }

  const eventKey = (eventID: string) => `${input.key}\0${eventID}`
  const groupKey = (sessionID: string) => eventKey(rootSession(sessionID))

  const requestAnnouncementID = (kind: "permission" | FormKind, requestID: string) =>
    eventKey(requestKey(kind, requestID))

  // Outside the shown session, the root is named: it is the only title a tab or sidebar entry shows.
  // A status with no wording for a scope is not spoken there.
  function sessionText(
    sessionID: string,
    keys: Record<"active" | "context" | "parent" | "background", AnnouncementKey>,
  ): string
  function sessionText(
    sessionID: string,
    keys: Record<"active" | "parent" | "background", AnnouncementKey>,
  ): string | undefined
  function sessionText(
    sessionID: string,
    keys: Record<"active" | "parent" | "background", AnnouncementKey> & { context?: AnnouncementKey },
  ) {
    const where = scope(sessionID)
    const key = keys[where]

    if (!key) return undefined

    if (where === "active") return language.t(key)

    return language.t(key, { title: sessionLabel(rootSession(sessionID)) })
  }

  // A session in another tab is spoken for only while that tab is open.
  const inBackgroundWithoutTab = (sessionID: string, tab = sessionID) =>
    scope(sessionID) === "background" && !sessionIDHasOpenTab(tabs.store, input.key, tab)

  const announce = (
    sessionID: string,
    eventID: string,
    text: string,
    priority: AnnouncementPriority,
    options: { cancelOnOutcome?: boolean } = {},
  ) => {
    if (!input.announcementEnabled(sessionID) || serverHidden()) return false

    return input.coordinator.announce({
      id: eventKey(eventID),
      text,
      priority,
      group: groupKey(sessionID),
      cancelOnOutcome: options.cancelOnOutcome,
    })
  }

  const applyPhaseEvent = (event: SessionPhaseEvent, eventID: string) => {
    const result = transitionSessionPhase(phases, event)
    phases = result.state

    if (STALE_ACTIVITY_EVENTS.has(event.type))
      input.coordinator.discardGroupAnnouncements(groupKey(event.sessionID), "activity")

    if (!result.phase || event.type === "shell.ended") return result

    const root = rootSession(event.sessionID)

    if (inBackgroundWithoutTab(event.sessionID, root) || !input.data.session.get(root)) return result

    // A subagent's own phases are not spoken in the shown tree: the parent already says it is working on it.
    const text = sessionText(event.sessionID, baseKeys(result.phase))

    if (text) announce(event.sessionID, eventID, text, "activity")

    return result
  }

  // Whether the outcome follows a response the user was given status for. A failure or a stop also counts when this
  // client saw the run start, since it is worth hearing even if no model step began.
  const resolveOutcome = (
    sessionID: string,
    eventID: string,
    options: { endedEarly?: boolean; resumes?: boolean } = {},
  ) => {
    const result = transitionSessionPhase(phases, {
      type: "execution.outcome.resolved",
      sessionID,
      eventID,
      resumes: options.resumes,
    })

    phases = result.state

    return !!result.accepted && (!!result.responseStarted || (!!options.endedEarly && !!result.observed))
  }

  createEffect(
    on(
      () => {
        const active = input.activeSession()

        return active ? groupKey(active) : undefined
      },
      (next, previous) => {
        if (previous && previous !== next) input.coordinator.cancelGroupAnnouncements(previous)
      },
    ),
  )

  createEffect(() => {
    if (connected()) return
    input.coordinator.cancelPrefixAnnouncements(eventKey(""))
    phases = INITIAL_SESSION_PHASE_STATE
  })

  const announceOutcome = (
    sessionID: string,
    eventID: string,
    outcome: "complete" | "failed" | "stopped" | "interrupted",
  ) => {
    // The shown session's tree already reports its own status, so a subagent's outcome has no wording.
    const text = sessionText(sessionID, baseKeys(outcome))

    if (text && !inBackgroundWithoutTab(sessionID)) announce(sessionID, eventID, text, "outcome")
  }

  // Per root session, so a failed report retries on its own whether or not a reactive caller is still viewing it.
  const reports = new Map<string, ViewReportState>()
  const reportTimers = new Map<string, ReturnType<typeof setTimeout>>()

  const dispatchView = (root: string, event: ViewReportEvent) => {
    const result = transitionViewReport(reports.get(root) ?? INITIAL_VIEW_REPORT_STATE, event)

    reports.set(root, result.state)
    result.effects.forEach((effect) => {
      if (effect.type === "forget") {
        input.data.session.forget(root)

        return
      }

      clearTimeout(reportTimers.get(root))
      reportTimers.delete(root)

      if (effect.type === "send.cancel") return

      if (effect.delayMs === 0) {
        sendView(root, effect)

        return
      }

      reportTimers.set(
        root,
        setTimeout(() => {
          reportTimers.delete(root)
          sendView(root, effect)
        }, effect.delayMs),
      )
    })
  }

  const sendView = (root: string, effect: { idle: number; attempt: number }) =>
    void input.sdk.api.session.view({ sessionID: root, idle: effect.idle }).then(
      () => dispatchView(root, { type: "report.succeeded", attempt: effect.attempt }),
      (error) =>
        dispatchView(root, { type: "report.failed", attempt: effect.attempt, notFound: isSessionNotFoundError(error) }),
    )

  const legacyTarget = Persist.serverGlobal(input.sdk.scope, "notification")
  const [legacy, setLegacy, , legacyReady] = persisted(legacyTarget, LegacyNotificationStore, {}, platform)

  const [manual, setManual, , manualReady] = persisted(
    Persist.serverGlobal(input.sdk.scope, "notification.manual-unread"),
    ManualUnreadStore,
    { sessions: [] },
    platform,
  )

  const manuallyUnread = createMemo(() => new Set(manual.sessions))
  const [legacyState, setLegacyState] = createSignal(INITIAL_LEGACY_MIGRATION_STATE)
  const discovered = Date.now()
  let legacyRun: AbortController | undefined

  const dispatchLegacy = (event: LegacyMigrationEvent) => {
    const previous = untrack(legacyState)
    const result = transitionLegacyMigration(previous, event)

    if (result.state !== previous) setLegacyState(result.state)
    result.effects.forEach((effect) => {
      if (effect.type === "persist.started") {
        setLegacy("started", effect.started)

        return
      }

      if (effect.type === "persist.remove") {
        removePersisted(legacyTarget, platform)

        return
      }

      legacyRun?.abort()
      legacyRun = undefined

      if (effect.type === "run.cancel") return

      const controller = new AbortController()

      const timer = setTimeout(
        () =>
          void migrateLegacy(controller.signal).then(
            () => dispatchLegacy({ type: "run.succeeded", attempt: effect.attempt }),
            () => dispatchLegacy({ type: "run.failed", attempt: effect.attempt }),
          ),
        effect.delayMs,
      )

      controller.signal.addEventListener("abort", () => clearTimeout(timer))
      legacyRun = controller
    })
  }

  // Carry the old list's viewed state to the server in the background: page through every root session and report
  // the ones the server has unread but this client shows read. Then delete the list. Reports already made are
  // skipped on a retry because the server then has them read.
  const migrateLegacy = async (signal: AbortSignal) => {
    let cursor: string | undefined

    for (;;) {
      const page = await input.sdk.api.session.list({
        limit: LEGACY_MIGRATION_PAGE,
        order: "desc",
        parentID: null,
        cursor,
      })

      const hidden = selectLegacyHiddenReports(untrack(legacyState), page.data)
      const settled: PromiseSettledResult<LegacyViewReport>[] = []

      for (let index = 0; index < hidden.length; index += LEGACY_MIGRATION_CONCURRENCY) {
        if (signal.aborted || settled.some((result) => result.status === "rejected")) break

        settled.push(
          ...(await Promise.allSettled(
            hidden
              .slice(index, index + LEGACY_MIGRATION_CONCURRENCY)
              .map((report) => input.sdk.api.session.view(report).then(() => report)),
          )),
        )
      }

      dispatchLegacy({
        type: "sessions.reported",
        reports: settled.flatMap((result) => (result.status === "fulfilled" ? [result.value] : [])),
      })

      const failure = settled.find((result): result is PromiseRejectedResult => result.status === "rejected")

      if (failure) throw failure.reason

      if (signal.aborted || page.data.length === 0 || !page.cursor.next) return
      cursor = page.cursor.next
    }
  }

  const hydrateLegacy = () =>
    untrack(() =>
      dispatchLegacy({
        type: "hydrated",
        list: legacy.list,
        started: legacy.started,
        now: discovered,
        connected: connected(),
      }),
    )

  // localStorage reads the old list at once; hydrate now so unread state is right before the first effect runs.
  if (untrack(legacyReady)) hydrateLegacy()

  createEffect(() => {
    if (legacyReady()) hydrateLegacy()
  })

  createEffect(() => {
    const online = connected()

    dispatchLegacy({ type: "connection.changed", connected: online })

    if (online) reports.forEach((_, root) => dispatchView(root, { type: "connected" }))
  })

  const unread = (session?: Pick<SessionInfo, "id" | "time">) =>
    (!!session && manuallyUnread().has(session.id)) || selectSessionUnread(legacyState(), session)

  const updateManual = (sessionID: string, unread: boolean) => {
    const apply = () => {
      if (disposed.value || manuallyUnread().has(sessionID) === unread) return
      setManual("sessions", (sessions) =>
        unread ? [...sessions, sessionID] : sessions.filter((id) => id !== sessionID),
      )
    }

    if (manualReady()) return apply()
    void manualReady.promise?.then(apply, apply)
  }

  const roots = (directory: string) =>
    input.data.session
      .list()
      .filter(
        (session) =>
          !session.parentID && session.time.archived === undefined && session.location.directory === directory,
      )

  const view = (sessionID: string) => {
    const root = input.data.session.root(sessionID)
    const session = input.data.session.get(root)
    const idle = session?.time.idle
    platform.dismissNotification?.(sessionTag(root))

    if (idle === undefined || !isSessionUnread(session)) return
    dispatchView(root, { type: "view", idle })
  }

  // The system notification each run and request posts, so a repeat replaces it and an answer takes it back.
  const sessionTag = (sessionID: string) => `${input.key}\0session:${sessionID}`

  const requestTag = (requestID: string) => `${input.key}\0request:${requestID}`

  // Requests whose notification may still be shown, with what tells whether they still wait.
  const [shown, setShown] = createSignal<ReadonlyArray<{ readonly id: string; readonly pending: () => boolean }>>([])

  createEffect(() => {
    const answered = shown().filter((request) => !request.pending())

    if (answered.length === 0) return
    answered.forEach((request) => platform.dismissNotification?.(requestTag(request.id)))
    setShown((list) => list.filter((request) => !answered.includes(request)))
  })

  const opened = (sessionID: string) => updateManual(input.data.session.root(sessionID), false)

  const read = (sessionID: string) => {
    opened(sessionID)
    view(sessionID)
  }

  // Loading the session keeps a background completion visible in the server-derived unread state.
  const lookup = async (sessionID: string) => {
    if (input.preferencesLoaded) await input.preferencesLoaded
    const session = input.data.session.get(sessionID)

    if (session) return session

    return input.data.session
      .sync(sessionID)
      .then(() => input.data.session.get(sessionID))
      .catch(() => undefined)
  }

  const handleSessionIdle = (sessionID: string, eventID: string) => {
    // A running subagent's report wakes the session again, so it isn't done yet.
    const resumes = !serverHidden() && hasRunningChild(input.data, sessionID)

    if (serverHidden() || resumes) {
      resolveOutcome(sessionID, eventID, { resumes })

      return
    }

    void lookup(sessionID).then((session) => {
      if (disposed.value) return
      const responded = resolveOutcome(sessionID, eventID)

      if (serverHidden() || !session) return

      if (responded) announceOutcome(sessionID, eventID, "complete")

      const hasOpenTab = sessionIDHasOpenTab(tabs.store, input.key, sessionID)

      if (session.parentID) return

      if (input.muted(sessionID)) return

      if (hasOpenTab && settings.sounds.agentEnabled()) {
        void input.coordinator.sound(eventKey(eventID), () => playSoundById(settings.sounds.agent()))
      }

      if (hasOpenTab && settings.notifications.agent()) {
        void input.coordinator.system(eventKey(eventID), () =>
          platform.notify(
            language.t("notification.session.responseReady.title"),
            session.title ?? sessionID,
            () => openNotificationSession(tabs, input.key, sessionID),
            { tag: sessionTag(sessionID) },
          ),
        )
      }
    })
  }

  const handleSessionError = (sessionID: string, eventID: string) => {
    if (serverHidden()) {
      resolveOutcome(sessionID, eventID, { endedEarly: true })

      return
    }

    void lookup(sessionID).then((session) => {
      if (disposed.value) return
      const responded = resolveOutcome(sessionID, eventID, { endedEarly: true })

      if (serverHidden()) return

      if (responded) announceOutcome(sessionID, eventID, "failed")

      const hasOpenTab = sessionIDHasOpenTab(tabs.store, input.key, sessionID)

      if (session?.parentID) return

      if (input.muted(sessionID)) return

      if (hasOpenTab && settings.sounds.errorsEnabled()) {
        void input.coordinator.sound(eventKey(eventID), () => playSoundById(settings.sounds.errors()))
      }

      const description = session?.title ?? language.t("notification.session.error.fallbackDescription")

      if (hasOpenTab && settings.notifications.errors()) {
        void input.coordinator.system(eventKey(eventID), () =>
          platform.notify(
            language.t("notification.session.error.title"),
            description,
            () => openNotificationSession(tabs, input.key, sessionID),
            { tag: sessionTag(sessionID) },
          ),
        )
      }
    })
  }

  const handleRequest = async (kind: keyof typeof requestTitles, sessionID: string, requestID: string) => {
    if (serverHidden()) return

    const session = await lookup(sessionID)

    if (!session || disposed.value || serverHidden()) return

    const target = sessionIDHasOpenTab(tabs.store, input.key, sessionID)
      ? sessionID
      : input.data.session.root(sessionID)

    if (!sessionIDHasOpenTab(tabs.store, input.key, target)) return

    const category = kind === "question" || kind === "mcp-elicitation" ? "questions" : "permissions"

    const waiting = () => {
      if (disposed.value) return false

      if (kind !== "permission")
        return input.data.session.form.list(sessionID)?.some((form) => form.id === requestID) ?? false

      const request = input.data.session.permission.list(sessionID)?.find((item) => item.id === requestID)

      if (!request) return false

      return (
        request.metadata?.required === true ||
        !settings.permissions.autoApproves(projectSettingsKey(input.sdk.scope, session.projectID))
      )
    }

    // Muting silences sounds and system notifications, and withdraws any already shown. The spoken status stays.
    const pending = () => waiting() && !input.muted(sessionID) && !input.muted(input.data.session.root(sessionID))

    if (!waiting()) return

    announce(sessionID, requestKey(kind, requestID), sessionText(sessionID, scopedKeys(waitingFor(kind))), "action", {
      cancelOnOutcome: true,
    })

    if (!pending()) return

    const key = requestAnnouncementID(kind, requestID)

    if (settings.sounds[`${category}Enabled`]()) {
      void input.coordinator.sound(key, () => {
        if (pending()) return playSoundById(settings.sounds[category]())
      })
    }

    if (!settings.notifications[category]()) return

    void input.coordinator.system(key, () => {
      if (!pending()) return
      setShown((list) => [
        ...list.filter((request) => request.id !== requestID),
        { id: requestID, pending: () => !!pending() },
      ])
      void platform.requestAttention?.().catch(() => undefined)

      return platform.notify(
        language.t(requestTitles[kind]),
        session.title ?? sessionID,
        () => openNotificationSession(tabs, input.key, target),
        { tag: requestTag(requestID), detail: requestDetail(input.data, kind, sessionID, requestID) },
      )
    })
  }

  const unsub = input.sdk.event.listen((event) => {
    if (event.type === "session.deleted") {
      updateManual(event.data.sessionID, false)
      applyPhaseEvent({ type: "session.deleted", sessionID: event.data.sessionID }, event.id)

      return
    }

    if (event.type === "permission.replied") {
      input.coordinator.cancelAnnouncement(requestAnnouncementID("permission", event.data.requestID))

      return
    }

    if (event.type === "form.replied" || event.type === "form.cancelled") {
      // The replied event doesn't say which kind of form it was, so withdraw under each kind a form is announced as.
      FORM_KINDS.forEach((kind) => input.coordinator.cancelAnnouncement(requestAnnouncementID(kind, event.data.id)))

      return
    }

    if (event.type === "session.inbox.enqueued") {
      applyPhaseEvent(
        {
          type: "input.enqueued",
          sessionID: event.data.sessionID,
          inputID: event.data.inboxID,
          response: event.data.item.type === "user" || event.data.item.type === "synthetic",
          user: event.data.item.type === "user",
        },
        event.id,
      )

      return
    }

    if (event.type === "session.inbox.delivered" || event.type === "session.inbox.cancelled") {
      applyPhaseEvent(
        {
          type: event.type === "session.inbox.delivered" ? "input.delivered" : "input.cancelled",
          sessionID: event.data.sessionID,
          inputID: event.data.inboxID,
        },
        event.id,
      )

      return
    }

    if (event.type === "session.execution.started") {
      applyPhaseEvent({ type: "execution.started", sessionID: event.data.sessionID, eventID: event.id }, event.id)

      return
    }

    if (
      event.type === "session.step.started" ||
      event.type === "session.text.started" ||
      event.type === "session.reasoning.started" ||
      event.type === "session.tool.called"
    ) {
      applyPhaseEvent({ type: progressEvents[event.type], sessionID: event.data.sessionID }, event.id)

      return
    }

    if (event.type === "session.shell.started") {
      applyPhaseEvent(
        { type: "shell.started", sessionID: event.data.sessionID, shellID: event.data.shell.id },
        event.id,
      )

      return
    }

    if (event.type === "session.shell.ended") {
      const sessionID = event.data.sessionID

      if (!applyPhaseEvent({ type: "shell.ended", sessionID, shellID: event.data.shell.id }, event.id).accepted) return

      const ended = event.data.shell.status

      const status =
        ended === "timeout" || ended === "killed"
          ? shellEndings[ended]
          : event.data.shell.exit === 0
            ? "shellComplete"
            : "shellFailed"

      if (inBackgroundWithoutTab(sessionID)) return

      announce(sessionID, event.id, sessionText(sessionID, scopedKeys(status)), "result")

      return
    }

    if (event.type === "permission.asked") {
      void handleRequest("permission", event.data.sessionID, event.data.id)

      return
    }

    if (event.type === "form.created") {
      const kind = formKind(event.data.form.metadata?.kind)

      if (kind !== "form") void handleRequest(kind, event.data.form.sessionID, event.data.form.id)

      return
    }

    if (
      event.type === "session.execution.failed" ||
      event.type === "session.execution.succeeded" ||
      event.type === "session.execution.interrupted"
    ) {
      const sessionID = event.data.sessionID
      applyPhaseEvent({ type: "execution.ended", sessionID, eventID: event.id }, event.id)

      if (event.type === "session.execution.failed") handleSessionError(sessionID, event.id)

      if (event.type === "session.execution.succeeded") handleSessionIdle(sessionID, event.id)

      // A shutdown is silent: the connection is dropping, the run resumes on restart, and that start is announced.
      // Nothing emits "superseded" yet, so it has no wording.
      if (event.type === "session.execution.interrupted" && resolveOutcome(sessionID, event.id, { endedEarly: true })) {
        if (event.data.reason === "user") announceOutcome(sessionID, event.id, "stopped")

        if (event.data.reason === "inactivity") announceOutcome(sessionID, event.id, "interrupted")
      }
    }
  })

  onCleanup(() => {
    disposed.value = true
    unsub()
    dispatchLegacy({ type: "disposed" })
    reports.forEach((_, root) => dispatchView(root, { type: "disposed" }))
  })

  return {
    announcement: {
      enabled: (sessionID?: string) => !!sessionID && input.announcementEnabled(sessionID),
      /** Announces a change the user made to the prompt queue. Status only, never the prompt. */
      queue(sessionID: string, status: QueueStatus) {
        announce(sessionID, `status:${uuid()}`, language.t(`session.announcement.${status}`), "action")
      },
      /** Announces a stop request, which the end of the response withdraws, or that stopping failed. */
      stop(sessionID: string, status: "requested" | "failed") {
        const requested = status === "requested"

        announce(
          sessionID,
          `status:${uuid()}`,
          language.t(requested ? "session.announcement.stopping" : "session.announcement.stopFailed"),
          requested ? "action" : "outcome",
          { cancelOnOutcome: requested },
        )
      },
      /** Announces that a shown session waits on a request, and returns a function that withdraws it. */
      request(sessionID: string, kind: "permission" | FormKind, requestID: string) {
        announce(
          sessionID,
          requestKey(kind, requestID),
          language.t(`session.announcement.${waitingFor(kind)}`),
          "action",
          {
            cancelOnOutcome: true,
          },
        )

        return () => input.coordinator.cancelAnnouncement(requestAnnouncementID(kind, requestID))
      },
    },
    session: {
      ready: manualReady,
      /**
       * Whether the session's root has an execution result no client has viewed yet. `snapshot` stands in for a root
       * session that isn't loaded, such as a row from the fetched home index.
       */
      unread(sessionID: string, snapshot?: SessionInfo) {
        return unread(input.data.session.get(input.data.session.root(sessionID)) ?? snapshot)
      },
      manuallyUnread(sessionID: string) {
        return manuallyUnread().has(input.data.session.root(sessionID))
      },
      /** Reports the session's latest idle transition to the server as viewed. */
      markViewed: view,
      opened,
      markRead: read,
      markUnread(sessionID: string) {
        updateManual(input.data.session.root(sessionID), true)
      },
    },
    project: {
      hasUnread(directory: string) {
        return roots(directory).some((session) => unread(session))
      },
      markViewed(directory: string) {
        roots(directory).forEach((session) => read(session.id))
      },
    },
  }
}

export const useNotification = () => {
  const server = useServer()

  return server.ctx.notification
}
