import { afterEach, beforeAll, beforeEach, expect, mock, setSystemTime, test, vi } from "bun:test"
import { createEffect, createRoot, createSignal } from "solid-js"
import { createStore } from "solid-js/store"
import { Schema } from "effect"
import type { JsonValue, OpenCodeEvent } from "@opencode/client/promise"
import { SessionEvent } from "@opencode/schema/session-event"
import type { ServerConnection } from "@/runtime/server/registry"
import { ServerScope } from "@/runtime/server/scope"
import type { Tab } from "@/shell/tabs/tabs"
import type { createNotificationCoordinator } from "@/shell/notifications/coordinator"
import type { AsyncStorage } from "@solid-primitives/storage"

type NotificationDelivery = Parameters<ReturnType<typeof createNotificationCoordinator>["system"]>[1]

// SAFETY: this is the key format `ServerConnection.key` produces for a local server.
const server = "local\nhttp://localhost:4096" as ServerConnection.Key

const session = { id: "ses_1", title: "Test session", location: { directory: "/project" } }

const alerts: string[] = []

const dismissed: string[] = []

const sounds: string[] = []

const clicks: Array<() => void> = []

const selected: string[] = []

const announcements: Array<{ id: string; text: string; priority: string; group?: string }> = []

const discardedGroups: Array<{ group: string; priority: string }> = []

const desktopStorage = new Map<string, AsyncStorage>()

const tabs = {
  store: new Array<Tab>(),
  addSessionTab: (input: { server: ServerConnection.Key; sessionId: string }) => ({
    type: "session" as const,
    ...input,
  }),
  rememberSessionRoute: () => {},
  select: (tab: Tab) => {
    if (tab.type === "session") selected.push(tab.sessionId)
  },
}

let createServerNotificationState: typeof import("@/shell/notifications/notification").createServerNotificationState

const preferences = {
  autoApprove: false,
  agent: true,
  permissions: true,
  questions: true,
  permissionsSound: true,
  questionsSound: true,
  agentSound: false,
  errorsSound: false,
}

let eventSequence = 0

const decodeSessionEvent = (type: string, data: Record<string, JsonValue>, durable = true): OpenCodeEvent => {
  eventSequence += 1
  const id = `evt_${eventSequence}`

  const event = { id, created: 0, location: session.location, type, data }

  return Schema.decodeUnknownSync(SessionEvent.All)(
    durable ? { ...event, durable: { aggregateID: session.id, seq: eventSequence, version: 1 } } : event,
  )
}

const executionStarted = (sessionID: string) => decodeSessionEvent("session.execution.started", { sessionID })

const stepStarted = (sessionID: string, started = 0, assistantMessageID = "msg_assistant") =>
  decodeSessionEvent("session.step.started", {
    sessionID,
    assistantMessageID,
    agent: "build",
    model: { id: "test-model", providerID: "test-provider" },
    started,
  })

const userInboxEnqueued = (sessionID: string, inboxID: string) =>
  decodeSessionEvent("session.inbox.enqueued", {
    sessionID,
    inboxID,
    item: { type: "user", payload: { text: "private prompt text" }, delivery: "steer" },
  })

const shell = (id: string, status: "running" | "exited", exit?: number) => {
  const fields = {
    id,
    status,
    command: "private command text",
    cwd: "/project",
    shell: "/bin/sh",
    file: "/tmp/private-output",
    metadata: {},
    time: status === "exited" ? { started: 0, completed: 1 } : { started: 0 },
  }

  return exit === undefined ? fields : { ...fields, exit }
}

// Each test fakes only the parts of the SDK, data store and coordinator that the notification state reads.
const createState = (input: {
  sdk: object
  data: object
  coordinator: object
  muted?: (id: string) => boolean
  activeSession?: () => string | undefined
  announcementEnabled?: (id: string) => boolean
  preferencesLoaded?: Promise<unknown>
}) =>
  // SAFETY: the fakes cover every member the notification state reaches in that test.
  createServerNotificationState({
    key: server,
    muted: () => false,
    activeSession: () => undefined,
    announcementEnabled: () => false,
    ...input,
  } as never)

beforeAll(async () => {
  // Fakes replace only the hooks this test controls. Spreading the real module keeps every other export, such as
  // projectSettingsKey, for the modules the notification state imports.
  const real = {
    platform: await import("@/runtime/platform/platform"),
    settings: await import("@/settings/model"),
    language: await import("@/runtime/i18n/language"),
    tabs: await import("@/shell/tabs/tabs"),
  }

  mock.module("@/runtime/platform/platform", () => ({
    ...real.platform,
    usePlatform: () => ({
      platform: desktopStorage.has("desktop") ? "desktop" : "web",
      windowID: "notification-test",
      storage: () => desktopStorage.get("desktop"),
      notify: async (title: string, _description?: string, onClick?: () => void) => {
        alerts.push(title)

        if (onClick) clicks.push(onClick)
      },
      dismissNotification: (tag: string) => {
        dismissed.push(tag)
      },
    }),
  }))
  // Announcements are asserted by translation key, with the session title they name. The keys are type-checked
  // against the English dictionary where they are used.
  mock.module("@/runtime/i18n/language", () => ({
    ...real.language,
    useLanguage: () => ({
      t: (key: string, params?: Record<string, string | number | boolean>) =>
        params?.title === undefined ? key : `${key}|${params.title}`,
    }),
  }))
  mock.module("@/settings/model", () => ({
    ...real.settings,
    useSettings: () => ({
      sounds: {
        agentEnabled: () => preferences.agentSound,
        errorsEnabled: () => preferences.errorsSound,
        agent: () => "alert-04",
        errors: () => "alert-03",
        permissionsEnabled: () => preferences.permissionsSound,
        permissions: () => "alert-01",
        questionsEnabled: () => preferences.questionsSound,
        questions: () => "alert-02",
      },
      notifications: {
        agent: () => preferences.agent,
        errors: () => true,
        permissions: () => preferences.permissions,
        questions: () => preferences.questions,
      },
      permissions: { autoApproves: () => preferences.autoApprove },
    }),
  }))
  mock.module("@/shell/tabs/tabs", () => ({ ...real.tabs, useTabs: () => tabs }))
  mock.module("@/shell/notifications/sound", () => ({
    playSoundById: async (id: string) => {
      sounds.push(id)
    },
  }))
  createServerNotificationState = (await import("@/shell/notifications/notification")).createServerNotificationState
})

