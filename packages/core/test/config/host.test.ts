import path from "path"
import fs from "fs/promises"
import { describe, expect, test } from "bun:test"
import { ptr } from "bun:ffi"
import { descriptorTrust, managedTrust, windowsDirectory } from "@opencode/core/config/host.bun"
import { tmpdir } from "../fixture/tmpdir"

const SYSTEM = "S-1-5-18"
const ADMINISTRATORS = "S-1-5-32-544"
const USERS = "S-1-5-32-545"
const CREATOR_OWNER = "S-1-3-0"
const SOMEONE = "S-1-5-21-1004336348-1177238915-682003330-1001"
const FULL = 0x1f01ff
const READ = 0x1200a9
// The write rights ProgramData gives Users on folders: add file, add folder, write extended attributes and attributes.
const ADD = 0x2 | 0x4 | 0x10 | 0x100

function sid(text: string) {
  const [, revision, authority, ...subAuthorities] = text.split("-").map(Number)
  const bytes = new Uint8Array(8 + subAuthorities.length * 4)
  const view = new DataView(bytes.buffer)
  bytes[0] = revision
  bytes[1] = subAuthorities.length
  view.setUint16(2, Math.floor(authority / 2 ** 32))
  view.setUint32(4, authority % 2 ** 32)
  subAuthorities.forEach((value, index) => view.setUint32(8 + index * 4, value, true))
  return bytes
}

function acl(...aces: { type?: number; mask: number; trustee: string; size?: number }[]) {
  const entries = aces.map((ace) => {
    const trustee = sid(ace.trustee)
    const bytes = new Uint8Array(8 + trustee.length)
    const view = new DataView(bytes.buffer)
    bytes[0] = ace.type ?? 0
    view.setUint16(2, ace.size ?? bytes.length, true)
    view.setUint32(4, ace.mask, true)
    bytes.set(trustee, 8)
    return bytes
  })
  const bytes = new Uint8Array(8 + entries.reduce((total, entry) => total + entry.length, 0))
  const view = new DataView(bytes.buffer)
  bytes[0] = 2
  view.setUint16(2, bytes.length, true)
  view.setUint16(4, entries.length, true)
  entries.reduce((offset, entry) => (bytes.set(entry, offset), offset + entry.length), 8)
  return bytes
}

const trust = (owner: string, dacl: Uint8Array | null) => descriptorTrust(ptr(sid(owner)), dacl && ptr(dacl))
const stock = [
  { mask: FULL, trustee: SYSTEM },
  { mask: FULL, trustee: ADMINISTRATORS },
  { mask: FULL, trustee: CREATOR_OWNER },
  { mask: READ, trustee: USERS },
]

describe("ConfigHost.descriptorTrust", () => {
  test("locks a file only administrators can write to", () => {
    expect(trust(ADMINISTRATORS, acl(...stock))).toEqual({ level: "locked", owner: ADMINISTRATORS })
    expect(trust(SYSTEM, acl(...stock, { type: 1, mask: FULL, trustee: USERS }))).toMatchObject({ level: "locked" })
  })

  test("only owns a folder others can add files to, as ProgramData's are", () => {
    expect(trust(ADMINISTRATORS, acl(...stock, { mask: ADD, trustee: USERS }))).toMatchObject({ level: "owned" })
    for (const mask of [0x10, 0x100])
      expect(trust(ADMINISTRATORS, acl(...stock, { mask, trustee: USERS }))).toMatchObject({ level: "owned" })
  })

  test("distrusts a hardlinked file whose DACL gives a user full control", () => {
    expect(trust(SYSTEM, acl(...stock, { mask: FULL, trustee: SOMEONE }))).toMatchObject({ level: "untrusted" })
  })

  test("distrusts anything others can delete, replace or re-permission", () => {
    for (const mask of [0x40, 0x10000, 0x40000, 0x80000, 0x10000000, 0x40000000])
      expect(trust(ADMINISTRATORS, acl(...stock, { mask, trustee: USERS }))).toMatchObject({ level: "untrusted" })
  })

  test("counts an allow entry it can't attribute as anyone's", () => {
    expect(trust(ADMINISTRATORS, acl(...stock, { type: 5, mask: 0x2, trustee: SYSTEM }))).toMatchObject({
      level: "owned",
    })
  })

  test("reports the owner it rejects", () => {
    expect(trust(SOMEONE, acl(...stock))).toEqual({
      level: "untrusted",
      reason: "not owned by SYSTEM, Administrators or TrustedInstaller",
      owner: SOMEONE,
    })
  })

  test("distrusts a missing owner or DACL", () => {
    expect(descriptorTrust(null, ptr(acl(...stock)))).toMatchObject({ level: "untrusted", reason: "no owner" })
    expect(trust(SYSTEM, null)).toMatchObject({ level: "untrusted" })
  })

  test("treats a malformed DACL as writable by anyone", () => {
    const overrun = acl({ mask: FULL, trustee: SYSTEM, size: 200 })
    const undersized = acl({ mask: FULL, trustee: SYSTEM, size: 4 })
    const truncated = acl({ mask: FULL, trustee: SYSTEM })
    new DataView(truncated.buffer).setUint16(2, 12, true)
    // A SID claiming more sub-authorities than its entry holds is no one's.
    const oversized = acl({ mask: FULL, trustee: SYSTEM })
    oversized[8 + 8 + 1] = 5
    for (const dacl of [overrun, undersized, truncated, oversized])
      expect(trust(SYSTEM, dacl)).toMatchObject({ level: "untrusted" })
  })
})

