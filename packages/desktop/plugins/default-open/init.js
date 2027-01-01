const plugin = require("@opencode/plugin")
const ui = require("@opencode/ui")

const BUTTON_KEY = "default-open-button"
const MENU_KEY = "default-open-menu"

function basename(path) {
  const parts = path.replace(/\/+$/, "").split("/")
  return parts[parts.length - 1] || path
}

function readOpenFiles(Layout, sessionId) {
  const keys = Layout.StoredPanels(sessionId) || []
  const files = []
  const seen = new Set()
  for (const key of keys) {
    if (typeof key !== "string" || !key.startsWith("file://")) continue
    const path = key.slice("file://".length)
    if (!path || seen.has(path)) continue
    seen.add(path)
    files.push({ key, path, name: basename(path), absolute: path.startsWith("/") })
  }
  return files
}

module.exports = plugin.defineWindow((ctx) => {
  const Layout = ctx.GetService("Layout")
  const System = ctx.GetService("System")
  const Server = ctx.GetService("Server")
  const Menu = ctx.GetService("Menu")
  const Toast = ctx.GetService("Toast")

  const openFile = (file) => {
    if (!System.OpenPath(file.path)) {
      Toast.Error(
        "Could not open " + file.name + " in the default app",
        "The file may be missing, outside the workspace, or this server is not local.",
      )
    }
  }

  const openFromMenu = (files) => {
    task.spawn(async () => {
      try {
        const picked = await Menu.OpenAsync({
          anchorKey: MENU_KEY,
          label: "Open in Default App",
          minWidth: 180,
          items: files.map((file) => ({ id: file.key, title: file.name })),
        })
        if (!picked) return
        const file = files.find((entry) => entry.key === picked)
        if (file) openFile(file)
      } catch (err) {
        Toast.Error("Could not open the default app menu", String(err))
      }
    })
  }

  ctx.AddSlot({
    at: "session.panel.end",
    id: "default-open",
    render: (view, props) => {
      const local = Server.IsLocal()
      const files = local ? readOpenFiles(Layout, props.sessionId) : []
      const version = local + ":" + (props.sessionId || "") + ":" + files.map((file) => file.key).join("|")
      if (files.length === 0) return null

      return view.Memo("default-open-panel-end", version, () =>
        ui.button({
          key: files.length > 1 ? MENU_KEY : BUTTON_KEY,
          text: files.length > 1 ? "Open in Default App" : "Open " + files[0].name + " in Default App",
          icon: "outline-arrow-up-right",
          size: "small",
          variant: "ghost",
          label: "Open in Default App",
          help:
            files.length > 1
              ? "Choose an open file to open in its default app"
              : "Open " + files[0].name + " in its default app",
          menuTrigger: files.length > 1,
          onPress: view.Handler(() => {
            if (files.length === 1) {
              openFile(files[0])
            } else {
              openFromMenu(files)
            }
          }),
        }),
      )
    },
  })
})