beforeEach(() => {
  alerts.length = 0
  dismissed.length = 0
  sounds.length = 0
  clicks.length = 0
  selected.length = 0
  announcements.length = 0
  discardedGroups.length = 0
  tabs.store = []
  desktopStorage.clear()
  Object.assign(preferences, {
    autoApprove: false,
    agent: true,
    permissions: true,
    questions: true,
    permissionsSound: true,
    questionsSound: true,
    agentSound: false,
    errorsSound: false,
  })
})

const requests = [
  { kind: "permission", category: "permissions", title: "notification.permission.title" },
  { kind: "question", category: "questions", title: "notification.question.title" },
  { kind: "mcp-elicitation", category: "questions", title: "notification.elicitation.title" },
  { kind: "websearch.provider", category: "permissions", title: "notification.permission.title" },
] as const

test.each(
  requests.flatMap((request) =>
    [
      "enabled",
      "other category disabled",
      "notifications disabled",
      "sound disabled",
      "resolved",
      "auto approve",
      "root tab",
      "muted root",
      "no tab",
      "disposed",
    ].map((scenario) => ({ ...request, scenario })),
  ),
)("request alerts: $kind / $scenario", async (options) => {
  preferences.agent = false
  preferences.autoApprove = options.scenario === "auto approve"
  preferences[options.category] = options.scenario !== "notifications disabled"
  preferences[options.category === "questions" ? "questionsSound" : "permissionsSound"] =
    options.scenario !== "sound disabled"

  if (options.scenario === "other category disabled") {
    preferences[options.category === "questions" ? "permissions" : "questions"] = false
    preferences[options.category === "questions" ? "permissionsSound" : "questionsSound"] = false
  }

  tabs.store =
    options.scenario === "no tab"
      ? []
      : [{ type: "session", server, sessionId: options.scenario === "root tab" ? "root" : session.id }]
  const listeners = new Array<(event: OpenCodeEvent) => void>()

  const deliveries = new Array<NotificationDelivery>()

  const pending = { value: true }

  const dispose = createRoot((dispose) => {
    createState({
      muted: (id) => options.scenario === "muted root" && id === "root",
      sdk: {
        scope: ServerScope.local,
        connection: { status: () => "connected" },
        event: {
          listen: (listener: (event: OpenCodeEvent) => void) => {
            listeners.push(listener)

            return () => {}
          },
        },
      },
      data: {
        session: {
          get: () => ({ ...session, parentID: "root", projectID: "project-1" }),
          root: () => "root",
          permission: { list: () => (pending.value ? [{ id: "request-1" }] : []) },
          form: { list: () => (pending.value ? [{ id: "request-1" }] : []) },
        },
      },
      coordinator: {
        sound: async (_key: string, run: NotificationDelivery) => {
          deliveries.push(run)
        },
        system: async (_key: string, run: NotificationDelivery) => {
          deliveries.push(run)
        },
      },
    })

    return dispose
  })

  try {
    const event: OpenCodeEvent =
      options.kind === "permission"
        ? {
            id: "event-1",
            created: 0,
            location: session.location,
            type: "permission.asked",
            data: { sessionID: session.id, id: "request-1", action: "shell", resources: [], metadata: {} },
          }
        : {
            id: "event-1",
            created: 0,
            location: session.location,
            type: "form.created",
            data: {
              form: {
                sessionID: session.id,
                id: "request-1",
                title: "Input",
                fields: [{ key: "answer", type: "string", title: "Continue?" }],
                metadata: { kind: options.kind },
              },
            },
          }

    listeners.forEach((listener) => listener(event))
    await Promise.resolve()

    if (options.scenario === "resolved") pending.value = false

    if (options.scenario === "disposed") dispose()
    await Promise.all(deliveries.map((run) => run()))

    const suppressed =
      ["resolved", "disposed", "no tab", "muted root"].includes(options.scenario) ||
      (options.scenario === "auto approve" && options.kind === "permission")

    expect(alerts).toEqual(!suppressed && options.scenario !== "notifications disabled" ? [options.title] : [])
    expect(sounds).toEqual(
      !suppressed && options.scenario !== "sound disabled"
        ? [options.category === "questions" ? "alert-02" : "alert-01"]
        : [],
    )
    clicks.forEach((click) => click())
    expect(selected).toEqual(alerts.length ? [options.scenario === "root tab" ? "root" : session.id] : [])
  } finally {
    dispose()
  }
})

const cleanups = new Array<() => void>()

afterEach(() => cleanups.splice(0).forEach((cleanup) => cleanup()))

// Starts a notification state that announces into `announcements`, faking only the session data and coordinator
// members a test exercises. It is disposed after the test.
const startAnnouncing = (
  options: Omit<Parameters<typeof createState>[0], "sdk" | "data" | "coordinator"> & {
    sessionData?: object
    coordinator?: object
    connection?: () => "connected" | "disconnected"
  },
) => {
  const { sessionData, coordinator, connection, ...state } = options
  const listeners = new Array<(event: OpenCodeEvent) => void>()

  const dispose = createRoot((dispose) => {
    createState({
      announcementEnabled: () => true,
      ...state,
      sdk: {
        scope: ServerScope.local,
        connection: { status: connection ?? (() => "connected") },
        event: {
          listen: (listener: (event: OpenCodeEvent) => void) => {
            listeners.push(listener)

            return () => {}
          },
        },
      },
      data: { session: sessionData ?? {} },
      coordinator: {
        announce: (announcement: (typeof announcements)[number]) => announcements.push(announcement),
        discardGroupAnnouncements: () => {},
        ...coordinator,
      },
    })

    return dispose
  })

  cleanups.push(dispose)

  return { dispose, emit: (event: OpenCodeEvent) => listeners.forEach((listener) => listener(event)) }
}

