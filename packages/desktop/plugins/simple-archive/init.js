const plugin = require("@opencode/plugin")
const ui = require("@opencode/ui")

const ARCHIVE_PATH = "/api/session?parentID=null&archived=true&order=desc&limit=200"
const HIDDEN_ANCHOR_KEY = "simple-archive-hidden-anchor"
const HOUR = 60 * 60 * 1000
const DAY = 24 * HOUR
const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
const TIMED_CHOICES = [
  { id: "hide-1h", title: "Hide for 1 hour", menuTitle: "For 1 hour", icon: "clock", mode: "timed", ms: HOUR },
  { id: "hide-4h", title: "Hide for 4 hours", menuTitle: "For 4 hours", icon: "clock", mode: "timed", ms: 4 * HOUR },
  { id: "hide-1d", title: "Hide for 1 day", menuTitle: "For 1 day", icon: "clock", mode: "timed", ms: DAY },
  { id: "hide-1w", title: "Hide for 1 week", menuTitle: "For 1 week", icon: "clock", mode: "timed", ms: 7 * DAY },
]
const HIDE_CHOICES = [
  ...TIMED_CHOICES,
  { id: "hide-reply", title: "Hide until reply", menuTitle: "Until reply", icon: "outline-eye-slash", mode: "reply" },
  { id: "hide-forever", title: "Hide forever", menuTitle: "Forever", icon: "outline-eye-slash", mode: "forever" },
]
const GROUP_PROPS = Object.freeze({ w: "full", px: 8, py: 4, gap: 2 })
const ROW_PROPS = Object.freeze({
  w: "full",
  gap: 6,
  px: 0,
  py: 3,
  align: "center",
  justify: "between",
  hover: "surface-hover",
  radius: 6,
})
const LEFT_PROPS = Object.freeze({ gap: 0, grow: 1, minW: 0, shrink: true })
const RIGHT_PROPS = Object.freeze({ gap: 2, align: "center", shrink: true })
const TITLE_LABEL = Object.freeze({ size: 12, truncate: true, noWrap: true })
const DIRECTORY_LABEL = Object.freeze({ size: 10, color: "text-weak", truncate: true, noWrap: true })
const UNTIL_LABEL = Object.freeze({
  size: 10,
  color: "text-weak",
  noWrap: true,
  tabular: true,
  textAlign: "end",
  w: 72,
})

function normalizeServer(server) {
  if (!server || server === "sidecar") return "local"
  return server
}

function projectName(directory) {
  if (!directory) return ""
  const parts = directory.replace(/\/+$/, "").split("/")
  return parts[parts.length - 1] || ""
}

function toMs(value) {
  if (typeof value === "number") return value
  if (typeof value === "string") {
    const parsed = Date.parse(value)
    return Number.isNaN(parsed) ? 0 : parsed
  }
  return 0
}

function eventSessionId(event) {
  const data = event?.data
  if (!data) return ""
  return (
    data.sessionID ||
    data.id ||
    data.info?.id ||
    data.properties?.sessionID ||
    data.properties?.info?.id ||
    ""
  )
}

function pad2(value) {
  return value < 10 ? "0" + value : String(value)
}

