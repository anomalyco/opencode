import { describe, expect, test } from "bun:test"
import { ptr } from "bun:ffi"
import { descriptorTrust } from "@opencode/core/config/host.bun"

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