// A shown session that is idle with nothing else faked.
const idleSession = (current: { id: string }) => ({
  get: (id: string) => (id === current.id ? current : undefined),
  root: (id: string) => id,
  family: (id: string) => [id],
  status: () => "idle",
})

test("announces response phases and completion without announcing streamed text", async () => {
  const current = { ...session, time: { idle: 1 } }

  const { emit } = startAnnouncing({
    activeSession: () => current.id,
    sessionData: idleSession(current),
    coordinator: {
      discardGroupAnnouncements: (group: string, priority: string) => discardedGroups.push({ group, priority }),
    },
  })

  emit(userInboxEnqueued(current.id, "msg_pending"))
  emit(executionStarted(current.id))
  emit(decodeSessionEvent("session.inbox.delivered", { sessionID: current.id, inboxID: "msg_pending" }))
  emit(stepStarted(current.id))
  emit(
    decodeSessionEvent("session.reasoning.started", {
      sessionID: current.id,
      assistantMessageID: "msg_assistant",
      ordinal: 0,
    }),
  )
  emit(
    decodeSessionEvent(
      "session.text.delta",
      {
        sessionID: current.id,
        assistantMessageID: "msg_assistant",
        ordinal: 0,
        delta: "private response text",
      },
      false,
    ),
  )
  emit(decodeSessionEvent("session.execution.succeeded", { sessionID: current.id }))
  await Promise.resolve()
  emit(executionStarted(current.id))
  emit(stepStarted(current.id, 1, "msg_next"))

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.responding",
    "session.announcement.thinking",
    "session.announcement.complete",
    "session.announcement.responding",
  ])
  expect(discardedGroups).not.toContainEqual({ group: `${server}\0ses_1`, priority: "outcome" })
  expect(announcements.some(({ text }) => text.includes("private response text"))).toBe(false)
})

test("announces shell status without command contents and ignores control-only completion", async () => {
  const current = { ...session, time: { idle: 1 } }
  const { emit } = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  emit(
    decodeSessionEvent("session.inbox.enqueued", {
      sessionID: current.id,
      inboxID: "msg_compaction",
      item: { type: "compaction", payload: {}, delivery: "steer" },
    }),
  )
  emit(executionStarted(current.id))
  emit(decodeSessionEvent("session.inbox.delivered", { sessionID: current.id, inboxID: "msg_compaction" }))
  emit(decodeSessionEvent("session.execution.succeeded", { sessionID: current.id }))
  await Promise.resolve()
  expect(announcements).toHaveLength(0)

  emit(userInboxEnqueued(current.id, "msg_user"))
  emit(executionStarted(current.id))
  emit(decodeSessionEvent("session.inbox.delivered", { sessionID: current.id, inboxID: "msg_user" }))
  emit(stepStarted(current.id, 1))
  emit(
    decodeSessionEvent("session.shell.started", {
      sessionID: current.id,
      shell: shell("sh_old", "running"),
    }),
  )
  emit(
    decodeSessionEvent("session.shell.started", {
      sessionID: current.id,
      shell: shell("sh_current", "running"),
    }),
  )
  emit(
    decodeSessionEvent("session.shell.ended", {
      sessionID: current.id,
      shell: shell("sh_old", "exited", 0),
      output: { output: "private shell output", cursor: 0, size: 19, truncated: false },
    }),
  )
  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.responding",
    "session.announcement.shell",
    "session.announcement.shell",
  ])

  emit(
    decodeSessionEvent("session.shell.ended", {
      sessionID: current.id,
      shell: shell("sh_current", "exited", 0),
      output: { output: "private shell output", cursor: 0, size: 19, truncated: false },
    }),
  )
  emit(decodeSessionEvent("session.execution.succeeded", { sessionID: current.id }))
  await Promise.resolve()

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.responding",
    "session.announcement.shell",
    "session.announcement.shell",
    "session.announcement.shellComplete",
    "session.announcement.complete",
  ])
  expect(announcements.some(({ text }) => text.includes("private"))).toBe(false)
})

test("announces failure after input delivery before the first model step", async () => {
  const current = { ...session, time: { idle: 1 } }
  const { emit } = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  emit(userInboxEnqueued(current.id, "msg_user"))
  emit(executionStarted(current.id))
  emit(decodeSessionEvent("session.inbox.delivered", { sessionID: current.id, inboxID: "msg_user" }))
  emit(
    decodeSessionEvent("session.execution.failed", {
      sessionID: current.id,
      error: { type: "test", message: "private error details" },
    }),
  )
  await Promise.resolve()

  expect(announcements.map(({ text }) => text)).toEqual(["session.announcement.failed"])
  expect(announcements.some(({ text }) => text.includes("private"))).toBe(false)
})

test("announces a failure of a run it saw start even when the enqueue was missed", async () => {
  const current = { ...session, time: { idle: 1 } }
  const run = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  run.emit(executionStarted(current.id))
  run.emit(
    decodeSessionEvent("session.execution.failed", {
      sessionID: current.id,
      error: { type: "test", message: "private error details" },
    }),
  )
  await Promise.resolve()

  expect(announcements.map(({ text }) => text)).toEqual(["session.announcement.failed"])
})

test("stays silent about the end of a run it joined after the start", async () => {
  const current = { ...session, time: { idle: 1 } }
  const run = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  run.emit(
    decodeSessionEvent("session.execution.failed", {
      sessionID: current.id,
      error: { type: "test", message: "private error details" },
    }),
  )
  await Promise.resolve()

  expect(announcements).toEqual([])
})

