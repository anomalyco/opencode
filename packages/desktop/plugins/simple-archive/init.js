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
  const Servers = ctx.GetService("Servers")
  const Store = ctx.GetService("Store")
  const System = ctx.GetService("System")
  const Toast = ctx.GetService("Toast")
  const changed = ctx.CreateSignal()
  const hidden = Store.Value("hidden", {})
  const owned = new Set()
  const archivedOwned = new Set()
  const archivedByServer = new Map()

  const currentServer = () => normalizeServer(Servers.Current() || "local")

  const resolveSession = (sessionId) => {
    const own = Sessions.Get(sessionId)
    if (own) return own
    for (const session of Sessions.List({ server: "*" })) {
      if (session && session.id === sessionId) return session
    }
    for (const session of Sessions.Open()) {
      if (session && session.id === sessionId) return session
    }
    return null
  }

  const readyServers = () => {
    const keys = []
    const seen = new Set()
    const add = (raw) => {
      const key = normalizeServer(raw)
      if (!key || seen.has(key)) return
      seen.add(key)
      keys.push(key)
    }
    for (const server of Servers.List() || []) {
      if (server && (server.state === "ready" || server.current)) add(server.key)
    }
    add(Servers.Current() || undefined)
    return keys
  }

  const recomputeArchivedOwned = () => {
    archivedOwned.clear()
    for (const ids of archivedByServer.values()) {
      for (const id of ids) archivedOwned.add(id)
    }
  }

  const setArchivedInBucket = (server, id, archived) => {
    const key = normalizeServer(server)
    const bucket = archivedByServer.get(key) || new Set()
    if (archived) bucket.add(id)
    else bucket.delete(id)
    archivedByServer.set(key, bucket)
    recomputeArchivedOwned()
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
    const keys = readyServers()
    if (keys.length === 0) return
    const results = await Promise.all(
      keys.map(async (server) => {
        try {
          const res = await Server.RequestAsync("GET", ARCHIVE_PATH, undefined, { server })
          if (!res.ok) return null
          const ids = (res.json?.data || [])
            .filter((session) => session && session.parentID == null && session.id)
            .map((session) => session.id)
          return { server, ids }
        } catch {
          return null
        }
      }),
    )
    let any = false
    for (const result of results) {
      if (!result) continue
      any = true
      archivedByServer.set(result.server, new Set(result.ids))
    }
    if (!any && archivedByServer.size === 0) return
    for (const key of Array.from(archivedByServer.keys())) {
      if (!keys.includes(key)) archivedByServer.delete(key)
    }
    recomputeArchivedOwned()
    syncOwners()
    changed.Fire()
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

  const setArchived = async (sessionId, archived, server) => {
    const targetServer = normalizeServer(server || currentServer())
    const res = await Server.RequestAsync(
      "PATCH",
      "/api/session/" + Server.EncodeUri(sessionId),
      { archived },
      { server: targetServer },
    )
    if (res.ok || res.status === 204) {
      setArchivedInBucket(targetServer, sessionId, archived)
      if (archived) unhide(sessionId)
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
  Servers.Changed.Connect(() => {
    task.spawn(() => loadArchivedOwners())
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

  const eventServer = (event) => normalizeServer(event?.serverId || event?.server || currentServer())

  Server.OnEvent("session.archived", { allServers: true }).Connect((event) => {
    const id = eventSessionId(event)
    if (id) {
      setArchivedInBucket(eventServer(event), id, true)
      unhide(id)
      syncOwners()
    }
    refresh()
  })
  Server.OnEvent("session.unarchived", { allServers: true }).Connect((event) => {
    const id = eventSessionId(event)
    if (id) {
      setArchivedInBucket(eventServer(event), id, false)
      syncOwners()
    }
    refresh()
  })
  Server.OnEvent("session.deleted", { allServers: true }).Connect((event) => {
    const id = eventSessionId(event)
    if (id) {
      for (const bucket of archivedByServer.values()) bucket.delete(id)
      recomputeArchivedOwned()
      unhide(id)
      syncOwners()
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
      const server = normalizeServer(session.serverId || currentServer())
      task.spawn(() => setArchived(session.id, true, server))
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
