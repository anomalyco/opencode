import path from "node:path"

export type Channel = "local" | "dev" | "beta" | "prod"

const appNames: Record<Channel, string> = {
  local: "OpenCode (Warwick) Dev",
  dev: "OpenCode (Warwick) Dev",
  beta: "OpenCode (Warwick) Beta",
  prod: "OpenCode (Warwick)",
}

const appIDs: Record<Channel, string> = {
  local: "com.walladanger.opencode.dev",
  dev: "com.walladanger.opencode.dev",
  beta: "com.walladanger.opencode.beta",
  prod: "com.walladanger.opencode",
}

// Unpackaged dev runs keep the dev profile directory (`appID`), but use a separate Windows
// AppUserModelID: Electron writes a Start Menu `Electron.lnk` with the active AUMID on the first
// toast, which would otherwise shadow the installed OpenCode Dev shortcut and route its toast
// clicks to bare `electron.exe`.
const LOCAL_APP_USER_MODEL_ID = "com.walladanger.opencode.local"

export function resolveIdentity(channel: Channel, packaged: boolean) {
  return {
    appName: packaged ? appNames[channel] : "OpenCode (Warwick) Dev",
    appID: packaged ? appIDs[channel] : "com.walladanger.opencode.dev",
    appUserModelID: packaged ? appIDs[channel] : LOCAL_APP_USER_MODEL_ID,
  }
}

export function isCollidingDevShortcut(
  shortcut: { readonly appUserModelId?: string; readonly target: string },
  appUserModelID: string,
  execPath: string,
) {
  if (!shortcut.appUserModelId) return false

  if (shortcut.appUserModelId.toLowerCase() !== appUserModelID.toLowerCase()) return false

  return path.win32.normalize(shortcut.target).toLowerCase() !== path.win32.normalize(execPath).toLowerCase()
}