test("announces a stop the user asked for but not a shutdown", async () => {
  const current = { ...session, time: { idle: 1 } }
  const run = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  const respond = () => {
    run.emit(executionStarted(current.id))
    run.emit(stepStarted(current.id))
  }

  respond()
  run.emit(decodeSessionEvent("session.execution.interrupted", { sessionID: current.id, reason: "shutdown" }))
  respond()
  run.emit(decodeSessionEvent("session.execution.interrupted", { sessionID: current.id, reason: "user" }))
  await Promise.resolve()

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.responding",
    "session.announcement.responding",
    "session.announcement.stopped",
  ])
})

test("announces a stop of a run it saw start even before any model step", async () => {
  const current = { ...session, time: { idle: 1 } }
  const run = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  run.emit(executionStarted(current.id))
  run.emit(decodeSessionEvent("session.execution.interrupted", { sessionID: current.id, reason: "user" }))
  await Promise.resolve()

  expect(announcements.map(({ text }) => text)).toEqual(["session.announcement.stopped"])
})

test("does not announce responding again when a subagent's report wakes the parent for the same work", () => {
  const parent = { ...session, id: "ses_parent", time: { idle: 1 } }
  const child = { ...session, id: "ses_child", title: "Subagent", parentID: parent.id }

  const run = startAnnouncing({
    activeSession: () => parent.id,
    sessionData: {
      get: (id: string) => (id === parent.id ? parent : id === child.id ? child : undefined),
      root: (id: string) => (id === child.id ? parent.id : id),
      family: (id: string) => (id === parent.id ? [parent.id, child.id] : [id]),
      status: (id: string) => (id === child.id ? "running" : "idle"),
    },
  })

  const text = () => announcements.map((announcement) => announcement.text)

  run.emit(executionStarted(parent.id))
  run.emit(
    decodeSessionEvent("session.tool.called", {
      sessionID: parent.id,
      assistantMessageID: "msg_a",
      id: "call_1",
      input: {},
      executed: false,
    }),
  )
  expect(text()).toEqual(["session.announcement.tool"])

  run.emit(decodeSessionEvent("session.execution.succeeded", { sessionID: parent.id }))
  run.emit(executionStarted(parent.id))
  run.emit(stepStarted(parent.id, 1, "msg_b"))

  expect(text()).toEqual(["session.announcement.tool"])
})

test("announces a shell result so later status does not replace it", () => {
  const current = { ...session, time: { idle: 1 } }
  const run = startAnnouncing({ activeSession: () => current.id, sessionData: idleSession(current) })

  run.emit(decodeSessionEvent("session.shell.started", { sessionID: current.id, shell: shell("sh_1", "running") }))
  run.emit(
    decodeSessionEvent("session.shell.ended", {
      sessionID: current.id,
      shell: shell("sh_1", "exited", 1),
      output: { output: "private shell output", cursor: 0, size: 19, truncated: false },
    }),
  )

  expect(announcements.map(({ text, priority }) => [text, priority])).toEqual([
    ["session.announcement.shell", "activity"],
    ["session.announcement.shellFailed", "result"],
  ])
})

test("keeps direction controls and line breaks in a session title out of the spoken name", async () => {
  const root = { ...session, id: "ses_titled_root", title: "Fix \u202Elogin\u2069\nbug", time: { idle: 1 } }
  const child = { ...session, id: "ses_titled_child", parentID: root.id, title: "Child" }
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => "another-session",
    sessionData: {
      get: (id: string) => (id === root.id ? root : id === child.id ? child : undefined),
      root: (id: string) => (id === child.id ? root.id : id),
      family: (id: string) => [id],
      status: () => "running",
    },
  })

  emit(
    decodeSessionEvent("session.reasoning.started", {
      sessionID: child.id,
      assistantMessageID: "msg_assistant",
      ordinal: 0,
    }),
  )

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.background.thinking|\u2068Fix login bug\u2069",
  ])
})

test.each(["session.execution.succeeded", "session.execution.failed"] as const)(
  "ignores a delayed %s lookup after the session restarts",
  async (type) => {
    const current = { ...session, time: { idle: 1 } }
    let resolvePreferences!: () => void
    const preferencesLoaded = new Promise<void>((resolve) => (resolvePreferences = resolve))

    const { emit } = startAnnouncing({
      activeSession: () => current.id,
      preferencesLoaded,
      sessionData: idleSession(current),
    })

    emit(executionStarted(current.id))
    emit(stepStarted(current.id, 0, "msg_old"))
    emit(
      decodeSessionEvent(
        type,
        type === "session.execution.failed"
          ? { sessionID: current.id, error: { type: "test", message: "Failed" } }
          : { sessionID: current.id },
      ),
    )
    emit(executionStarted(current.id))
    emit(stepStarted(current.id, 1, "msg_new"))

    resolvePreferences()
    await preferencesLoaded
    await Promise.resolve()

    expect(announcements.map(({ text }) => text)).toEqual([
      "session.announcement.responding",
      "session.announcement.responding",
    ])
  },
)

test("names a background session by its root session title", async () => {
  const root = { ...session, id: "background-root", time: { idle: 1 } }
  const child = { ...session, id: "background-child", title: "Subagent task", parentID: root.id }
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => "another-session",
    sessionData: {
      get: (id: string) => (id === root.id ? root : id === child.id ? child : undefined),
      root: (id: string) => (id === child.id ? root.id : id),
      family: (id: string) => [id],
      status: () => "running",
    },
    coordinator: {
      cancelGroupAnnouncements: () => {},
      cancelPrefixAnnouncements: () => {},
    },
  })

  const base = { created: 0, location: session.location }

  emit({
    ...base,
    id: "background-child-start",
    type: "session.execution.started",
    data: { sessionID: child.id },
  })
  await Promise.resolve()
  emit({
    ...base,
    id: "background-child-thinking",
    type: "session.reasoning.started",
    data: { sessionID: child.id, assistantMessageID: "message", ordinal: 0 },
  })

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.background.thinking|\u2068Test session\u2069",
  ])
})

