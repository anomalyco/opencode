import { expect, test } from "bun:test"
import { isCollidingDevShortcut, resolveIdentity } from "./identity"

test.each([
  {
    channel: "dev",
    packaged: true,
    appName: "OpenCode (Warwick) Dev",
    appID: "com.walladanger.opencode.dev",
    appUserModelID: "com.walladanger.opencode.dev",
  },
  {
    channel: "beta",
    packaged: true,
    appName: "OpenCode (Warwick) Beta",
    appID: "com.walladanger.opencode.beta",
    appUserModelID: "com.walladanger.opencode.beta",
  },
  {
    channel: "prod",
    packaged: true,
    appName: "OpenCode (Warwick)",
    appID: "com.walladanger.opencode",
    appUserModelID: "com.walladanger.opencode",
  },
  {
    channel: "local",
    packaged: false,
    appName: "OpenCode (Warwick) Dev",
    appID: "com.walladanger.opencode.dev",
    appUserModelID: "com.walladanger.opencode.local",
  },
  {
    channel: "dev",
    packaged: false,
    appName: "OpenCode (Warwick) Dev",
    appID: "com.walladanger.opencode.dev",
    appUserModelID: "com.walladanger.opencode.local",
  },
] as const)(
  "identity for $channel (packaged=$packaged) isolates unpackaged AUMID from installed channels",
  ({ channel, packaged, appName, appID, appUserModelID }) => {
    expect(resolveIdentity(channel, packaged)).toEqual({ appName, appID, appUserModelID })
  },
)

const installedExe = "C:\\Users\\user\\AppData\\Local\\Programs\\com.walladanger.opencode.dev\\OpenCode (Warwick) Dev.exe"

const devElectron = "D:\\repo\\node_modules\\electron\\dist\\electron.exe"

test.each([
  {
    name: "unpackaged Electron.lnk claiming the installed dev AUMID",
    shortcut: { appUserModelId: "com.walladanger.opencode.dev", target: devElectron },
    expected: true,
  },
  {
    name: "case-insensitive AUMID match",
    shortcut: { appUserModelId: "COM.Walladanger.OpenCode.Dev", target: devElectron },
    expected: true,
  },
  {
    name: "unpackaged Electron.lnk with the isolated local AUMID",
    shortcut: { appUserModelId: "com.walladanger.opencode.local", target: devElectron },
    expected: false,
  },
  {
    name: "unrelated app shortcut",
    shortcut: { appUserModelId: "com.example.other", target: devElectron },
    expected: false,
  },
  {
    name: "shortcut without an AUMID",
    shortcut: { target: devElectron },
    expected: false,
  },
  {
    name: "shortcut targeting the installed executable itself",
    shortcut: { appUserModelId: "com.walladanger.opencode.dev", target: installedExe.toLowerCase() },
    expected: false,
  },
])("isCollidingDevShortcut returns $expected for $name", ({ shortcut, expected }) => {
  expect(isCollidingDevShortcut(shortcut, "com.walladanger.opencode.dev", installedExe)).toBe(expected)
})

test("official OpenCode shortcut is not owned by the fork", () => {
  const identity = resolveIdentity("dev", true)
  expect(isCollidingDevShortcut({ appUserModelId: "ai.opencode.desktop.dev", target: devElectron }, identity.appUserModelID, installedExe)).toBe(false)
})