module.exports = plugin.defineWindow((ctx) => {
  const Server = ctx.GetService("Server")
  const Sessions = ctx.GetService("Sessions")
  const Store = ctx.GetService("Store")
  const System = ctx.GetService("System")
  const Toast = ctx.GetService("Toast")
  const Menu = ctx.GetService("Menu")
  const changed = ctx.CreateSignal()
  const hidden = Store.Value("hidden", {})
  const expanded = Store.Value("hidden-expanded", false)
  const owned = new Set()
  const archivedOwned = new Set()

  const localParts = (ms) => {
    const date = new Date(ms + System.UtcOffset(ms) * 1000)
    return {
      year: date.getUTCFullYear(),
      month: date.getUTCMonth(),
      day: date.getUTCDate(),
      weekday: date.getUTCDay(),
      hours: date.getUTCHours(),
      minutes: date.getUTCMinutes(),
    }
  }

  const formatClock = (hours, minutes) => {
    const suffix = hours >= 12 ? "pm" : "am"
    const hour = hours % 12 === 0 ? 12 : hours % 12
    return minutes === 0 ? hour + suffix : hour + ":" + pad2(minutes) + suffix
  }

  const formatUntil = (until, now) => {
    const target = localParts(until)
    const current = localParts(now)
    const dayDiff = Math.round(
      (Date.UTC(target.year, target.month, target.day) - Date.UTC(current.year, current.month, current.day)) / DAY,
    )
    if (dayDiff === 0) return "until " + formatClock(target.hours, target.minutes)
    if (dayDiff > 0 && dayDiff < 7) return "until " + WEEKDAYS[target.weekday]
    return "until " + target.day + " " + MONTHS[target.month]
  }

  const readRecords = () => hidden.Get() || {}

  const updateRecords = (mutate) => {
    const next = { ...readRecords() }
    mutate(next)
    hidden.Set(next)
  }

  const syncOwners = () => {
    const shouldOwn = new Set(Object.keys(readRecords()))
    for (const id of archivedOwned) shouldOwn.add(id)
    for (const id of shouldOwn) {
      if (!owned.has(id)) {
        Sessions.SetOwner(id, { hideFromList: true })
        owned.add(id)
      }
    }
    for (const id of Array.from(owned)) {
      if (!shouldOwn.has(id)) {
        Sessions.SetOwner(id)
        owned.delete(id)
      }
    }
  }

  const loadArchivedOwners = async () => {
    try {
      const res = await Server.RequestAsync("GET", ARCHIVE_PATH)
      if (!res.ok) return
      for (const session of res.json?.data || []) {
        if (session?.parentID == null && session?.id) archivedOwned.add(session.id)
      }
      syncOwners()
    } catch {
      // The server is offline. The next archive event or refresh retries.
    }
  }

  const pruneExpired = (now) => {
    const records = readRecords()
    const expired = Object.keys(records).filter((id) => {
      const record = records[id]
      return record.mode === "timed" && typeof record.until === "number" && record.until <= now
    })
    if (expired.length === 0) return false
    updateRecords((next) => {
      for (const id of expired) delete next[id]
    })
    return true
  }

  const unhide = (id) => {
    if (!(id in readRecords())) return
    updateRecords((next) => {
      delete next[id]
    })
  }

  const hideSession = (sessionId, choice) => {
    const session = Sessions.Get(sessionId)
    const now = System.Now()
    const record = {
      id: sessionId,
      server: normalizeServer(session?.serverId),
      title: session?.title || "Untitled session",
      directory: session?.directory || "",
      mode: choice.mode,
      hiddenAt: now,
    }
    if (choice.mode === "timed") record.until = now + (choice.ms || HOUR)
    if (choice.mode === "reply") {
      record.messagesVersion = typeof session?.messagesVersion === "number" ? session.messagesVersion : 0
      record.sawBusy = !!session?.busy
    }
    updateRecords((next) => {
      next[sessionId] = record
    })
  }

  const refresh = () => {
    Server.Invalidate("/api/session")
    changed.Fire()
  }

  const setArchived = async (sessionId, archived) => {
    const res = await Server.RequestAsync("PATCH", "/api/session/" + Server.EncodeUri(sessionId), { archived })
    if (res.ok || res.status === 204) {
      if (archived) {
        archivedOwned.add(sessionId)
        unhide(sessionId)
      } else {
        archivedOwned.delete(sessionId)
      }
      syncOwners()
      refresh()
    } else {
      Toast.Error(archived ? "Could not archive the session" : "Could not restore the session", res.error || res.text)
    }
  }

  const restoreItem = async (item) => {
    if (item.kind === "hidden") {
      unhide(item.id)
    } else {
      await setArchived(item.id, false)
    }
  }

  const openTimedHideMenu = (sessionId) => {
    task.spawn(async () => {
      try {
        const picked = await Menu.OpenAsync({
          anchorKey: HIDDEN_ANCHOR_KEY,
          label: "Hide",
          minWidth: 160,
          items: TIMED_CHOICES.map((choice) => ({ id: choice.id, title: choice.menuTitle })),
        })
        if (!picked) return
        const choice = TIMED_CHOICES.find((item) => item.id === picked)
        if (choice) hideSession(sessionId, choice)
      } catch (err) {
        Toast.Error("Could not open the hide menu", String(err))
      }
    })
  }

  pruneExpired(System.Now())
  syncOwners()
  task.spawn(() => loadArchivedOwners())

  hidden.Changed.Connect(() => {
    syncOwners()
    changed.Fire()
  })
  expanded.Changed.Connect(() => changed.Fire())

  Sessions.Changed.Connect((session) => {
    if (!session) return
    const record = readRecords()[session.id]
    if (!record || record.mode !== "reply") return
    const needsYou =
      session.status === "waiting-permission" ||
      session.status === "waiting-question" ||
      session.status === "error"
    const gotMessage =
      typeof session.messagesVersion === "number" &&
      session.messagesVersion !== record.messagesVersion &&
      !session.busy
    const finishedRun = !!record.sawBusy && !session.busy
    if (needsYou || gotMessage || finishedRun) {
      unhide(session.id)
    } else if (session.busy && !record.sawBusy) {
      updateRecords((next) => {
        const current = next[session.id]
        if (current) next[session.id] = { ...current, sawBusy: true }
      })
    }
  })

  Server.OnEvent("session.archived").Connect((event) => {
    const id = eventSessionId(event)
    if (id) {
      archivedOwned.add(id)
      unhide(id)
      syncOwners()
    }
    refresh()
  })
  Server.OnEvent("session.unarchived").Connect((event) => {
    const id = eventSessionId(event)
    if (id) {
      archivedOwned.delete(id)
      syncOwners()
    }
    refresh()
  })
  Server.OnEvent("session.deleted").Connect((event) => {
    const id = eventSessionId(event)
    if (id) {
      archivedOwned.delete(id)
      unhide(id)
    }
    refresh()
  })

  const timer = setInterval(() => {
    const now = System.Now()
    const expired = pruneExpired(now)
    const hasTimed = Object.values(readRecords()).some((record) => record.mode === "timed")
    if (expired || hasTimed) changed.Fire()
  }, 15000)
  ctx.Disposing.Connect(() => clearInterval(timer))

  ctx.AddMenuItem({
    menu: "session.row",
    id: "archive",
    title: "Archive",
    icon: "archive",
    order: -100,
    run: (sessionId) => {
      task.spawn(() => setArchived(sessionId, true))
    },
  })

  ctx.AddMenuItem({
    menu: "session.row",
    id: "hide-reply",
    title: "Hide until reply",
    icon: "outline-eye-slash",
    order: -90,
    run: (sessionId) => {
      hideSession(sessionId, HIDE_CHOICES[4])
    },
  })

  ctx.AddMenuItem({
    menu: "session.row",
    id: "hide-forever",
    title: "Hide forever",
    icon: "outline-eye-slash",
    order: -89,
    run: (sessionId) => {
      hideSession(sessionId, HIDE_CHOICES[5])
    },
  })

  ctx.AddMenuItem({
    menu: "session.row",
    id: "hide-menu",
    title: "Hide ...",
    icon: "clock",
    order: -88,
    run: (sessionId) => {
      openTimedHideMenu(sessionId)
    },
  })

  ctx.AddCommand({
    id: "archive-session",
    title: "Simple Archive: Archive current session",
    description: "Archive the session this window shows.",
    bind: "mod+alt+backspace",
    run: () => {
      const session = Sessions.Routed()
      if (!session) return
      task.spawn(() => setArchived(session.id, true))
    },
  })

  ctx.AddSlot({
    at: "sidebar.footer",
    id: "hidden-group",
    render: (view, props) => {
      const currentServer = normalizeServer(props.server)
      const resource = Server.Resource(ARCHIVE_PATH, changed.Version() + ":" + currentServer, {
        server: currentServer,
      })
      const now = System.Now()
      const records = readRecords()
      const isOpen = expanded.Get()

      const hiddenRows = Object.values(records)
        .filter((record) => normalizeServer(record.server) === currentServer)
        .map((record) => ({
          key: "hidden:" + record.id,
          kind: "hidden",
          id: record.id,
          title: record.title || "Untitled session",
          directory: record.directory || "",
          mode: record.mode,
          until: record.until,
          closedAt: record.hiddenAt,
        }))

      const archivedRows = (resource.json?.data || [])
        .filter((session) => session && session.parentID == null)
        .map((session) => ({
          key: "archived:" + session.id,
          kind: "archived",
          id: session.id,
          title: session.title || "Untitled session",
          directory: session.location?.directory || "",
          closedAt: toMs(session.time?.archived),
        }))

      const rows = [...hiddenRows, ...archivedRows].sort((a, b) => b.closedAt - a.closedAt)
      const version =
        changed.Version() +
        ":" +
        resource.generation +
        ":" +
        String(isOpen) +
        ":" +
        rows.map((row) => row.key + "/" + row.title + "/" + row.mode + "/" + row.until + "/" + row.closedAt).join(",")

      return view.Memo("hidden-group", version, () =>
        ui.col(GROUP_PROPS, [
          ui.collapsible(
            {
              key: HIDDEN_ANCHOR_KEY,
              title: "Hidden",
              icon: "archive",
              badge: String(rows.length),
              open: isOpen,
              arrow: "end",
              ghost: true,
              size: "small",
              onToggle: view.Handler((event) => {
                expanded.Set(event.open ?? !isOpen)
              }),
            },
            rows.length
              ? rows.map((row) => {
                  const untilLabel =
                    row.kind === "hidden"
                      ? row.mode === "timed" && typeof row.until === "number"
                        ? formatUntil(row.until, now)
                        : row.mode === "reply"
                          ? "until reply"
                          : ""
                      : ""
                  const project = projectName(row.directory)
                  const restoreLabel = row.kind === "hidden" ? "Unhide session" : "Restore session"
                  return ui.row({ ...ROW_PROPS, key: row.key }, [
                    ui.col(LEFT_PROPS, [
                      ui.text(row.title, TITLE_LABEL),
                      ...(project ? [ui.text(project, DIRECTORY_LABEL)] : []),
                    ]),
                    ui.row(RIGHT_PROPS, [
                      ui.text(untilLabel, UNTIL_LABEL),
                      ui.iconButton({
                        icon: "outline-reset",
                        size: "small",
                        variant: "ghost",
                        label: restoreLabel,
                        help: restoreLabel,
                        onPress: view.Handler(() => {
                          task.spawn(() => restoreItem(row))
                        }),
                      }),
                    ]),
                  ])
                })
              : [ui.text("No hidden sessions", { size: 11, color: "text-weak", px: 12, py: 4 })],
          ),
        ]),
      )
    },
  })
})