test("ignores a delayed background start announcement after the session advances phase", async () => {
  const root = { ...session, id: "delayed-root", time: { idle: 1 } }
  const child = { ...session, id: "delayed-child", title: "Subagent task", parentID: root.id }
  let resolvePreferences!: () => void
  const preferencesLoaded = new Promise<void>((resolve) => (resolvePreferences = resolve))
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => "another-session",
    preferencesLoaded,
    sessionData: {
      get: (id: string) => (id === root.id ? root : id === child.id ? child : undefined),
      root: (id: string) => (id === child.id ? root.id : id),
      family: (id: string) => [id],
      status: () => "running",
    },
  })

  const base = { created: 0, location: session.location }

  emit({
    ...base,
    id: "delayed-child-start",
    type: "session.execution.started",
    data: { sessionID: child.id },
  })
  emit({
    ...base,
    id: "delayed-child-thinking",
    type: "session.reasoning.started",
    data: { sessionID: child.id, assistantMessageID: "message", ordinal: 0 },
  })

  resolvePreferences()
  await preferencesLoaded
  await Promise.resolve()

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.background.thinking|\u2068Test session\u2069",
  ])
})

test("names a session still on its fallback title as its tab does", () => {
  const root = { ...session, id: "ses_untitled", title: "New session - 2026-12-07T10:00:00.000Z", time: { idle: 1 } }
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => "another-session",
    sessionData: {
      get: (id: string) => (id === root.id ? root : undefined),
      root: (id: string) => id,
      family: (id: string) => [id],
      status: () => "running",
    },
  })

  emit(decodeSessionEvent("session.reasoning.started", { sessionID: root.id, assistantMessageID: "msg_a", ordinal: 0 }))

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.background.thinking|\u2068session.tab.session\u2069",
  ])
})

test("speaks a subagent in the shown tree only when it needs the user, naming it by its root title with a role word", async () => {
  const root = { ...session, id: "root", time: { idle: 1 } }
  const child = { ...session, id: "child-12345678", title: "Subagent task", parentID: root.id, projectID: "project-1" }
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => root.id,
    sessionData: {
      get: (id: string) => (id === root.id ? root : id === child.id ? child : undefined),
      root: (id: string) => (id === child.id ? root.id : id),
      family: (id: string) => [id],
      status: () => "idle",
      permission: { list: () => [] },
      form: { list: (id: string) => (id === child.id ? [{ id: "form-1" }] : []) },
    },
    coordinator: {
      sound: async () => {},
      system: async () => {},
    },
  })

  const base = { created: 0, location: session.location }

  emit({
    ...base,
    id: "child-thinking",
    type: "session.reasoning.started",
    data: { sessionID: child.id, assistantMessageID: "message", ordinal: 0 },
  })
  emit({
    ...base,
    id: "child-question",
    type: "form.created",
    data: {
      form: {
        sessionID: child.id,
        id: "form-1",
        title: "Private request",
        fields: [],
        metadata: { kind: "question" },
      },
    },
  })
  await new Promise((resolve) => setTimeout(resolve, 0))

  // The subagent's own thinking is not spoken, since the parent already says it is working; its question is.
  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.context.waitingAnswer|\u2068Test session\u2069",
  ])
})

test("names the parent session as a parent, not a subagent, when a subagent is shown", () => {
  const root = { ...session, id: "ses_parent", time: { idle: 1 } }
  const child = { ...session, id: "ses_child", title: "Subagent task", parentID: root.id }

  const { emit } = startAnnouncing({
    activeSession: () => child.id,
    sessionData: {
      get: (id: string) => (id === root.id ? root : id === child.id ? child : undefined),
      root: (id: string) => (id === child.id ? root.id : id),
      family: (id: string) => [id],
      status: () => "running",
    },
  })

  emit(decodeSessionEvent("session.reasoning.started", { sessionID: root.id, assistantMessageID: "msg_a", ordinal: 0 }))
  emit(
    decodeSessionEvent("session.reasoning.started", { sessionID: child.id, assistantMessageID: "msg_b", ordinal: 0 }),
  )

  expect(announcements.map(({ text }) => text)).toEqual([
    "session.announcement.parent.thinking|\u2068Test session\u2069",
    "session.announcement.thinking",
  ])
})

test("forgets what it announced and withdraws queued announcements when the server disconnects", () => {
  const current = { ...session, time: { idle: 1 } }
  const [status, setStatus] = createSignal<"connected" | "disconnected">("connected")
  const cancelled: string[] = []

  const { emit } = startAnnouncing({
    activeSession: () => current.id,
    connection: status,
    sessionData: idleSession(current),
    coordinator: { cancelPrefixAnnouncements: (prefix: string) => cancelled.push(prefix) },
  })

  const thinking = () =>
    emit(
      decodeSessionEvent("session.reasoning.started", {
        sessionID: current.id,
        assistantMessageID: "msg_a",
        ordinal: 0,
      }),
    )

  thinking()
  thinking()
  expect(announcements).toHaveLength(1)

  setStatus("disconnected")
  expect(cancelled).toEqual([`${server}\0`])

  setStatus("connected")
  thinking()
  expect(announcements).toHaveLength(2)
})

test("withdraws the queued announcements of the session it leaves when the shown session changes", () => {
  const first = { ...session, id: "ses_first", time: { idle: 1 } }
  const second = { ...session, id: "ses_second", time: { idle: 1 } }
  const [active, setActive] = createSignal(first.id)
  const cancelled: string[] = []
  startAnnouncing({
    activeSession: active,
    sessionData: {
      get: (id: string) => (id === first.id ? first : id === second.id ? second : undefined),
      root: (id: string) => id,
      family: (id: string) => [id],
      status: () => "idle",
    },
    coordinator: { cancelGroupAnnouncements: (group: string) => cancelled.push(group) },
  })

  expect(cancelled).toEqual([])

  setActive(second.id)
  expect(cancelled).toEqual([`${server}\0${first.id}`])
})

