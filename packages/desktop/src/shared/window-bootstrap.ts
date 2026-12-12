export type WindowKind = "main" | "settings"

// What the main process already knows when it creates a window, handed to the renderer through the
// preload's argv so the shell can mount before the IPC port exists. Undefined means "ask over IPC".
export type WindowBootstrap = {
  id: string
  kind?: WindowKind
  initialUrl?: string
  firstLaunchPending?: boolean
  /** The app runs packaged (`app.isPackaged`), as plugins' `App.packaged` reports in both processes. */
  packaged?: boolean
}

const prefix = "--opencode-window="

export function windowBootstrapArgument(bootstrap: WindowBootstrap) {
  return prefix + encodeURIComponent(JSON.stringify(bootstrap))
}

export function windowBootstrapFromArguments(args: readonly string[]): WindowBootstrap {
  const value = args.find((arg) => arg.startsWith(prefix))?.slice(prefix.length)

  if (!value) throw new Error("Window bootstrap argument not found")

  return JSON.parse(decodeURIComponent(value))
}

export function normalizeSettingsUrl(value: string) {
  if (!value.startsWith("/") || value.startsWith("//")) return "/settings"

  try {
    const parsed = new URL(value, "http://localhost")

    if (parsed.origin !== "http://localhost" || parsed.pathname !== "/settings") return "/settings"

    return `${parsed.pathname}${parsed.search}`
  } catch {
    return "/settings"
  }
}