// The real Windows calls. GitHub's Windows runner user is an elevated administrator, so it can make Administrators the
// owner and replace the inherited ACLs of what it creates.
describe.skipIf(process.platform !== "win32")("ConfigHost.managedTrust on Windows", () => {
  const run = (...command: string[]) => {
    const result = Bun.spawnSync(command)
    if (result.exitCode !== 0) throw new Error(`${command.join(" ")}: ${result.stdout}${result.stderr}`)
    return result.stdout.toString()
  }
  // Owned by Administrators, with only SYSTEM and Administrators full control plus `grants`. `inherit` is "(OI)(CI)" for
  // a folder and "" for a file.
  const secure = (target: string, inherit: string, ...grants: string[]) => {
    run("icacls", target, "/setowner", `*${ADMINISTRATORS}`, "/Q")
    run(
      "icacls",
      target,
      "/inheritance:r",
      "/grant",
      `*${SYSTEM}:${inherit}(F)`,
      `*${ADMINISTRATORS}:${inherit}(F)`,
      ...grants.flatMap((grant) => ["/grant", grant]),
      "/Q",
    )
  }

  test("locks a folder and file only administrators can write to", async () => {
    await using tmp = await tmpdir()
    const folder = path.join(tmp.path, "opencode")
    const file = path.join(folder, "opencode.json")
    await fs.mkdir(folder)
    secure(folder, "(OI)(CI)", `*${USERS}:(OI)(CI)(RX)`)
    await fs.writeFile(file, "{}")
    run("icacls", file, "/setowner", `*${ADMINISTRATORS}`, "/Q")
    expect(managedTrust(folder)).toEqual({ level: "locked", owner: ADMINISTRATORS })
    expect(managedTrust(file)).toEqual({ level: "locked", owner: ADMINISTRATORS })

    run("icacls", file, "/grant", `*${USERS}:(M)`, "/Q")
    expect(managedTrust(file).level).toBe("untrusted")
  })

  test("distrusts a file that gives a user full control, as a hardlink from their profile would", async () => {
    await using tmp = await tmpdir()
    const file = path.join(tmp.path, "opencode.json")
    await fs.writeFile(file, "{}")
    // Windows' whoami, not Git for Windows' coreutils one on PATH, prints "domain\\user","S-1-5-21-…".
    const self = run(path.win32.join(windowsDirectory(), "System32", "whoami.exe"), "/user", "/fo", "csv", "/nh")
      .trim()
      .split(",")
      .at(-1)!
      .replaceAll('"', "")
    secure(file, "", `*${USERS}:(RX)`, `*${self}:(F)`)
    expect(managedTrust(file)).toMatchObject({ level: "untrusted", owner: ADMINISTRATORS })
  })

  test("distrusts a junction", async () => {
    await using tmp = await tmpdir()
    const target = path.join(tmp.path, "target")
    const link = path.join(tmp.path, "opencode")
    await fs.mkdir(target)
    secure(target, "(OI)(CI)", `*${USERS}:(OI)(CI)(RX)`)
    run("cmd", "/c", "mklink", "/J", link, target)
    expect(managedTrust(link)).toEqual({ level: "untrusted", reason: "a link (reparse point)" })
  })

  test("only owns a folder Users can add files and folders to, as ProgramData's are", async () => {
    await using tmp = await tmpdir()
    const folder = path.join(tmp.path, "opencode")
    await fs.mkdir(folder)
    secure(folder, "(OI)(CI)", `*${USERS}:(OI)(CI)(RX)`, `*${USERS}:(CI)(WD,AD)`)
    expect(managedTrust(folder)).toMatchObject({ level: "owned", owner: ADMINISTRATORS })
  })

  test("reads the Windows directory from the kernel", () => {
    expect(windowsDirectory()).toMatch(/\\windows$/i)
  })
})