test("cancels queued request announcements when a request resolves", () => {
  const cancelled: string[] = []

  const { emit } = startAnnouncing({
    coordinator: {
      cancelAnnouncement: (id: string) => cancelled.push(id),
    },
  })

  const base = { created: 0, location: session.location }

  emit({
    ...base,
    id: "permission-replied",
    type: "permission.replied",
    data: { sessionID: session.id, requestID: "permission-1", reply: "once" },
  })
  emit({
    ...base,
    id: "form-cancelled",
    type: "form.cancelled",
    data: { sessionID: session.id, id: "form-1" },
  })

  expect(cancelled).toContain(`${server}\0permission:permission-1`)
  expect(cancelled).toContain(`${server}\0question:form-1`)
  expect(cancelled).toContain(`${server}\0mcp-elicitation:form-1`)
  expect(cancelled).toContain(`${server}\0websearch.provider:form-1`)
})

test("announces requests in muted sessions while keeping their sounds and notifications silent", async () => {
  const root = { ...session, id: "muted-root", projectID: "project-1", time: { idle: 1 } }
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => root.id,
    muted: () => true,
    sessionData: {
      get: (id: string) => (id === root.id ? root : undefined),
      root: (id: string) => id,
      family: (id: string) => [id],
      permission: {
        list: (id: string) => (id === root.id ? [{ id: "request-1", metadata: { required: true } }] : []),
      },
      form: { list: () => [] },
    },
    coordinator: {
      sound: async (_id: string, run: () => Promise<void> | void) => run(),
      system: async (_id: string, run: () => Promise<void> | void) => run(),
    },
  })

  emit({
    created: 0,
    location: session.location,
    id: "muted-permission",
    type: "permission.asked",
    data: { sessionID: root.id, id: "request-1", action: "shell", resources: [], metadata: { required: true } },
  })
  await new Promise((resolve) => setTimeout(resolve, 0))

  expect(announcements.map(({ text }) => text)).toEqual(["session.announcement.waitingApproval"])
  expect(sounds).toEqual([])
  expect(alerts).toEqual([])
})

test("muting a session withdraws its shown request notification and keeps the announcement", async () => {
  const root = { ...session, id: "mute-later-root", projectID: "project-1", time: { idle: 1 } }
  const [muted, setMuted] = createSignal(false)
  tabs.store = [{ type: "session", server, sessionId: root.id }]

  const { emit } = startAnnouncing({
    activeSession: () => root.id,
    muted,
    sessionData: {
      get: (id: string) => (id === root.id ? root : undefined),
      root: (id: string) => id,
      family: (id: string) => [id],
      permission: {
        list: (id: string) => (id === root.id ? [{ id: "request-1", metadata: { required: true } }] : []),
      },
      form: { list: () => [] },
    },
    coordinator: {
      sound: async (_id: string, run: () => Promise<void> | void) => run(),
      system: async (_id: string, run: () => Promise<void> | void) => run(),
    },
  })

  emit({
    created: 0,
    location: session.location,
    id: "mute-later-permission",
    type: "permission.asked",
    data: { sessionID: root.id, id: "request-1", action: "shell", resources: [], metadata: { required: true } },
  })
  await new Promise((resolve) => setTimeout(resolve, 0))

  expect(alerts).toEqual(["notification.permission.title"])
  expect(dismissed).toEqual([])

  setMuted(true)

  expect(dismissed).toEqual([`${server}\0request:request-1`])
  expect(announcements.map(({ text }) => text)).toEqual(["session.announcement.waitingApproval"])
})

test.each([
  ["session.execution.succeeded", "notification.session.responseReady.title"],
  ["session.execution.failed", "notification.session.error.title"],
] as const)("system alert for %s requires an open session tab", async (type, title) => {
  alerts.length = 0
  sounds.length = 0
  announcements.length = 0
  preferences.agentSound = type === "session.execution.succeeded"
  preferences.errorsSound = type === "session.execution.failed"
  tabs.store = [{ type: "session", server, sessionId: "another-session" }]
  const notification = Promise.withResolvers<void>()

  const run = startAnnouncing({
    activeSession: () => session.id,
    sessionData: {
      get: () => session,
      root: (id: string) => id,
      family: () => [session.id],
      status: () => "idle",
    },
    coordinator: {
      system: async (_id: string, fn: () => Promise<void>) => {
        await fn()
        notification.resolve()
      },
      sound: async (_id: string, fn: () => Promise<void>) => fn(),
    },
  })

  const emit = () =>
    run.emit(
      decodeSessionEvent(
        type,
        type === "session.execution.failed"
          ? { sessionID: session.id, error: { type: "api", message: "failed" } }
          : { sessionID: session.id },
      ),
    )

  emit()
  await Promise.resolve()
  expect(alerts).toEqual([])

  tabs.store = [{ type: "session", server, sessionId: session.id }]
  emit()
  await notification.promise
  expect(alerts).toEqual([title])
  expect(sounds).toEqual([type === "session.execution.succeeded" ? "alert-04" : "alert-03"])
  expect(announcements).toHaveLength(0)
})

