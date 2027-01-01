const plugin = require("@opencode/plugin")

function normalize(path) {
  if (!path) return ""
  return path.replace(/\\/g, "/").replace(/\/+$/, "")
}

function basename(path) {
  const parts = normalize(path).split("/")
  return parts[parts.length - 1] || path
}

function projectLabel(project) {
  const name = (project.name || "").trim()
  return name || basename(project.canonical) || project.id
}

const ADD_PROJECT_VALUE = "__add_project__"

module.exports = plugin.defineWindow((ctx) => {
  const Server = ctx.GetService("Server")
  const Sessions = ctx.GetService("Sessions")
  const Dialog = ctx.GetService("Dialog")
  const Toast = ctx.GetService("Toast")
  const Servers = ctx.GetService("Servers")
  const Workspace = ctx.GetService("Workspace")

  const currentServer = () => {
    const key = Servers.Current()
    if (!key) return undefined
    return key === "sidecar" ? "local" : key
  }

  const findSession = (sessionId) => {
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

  const canPickDirectory = (session) => {
    if (!session?.serverId || session.serverId === "local" || session.serverId === "sidecar") return true
    const endpoint = Servers.Endpoint(session.serverId)
    return !endpoint || endpoint.sameMachine
  }

  const moveSession = async (sessionId, directory, label, options) => {
    const moveRes = await Server.RequestAsync(
      "POST",
      "/api/session/" + Server.EncodeUri(sessionId) + "/move",
      { directory },
      options,
    )
    if (moveRes.ok || moveRes.status === 204) {
      Toast.Success("Session moved to " + label, directory)
      Server.Invalidate("/api/session")
    } else {
      Toast.Error("Could not move the session", moveRes.error || moveRes.text)
    }
  }

  const changeProject = async (sessionId, known, server) => {
    const session = known || (server ? Sessions.Get(sessionId, server) : Sessions.Get(sessionId)) || findSession(sessionId)
    const resolvedServer = server || session?.serverId || currentServer()
    const options = resolvedServer ? { server: resolvedServer } : undefined

    const projectsRes = await Server.RequestAsync("GET", "/api/project", undefined, options)
    if (!projectsRes.ok) {
      Toast.Error("Could not load projects", projectsRes.error || projectsRes.text)
      return
    }

    const projects = (Array.isArray(projectsRes.json) ? projectsRes.json : []).filter(
      (project) => project && project.id && project.canonical,
    )

    const currentId = session?.projectId
    const currentDir = normalize(session?.directory)
    const seenDirectories = new Set()
    const targets = []
    for (const project of projects) {
      if (project.id === currentId) continue
      const directory = normalize(project.canonical)
      if (directory === currentDir || seenDirectories.has(directory)) continue
      seenDirectories.add(directory)
      targets.push(project)
    }
    targets.sort((a, b) => projectLabel(a).localeCompare(projectLabel(b)))

    const choices = []
    if (canPickDirectory(session)) {
      choices.push({
        value: ADD_PROJECT_VALUE,
        label: "Add project…",
        description: "Pick an unlisted directory",
      })
    }
    for (const project of targets) {
      choices.push({
        value: project.id,
        label: projectLabel(project),
        description: project.canonical,
      })
    }
    if (choices.length === 0) {
      Toast.Info("No other projects", "There is no other project to move this session to.")
      return
    }

    const picked = await Dialog.SelectAsync({
      title: "Change Project",
      body: 'Choose the project for "' + (session?.title || "this session") + '".',
      placeholder: "Search projects",
      options: choices,
    })
    if (!picked) return

    if (picked === ADD_PROJECT_VALUE) {
      const pickedDir = await Workspace.PickDirectoryAsync({
        title: "Change Project",
        directory: session?.directory || undefined,
      })
      if (!pickedDir) return
      const directory = pickedDir.trim()
      if (!directory) return
      if (normalize(directory) === currentDir) {
        Toast.Info("Already in this project", directory)
        return
      }
      await moveSession(sessionId, directory, basename(directory), options)
      return
    }

    const target = targets.find((project) => project.id === picked)
    if (!target) return
    await moveSession(sessionId, target.canonical, projectLabel(target), options)
  }

  ctx.AddMenuItem({
    menu: "session.row",
    id: "change-project",
    title: "Change Project…",
    order: -80,
    run: (sessionId) => {
      if (!sessionId) return
      const session = findSession(sessionId)
      const server = session?.serverId || currentServer()
      task.spawn(() => changeProject(sessionId, session, server))
    },
  })
})
