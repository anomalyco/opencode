export * as ConfigHost from "./host.bun.js"

import { CString, dlopen, ptr, read, type Pointer } from "bun:ffi"
import type { ConfigDiscovery } from "./discovery.js"

/**
 * Windows' own directory (`C:\Windows`), read from the kernel. `%SystemRoot%` and `%windir%` are whatever the launching
 * process set. kernel32 is a KnownDLL, so it always loads from System32.
 */
let windows: string | undefined
export const windowsDirectory = () => (windows ??= readWindowsDirectory())

function readWindowsDirectory() {
  const kernel32 = dlopen("kernel32.dll", {
    GetSystemWindowsDirectoryW: { args: ["ptr", "u32"], returns: "u32" },
  })
  try {
    const buffer = new Uint16Array(260)
    const length = kernel32.symbols.GetSystemWindowsDirectoryW(buffer, buffer.length)
    if (length === 0 || length >= buffer.length) throw new Error("GetSystemWindowsDirectoryW failed")
    return new TextDecoder("utf-16le").decode(buffer.subarray(0, length))
  } finally {
    kernel32.close()
  }
}

/** The effective user's account name from the user database. Bun's `os.userInfo()` returns `$USER` as is. */
let user: string | undefined
export const userName = () => (user ??= readUserName())

function readUserName() {
  const libc = dlopen("/usr/lib/libSystem.B.dylib", {
    getpwuid: { args: ["u32"], returns: "ptr" },
  })
  try {
    const entry = libc.symbols.getpwuid(process.geteuid!())
    // `pw_name` is the first field of `struct passwd`.
    return entry ? new CString(read.ptr(entry, 0)).toString() : ""
  } finally {
    libc.close()
  }
}

/**
 * Whether a path in the Windows managed config folder is an administrator's, given that by default any user can add
 * files and folders under `C:\ProgramData`. It must not be a link (reparse point) and must be owned by SYSTEM,
 * Administrators or TrustedInstaller. `locked`: its DACL also lets only those, CREATOR OWNER and OWNER RIGHTS write to
 * it or below it. `owned`: others can only add or write, never delete, replace or re-permission, which is how a folder
 * under ProgramData starts out. Anything else, including a failed lookup, is `untrusted`.
 */
export const managedTrust = (target: string): ConfigDiscovery.Trust => {
  const api = (security ??= openSecurity())
  const name = Buffer.from(`${target}\0`, "utf16le")
  const attributes = api.kernel32.symbols.GetFileAttributesW(name)
  if (attributes === INVALID_FILE_ATTRIBUTES) return { level: "untrusted", reason: "not found" }
  if (attributes & FILE_ATTRIBUTE_REPARSE_POINT) return { level: "untrusted", reason: "a link (reparse point)" }
  // Owner, DACL and the security descriptor holding both, which LocalFree releases.
  const out = new BigUint64Array(3)
  const status = api.advapi32.symbols.GetNamedSecurityInfoW(
    name,
    SE_FILE_OBJECT,
    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
    ptr(out, 0),
    null,
    ptr(out, 8),
    null,
    ptr(out, 16),
  )
  if (status !== 0) return { level: "untrusted", reason: `security lookup failed (error ${status})` }
  try {
    return descriptorTrust(Number(out[0]) as Pointer, Number(out[1]) as Pointer)
  } finally {
    api.kernel32.symbols.LocalFree(Number(out[2]) as Pointer)
  }
}

/** `managedTrust` for an owner SID and DACL read from a security descriptor. */
export function descriptorTrust(owner: Pointer | null, dacl: Pointer | null): ConfigDiscovery.Trust {
  if (!owner) return { level: "untrusted", reason: "no owner" }
  const ownerSid = sid(owner, 0, MAX_SID)
  if (!ownerSid || !administrators.has(ownerSid))
    return { level: "untrusted", reason: "not owned by SYSTEM, Administrators or TrustedInstaller", owner: ownerSid }
  if (!dacl) return { level: "untrusted", reason: "no DACL, so everyone has full access", owner: ownerSid }
  const writes = othersWrite(dacl)
  if (!writes) return { level: "locked", owner: ownerSid }
  if (writes & REPLACE)
    return { level: "untrusted", reason: "others can delete, replace or re-permission it", owner: ownerSid }
  return { level: "owned", reason: "others can write to it", owner: ownerSid }
}