test("manual unread edits wait for desktop storage to load", async () => {
  const loaded = Promise.withResolvers<string | null>()

  const hydrated = Promise.withResolvers<void>()

  desktopStorage.set("desktop", {
    getItem: (key) => (key === "notification.manual-unread" ? loaded.promise : Promise.resolve(null)),
    setItem: async () => {},
    removeItem: async () => {},
  })

  const mounted = createRoot((dispose) => {
    const state = createState({
      sdk: {
        scope: ServerScope.local,
        connection: { status: () => "connected" },
        event: { listen: () => () => {} },
      },
      data: {
        session: {
          root: (id: string) => id,
          get: () => ({ id: "desktop-marked", time: { idle: 1, viewed: 1 } }),
        },
      },
      coordinator: { discardGroupAnnouncements: () => {} },
    })

    createEffect(() => {
      if (state.session.ready()) hydrated.resolve()
    })

    return { dispose, state }
  })

  try {
    expect(mounted.state.session.ready()).toBe(false)
    mounted.state.session.opened("desktop-marked")
    mounted.state.session.markUnread("desktop-new")
    loaded.resolve(JSON.stringify({ sessions: ["desktop-marked", "desktop-other"] }))
    await hydrated.promise
    expect(mounted.state.session.manuallyUnread("desktop-marked")).toBe(false)
    expect(mounted.state.session.manuallyUnread("desktop-other")).toBe(true)
    expect(mounted.state.session.manuallyUnread("desktop-new")).toBe(true)
  } finally {
    mounted.dispose()
  }
})

test("manual unread marks survive remounts and clear on read, reopen or deletion", () => {
  const views: { sessionID: string; idle: number }[] = []

  const listeners = new Set<(event: OpenCodeEvent) => void>()

  const [sessions, setSessions] = createStore({
    marked: { id: "manual-marked", time: { idle: 3, viewed: 3 }, location: { directory: "/manual" } },
    other: { id: "manual-other", time: { idle: 4, viewed: 4 }, location: { directory: "/manual" } },
  })

  const start = () =>
    createRoot((dispose) => ({
      dispose,
      state: createState({
        sdk: {
          scope: ServerScope.local,
          connection: { status: () => "connected" },
          event: {
            listen: (listener: (event: OpenCodeEvent) => void) => {
              listeners.add(listener)

              return () => listeners.delete(listener)
            },
          },
          api: {
            session: {
              view: async (input: { sessionID: string; idle: number }) => {
                views.push(input)
                setSessions("marked", "time", "viewed", input.idle)
              },
            },
          },
        },
        data: {
          session: {
            root: (id: string) => (id === "manual-child" ? sessions.marked.id : id),
            get: (id: string) => Object.values(sessions).find((session) => session.id === id),
            list: () => Object.values(sessions),
          },
        },
        coordinator: { discardGroupAnnouncements: () => {} },
      }),
    }))

  vi.useFakeTimers()
  const first = start()

  try {
    first.state.session.markUnread("manual-child")
    first.state.session.markUnread(sessions.marked.id)
    first.state.session.markUnread(sessions.other.id)
    expect(first.state.session.unread("manual-child")).toBe(true)
    expect(first.state.project.hasUnread("/manual")).toBe(true)
    expect(views).toEqual([])
    vi.runOnlyPendingTimers()
    first.dispose()

    const second = start()

    try {
      expect(second.state.session.unread(sessions.marked.id)).toBe(true)
      second.state.session.markRead("manual-child")
      expect(second.state.session.unread(sessions.marked.id)).toBe(false)
      expect(second.state.session.unread(sessions.other.id)).toBe(true)
      expect(views).toEqual([])
      second.state.session.markUnread(sessions.marked.id)
      setSessions("marked", "time", "idle", 5)
      second.state.session.markViewed("manual-child")
      expect(second.state.session.unread(sessions.marked.id)).toBe(true)
      second.state.session.opened("manual-child")
      expect(second.state.session.unread(sessions.marked.id)).toBe(false)
      second.state.session.markUnread(sessions.marked.id)
      listeners.forEach((listener) =>
        listener({
          type: "session.deleted",
          id: "manual-deleted",
          created: 0,
          location: sessions.marked.location,
          data: { sessionID: sessions.marked.id },
        }),
      )
      expect(second.state.session.unread(sessions.marked.id)).toBe(false)
      second.state.project.markViewed("/manual")
      expect(second.state.project.hasUnread("/manual")).toBe(false)

      setSessions("marked", "time", "idle", 6)
      second.state.session.markRead(sessions.marked.id)
      expect(views).toEqual([
        { sessionID: sessions.marked.id, idle: 5 },
        { sessionID: sessions.marked.id, idle: 6 },
      ])
      expect(second.state.session.unread(sessions.marked.id)).toBe(false)
    } finally {
      second.dispose()
    }
  } finally {
    first.dispose()
    vi.useRealTimers()
  }
})

