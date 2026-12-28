const plugin = require("@opencode/plugin")

function basename(path) {
  const parts = path.replace(/\/+$/, "").split("/")
  return parts[parts.length - 1] || path
}

function normalize(path) {
  if (!path) return ""
  return path.replace(/\\/g, "/").replace(/\/+$/, "")
}

function projectLabel(project) {
  const name = (project.name || "").trim()
  return name || basename(project.canonical) || project.id
}

module.exports = plugin.defineWindow((ctx) => {
  const Server = ctx.GetService("Server")
  const Sessions = ctx.GetService("Sessions")
  const Dialog = ctx.GetService("Dialog")
  const Toast = ctx.GetService("Toast")

  const changeProject = async (sessionId) => {
    const session = Sessions.Get(sessionId)
    const options = session?.serverId ? { server: session.serverId } : undefined

    const projectsRes = await Server.RequestAsync("GET", "/api/project", undefined, options)
    if (!projectsRes.ok) {
      Toast.Error("Could not load projects", projectsRes.error || projectsRes.text)
      return
    }

    const projects = (Array.isArray(projectsRes.json) ? projectsRes.json : []).filter(
      (project) => project && project.id && project.canonical,
    )
    if (projects.length === 0) {
      Toast.Info("No projects found", "Add or open a project first.")
      return
    }

    const currentId = session?.projectId
    const currentDir = normalize(session?.directory)
    const targets = projects
      .filter((project) => project.id !== currentId && normalize(project.canonical) !== currentDir)
      .sort((a, b) => projectLabel(a).localeCompare(projectLabel(b)))

    if (targets.length === 0) {
      Toast.Info("No other projects", "There is no other project to move this session to.")
      return
    }

    const pickedId = await Dialog.SelectAsync({
      title: "Change Project",
      body: 'Choose the project for "' + (session?.title || "this session") + '".',
      placeholder: "Search projects",
      options: targets.map((project) => ({
        value: project.id,
        label: projectLabel(project),
        description: project.canonical,
      })),
    })
    if (!pickedId) return

    const target = targets.find((project) => project.id === pickedId)
    if (!target) return

    const moveRes = await Server.RequestAsync(
      "POST",
      "/api/session/" + Server.EncodeUri(sessionId) + "/move",
      { directory: target.canonical },
      options,
    )
    if (moveRes.ok || moveRes.status === 204) {
      Toast.Success("Session moved to " + projectLabel(target), target.canonical)
      Server.Invalidate("/api/session")
    } else {
      Toast.Error("Could not move the session", moveRes.error || moveRes.text)
    }
  }

  ctx.AddMenuItem({
    menu: "session.row",
    id: "change-project",
    title: "Change Project…",
    icon: "folder",
    order: -80,
    run: (sessionId) => {
      if (!sessionId) return
      task.spawn(() => changeProject(sessionId))
    },
  })
})