const INVALID_FILE_ATTRIBUTES = 0xffffffff
const FILE_ATTRIBUTE_REPARSE_POINT = 0x400
const SE_FILE_OBJECT = 1
const OWNER_SECURITY_INFORMATION = 1
const DACL_SECURITY_INFORMATION = 4
const MAX_SID = 8 + 15 * 4
// FILE_DELETE_CHILD, DELETE, WRITE_DAC, WRITE_OWNER, GENERIC_ALL and GENERIC_WRITE.
const REPLACE = 0x40 | 0x10000 | 0x40000 | 0x80000 | 0x10000000 | 0x40000000
// Plus FILE_WRITE_DATA (add file), FILE_APPEND_DATA (add folder), FILE_WRITE_EA and FILE_WRITE_ATTRIBUTES.
const WRITE = REPLACE | 0x2 | 0x4 | 0x10 | 0x100
const administrators = new Set([
  "S-1-5-18",
  "S-1-5-32-544",
  "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
])
// CREATOR OWNER and OWNER RIGHTS only ever stand for the owner, an administrator here.
const writers = new Set([...administrators, "S-1-3-0", "S-1-3-4"])
const DENY_TYPES = new Set([1, 6, 10, 12])

let security: ReturnType<typeof openSecurity> | undefined

// Both are KnownDLLs, so they always load from System32.
function openSecurity() {
  return {
    kernel32: dlopen("kernel32.dll", {
      GetFileAttributesW: { args: ["ptr"], returns: "u32" },
      LocalFree: { args: ["ptr"], returns: "ptr" },
    }),
    advapi32: dlopen("advapi32.dll", {
      GetNamedSecurityInfoW: { args: ["ptr", "u32", "u32", "ptr", "ptr", "ptr", "ptr", "ptr"], returns: "u32" },
    }),
  }
}

// The write rights the ACL's allow entries give anyone but `writers`. An ACL is an 8-byte header (size u16 at 2, entry
// count u16 at 4) followed by entries that start with type (u8) and size (u16 at 2) and hold their mask at 4. Only
// ACCESS_ALLOWED_ACE (0) and ACCESS_ALLOWED_CALLBACK_ACE (9) are read for their SID (at 8); other allow types count as
// anyone's. Deny entries are ignored, and a malformed ACL counts as writable by anyone.
function othersWrite(acl: Pointer) {
  const size = read.u16(acl, 2)
  let writes = 0
  let offset = 8
  for (let index = 0; index < read.u16(acl, 4); index++) {
    const length = offset + 8 <= size ? read.u16(acl, offset + 2) : 0
    if (length < 8 || offset + length > size) return WRITE
    const type = read.u8(acl, offset)
    const mask = read.u32(acl, offset + 4) & WRITE
    const trustee = type === 0 || type === 9 ? sid(acl, offset + 8, length - 8) : undefined
    if (mask && !DENY_TYPES.has(type) && !(trustee && writers.has(trustee))) writes |= mask
    offset += length
  }
  return writes
}

// A SID is its revision (u8), sub-authority count (u8), 48-bit big-endian identifier authority, then u32 sub-authorities,
// read only if it fits in `limit` bytes.
function sid(base: Pointer, offset: number, limit: number) {
  if (limit < 8) return
  const count = read.u8(base, offset + 1)
  if (count > 15 || 8 + count * 4 > limit) return
  const authority = [2, 3, 4, 5, 6, 7].reduce((value, byte) => value * 256 + read.u8(base, offset + byte), 0)
  const subAuthorities = Array.from({ length: count }, (_, index) => read.u32(base, offset + 8 + index * 4))
  return ["S", read.u8(base, offset), authority, ...subAuthorities].join("-")
}