test("unread state and viewing follow the server's idle and viewed watermarks", async () => {
  const views: { sessionID: string; idle: number }[] = []
  const failures = { remaining: 1 }

  type Info = {
    id: string
    parentID?: string
    time: { idle?: number; viewed?: number; archived?: number }
    location: { directory: string }
  }

  const [store, setStore] = createStore<{ viewing?: string; sessions: Record<string, Info> }>({
    sessions: {
      root: { id: "root", time: { idle: 2, viewed: 1 }, location: { directory: "/project" } },
      child: { id: "child", parentID: "root", time: { idle: 5 }, location: { directory: "/project" } },
      read: { id: "read", time: { idle: 3, viewed: 3 }, location: { directory: "/project" } },
      archived: { id: "archived", time: { idle: 4, archived: 1 }, location: { directory: "/project" } },
      other: { id: "other", time: { idle: 4 }, location: { directory: "/other" } },
    },
  })

  const dispose = createRoot((dispose) => {
    const state = createState({
      sdk: {
        scope: ServerScope.local,
        connection: { status: () => "connected" },
        event: { listen: () => () => {} },
        api: {
          session: {
            view: async (input: { sessionID: string; idle: number }) => {
              views.push(input)

              if (failures.remaining-- > 0) throw new Error("offline")
            },
          },
        },
      },
      data: {
        session: {
          get: (id: string) => store.sessions[id],
          root: (id: string) => store.sessions[id]?.parentID ?? id,
          list: () => Object.values(store.sessions),
        },
      },
      coordinator: {},
    })

    // Mirrors the session route, which re-runs markViewed whenever what it reads changes.
    createEffect(() => {
      if (store.viewing) state.session.markViewed(store.viewing)
    })

    return { dispose, state }
  })

  const state = dispose.state

  // Unread reads the root session; children and archived sessions never mark a project unread.
  expect(["root", "child", "read", "other"].map((id) => state.session.unread(id))).toEqual([true, true, false, true])
  expect(state.project.hasUnread("/project")).toBe(true)

  // Viewing a child acknowledges its root's idle watermark; a failed report retries after a backoff.
  setStore("viewing", "child")
  await new Promise((resolve) => setTimeout(resolve, 0))
  expect(views).toEqual([{ sessionID: "root", idle: 2 }])
  await new Promise((resolve) => setTimeout(resolve, 300))
  expect(views).toEqual([
    { sessionID: "root", idle: 2 },
    { sessionID: "root", idle: 2 },
  ])

  setStore("sessions", "root", "time", "viewed", 2)
  expect(state.session.unread("root")).toBe(false)
  expect(state.project.hasUnread("/project")).toBe(false)

  // A newer turn while the session stays open makes it unread and reports the new watermark once.
  setStore("sessions", "root", "time", "idle", 6)
  expect(state.session.unread("root")).toBe(true)
  state.project.markViewed("/project")
  expect(views.slice(2)).toEqual([{ sessionID: "root", idle: 6 }])

  // Menu and Inbox actions mark sessions viewed from event handlers, with nothing to re-run them: a failed report
  // still retries on its own, and a sibling's success does not cancel that retry.
  setStore("viewing", undefined)
  setStore("sessions", "root", "time", "idle", 8)
  failures.remaining = 1
  state.project.markViewed("/project")
  state.project.markViewed("/other")
  expect(views.slice(3)).toEqual([
    { sessionID: "root", idle: 8 },
    { sessionID: "other", idle: 4 },
  ])
  await new Promise((resolve) => setTimeout(resolve, 300))
  expect(views.slice(5)).toEqual([{ sessionID: "root", idle: 8 }])
  dispose.dispose()
})

test("unread state honours the old local list until its viewed state is carried to the server, then deletes it", async () => {
  const key = "opencode.global.dat:notification"
  const lists: unknown[] = []
  const views: { sessionID: string; idle: number }[] = []
  const failures = { remaining: 1 }

  // The old list was found at time 10: sessions that went idle by then were read here unless the list says otherwise.
  vi.useFakeTimers()
  setSystemTime(new Date(10))
  localStorage.setItem(
    key,
    JSON.stringify({
      list: [
        { type: "turn-complete", time: 1, viewed: true, session: "read-here" },
        { type: "turn-complete", time: 2, viewed: false, session: "unread-here" },
      ],
    }),
  )

  const sessions = [
    { id: "read-here", time: { idle: 5 } },
    { id: "unread-here", time: { idle: 6 } },
    { id: "viewed", time: { idle: 4, viewed: 4 } },
    { id: "untracked", time: { idle: 7, viewed: 3 } },
    { id: "new", time: { idle: 20 } },
    { id: "never-ran", time: {} },
  ]

  const start = () =>
    createRoot((dispose) => ({
      dispose,
      state: createState({
        sdk: {
          scope: ServerScope.local,
          connection: { status: () => "connected" },
          event: { listen: () => () => {} },
          api: {
            session: {
              list: async (input: { cursor?: string }) => {
                lists.push(input)

                return input.cursor
                  ? { data: sessions.slice(3), cursor: {} }
                  : { data: sessions.slice(0, 3), cursor: { next: "second" } }
              },
              view: async (input: { sessionID: string; idle: number }) => {
                views.push(input)

                if (failures.remaining-- > 0) throw new Error("offline")
              },
            },
          },
        },
        data: { session: { get: () => undefined, root: (id: string) => id } },
        coordinator: {},
      }),
    }))

  // Sessions come from fetched snapshots here, like home rows for sessions that aren't loaded.
  const unread = (state: ReturnType<typeof start>["state"]) =>
    sessions.flatMap((session) =>
      // SAFETY: the snapshots carry the id and time fields unread state reads.
      state.session.unread(session.id, session as never) ? [session.id] : [],
    )

  // Advances fake time, then lets the mocked requests it started settle.
  const advance = async (ms: number) => {
    vi.advanceTimersByTime(ms)

    for (const _ of Array.from({ length: 50 })) await Promise.resolve()
  }

  const first = start()
  // localStorage holds the old list, so it is read at once: nothing read here lights up, while a session that went
  // idle after the list was found is new.
  expect(unread(first.state)).toEqual(["unread-here", "new"])

  // The carry-over waits for startup to settle, then a failed report keeps the list for the next connection.
  await advance(4_000)
  expect(lists).toEqual([])
  await advance(1_000)
  expect(views).toEqual([{ sessionID: "read-here", idle: 5 }])
  expect(JSON.parse(localStorage.getItem(key) ?? "null")).toMatchObject({ started: 10 })
  first.dispose()

  // A later start keeps the first start's cutoff, reports every page, then deletes the list without anything flashing.
  setSystemTime(new Date(100))
  lists.length = 0
  views.length = 0
  const second = start()
  await advance(0)
  expect(unread(second.state)).toEqual(["unread-here", "new"])
  await advance(5_000)
  expect(lists).toEqual([
    { limit: 200, order: "desc", parentID: null },
    { limit: 200, order: "desc", parentID: null, cursor: "second" },
  ])
  expect(views).toEqual([
    { sessionID: "read-here", idle: 5 },
    { sessionID: "untracked", idle: 7 },
  ])
  expect(localStorage.getItem(key)).toBeNull()
  expect(unread(second.state)).toEqual(["unread-here", "new"])
  second.dispose()

  // Without the old list, later starts never touch the server's viewed state.
  const third = start()
  await advance(5_000)
  expect(lists).toHaveLength(2)
  expect(views).toHaveLength(2)
  third.dispose()
  vi.useRealTimers()
  setSystemTime()
})
