const plugin = require("@opencode/plugin")

const ARCHIVE_PATH = "/api/session?parentID=null&archived=true&order=desc&limit=200"

function normalizeServer(server) {
  if (!server || server === "sidecar") return "local"
  return server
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

module.exports = plugin.defineWindow((ctx) => {
  const Server = ctx.GetService("Server")
  const Sessions = ctx.GetService("Sessions")
  const Store = ctx.GetService("Store")
  const System = ctx.GetService("System")
  const Toast = ctx.GetService("Toast")
  const changed = ctx.CreateSignal()
  const hidden = Store.Value("hidden", {})
  const owned = new Set()
  const archivedOwned = new Set()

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
      const next = new Set()
      for (const session of res.json?.data || []) {
        if (session?.parentID == null && session?.id) next.add(session.id)
      }
      archivedOwned.clear()
      for (const id of next) archivedOwned.add(id)
      syncOwners()
      changed.Fire()
    } catch {
      // The server is offline; Server.Connected or the next archive event retries.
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

  pruneExpired(System.Now())
  syncOwners()
  task.spawn(() => loadArchivedOwners())
  Server.Connected.Connect((connected) => {
    if (connected) task.spawn(() => loadArchivedOwners())
  })

  hidden.Changed.Connect(() => {
    syncOwners()
    changed.Fire()
  })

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

  ctx.AddCommand({
    id: "restore-session",
    title: "Simple Archive: Restore hidden session",
    hidden: true,
    run: (sessionId) => {
      if (typeof sessionId !== "string" || !sessionId) return
      if (sessionId in readRecords()) {
        unhide(sessionId)
        return
      }
      archivedOwned.delete(sessionId)
      Sessions.SetOwner(sessionId)
      refresh()
    },
  })

  ctx.AddCommand({
    id: "open-session-menu",
    title: "Simple Archive: Open session menu",
    hidden: true,
    run: () => {},
  })
})
