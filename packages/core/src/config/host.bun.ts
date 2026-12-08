export * as ConfigHost from "./host.bun.js"

import { CString, dlopen, ptr, read, type Pointer } from "bun:ffi"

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
 * How far a path in the Windows managed config folder can be trusted, given that by default any user can create files
 * and folders under `C:\ProgramData`. `owned`: not a link (reparse point) and owned by SYSTEM, Administrators or
 * TrustedInstaller, so no user put it there. `locked`: also no allow entry in its DACL, inheritable ones included, lets
 * Users, Authenticated Users, Everyone or INTERACTIVE write, append, delete, or change its permissions or owner, so no
 * user can change it or anything below it. Anything else, including a failed lookup, is `untrusted`.
 */
export const managedTrust = (target: string): "untrusted" | "owned" | "locked" => {
  if (process.platform !== "win32") return "locked"
  const api = (security ??= openSecurity())
  const name = Buffer.from(`${target}\0`, "utf16le")
  const attributes = api.kernel32.symbols.GetFileAttributesW(name)
  if (attributes === INVALID_FILE_ATTRIBUTES || attributes & FILE_ATTRIBUTE_REPARSE_POINT) return "untrusted"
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
  if (status !== 0) return "untrusted"
  const [owner, dacl, descriptor] = Array.from(out, (value) => Number(value) as Pointer)
  try {
    if (!administrators.has(sid(owner, 0))) return "untrusted"
    // A null DACL grants everyone full access.
    return dacl && !usersCanWrite(dacl) ? "locked" : "owned"
  } finally {
    api.kernel32.symbols.LocalFree(descriptor)
  }
}

const INVALID_FILE_ATTRIBUTES = 0xffffffff
const FILE_ATTRIBUTE_REPARSE_POINT = 0x400
const SE_FILE_OBJECT = 1
const OWNER_SECURITY_INFORMATION = 1
const DACL_SECURITY_INFORMATION = 4
// FILE_WRITE_DATA (add file), FILE_APPEND_DATA (add subfolder), FILE_DELETE_CHILD, DELETE, WRITE_DAC, WRITE_OWNER,
// GENERIC_ALL and GENERIC_WRITE.
const WRITE = 0x2 | 0x4 | 0x40 | 0x10000 | 0x40000 | 0x80000 | 0x10000000 | 0x40000000
const administrators = new Set([
  "S-1-5-18",
  "S-1-5-32-544",
  "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
])
const users = new Set(["S-1-5-32-545", "S-1-5-11", "S-1-1-0", "S-1-5-4"])

let security: ReturnType<typeof openSecurity> | undefined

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

// Walks the ACL's ACEs: an ACL header is 8 bytes, each ACE starts with its type (u8) and size (u16 at 2), and an
// ACCESS_ALLOWED_ACE (0) or ACCESS_ALLOWED_CALLBACK_ACE (9) holds its mask at 4 and its SID at 8. Deny ACEs are not
// subtracted: a folder locked with deny entries instead of removing the allow ones reads as writable.
function usersCanWrite(acl: Pointer) {
  let offset = 8
  for (let index = 0; index < read.u16(acl, 4); index++) {
    const type = read.u8(acl, offset)
    if ((type === 0 || type === 9) && read.u32(acl, offset + 4) & WRITE && users.has(sid(acl, offset + 8))) return true
    offset += read.u16(acl, offset + 2)
  }
  return false
}

// A SID is its revision (u8), sub-authority count (u8), 48-bit big-endian identifier authority, then u32 sub-authorities.
function sid(base: Pointer, offset: number) {
  const authority = [2, 3, 4, 5, 6, 7].reduce((value, byte) => value * 256 + read.u8(base, offset + byte), 0)
  const subAuthorities = Array.from({ length: read.u8(base, offset + 1) }, (_, index) =>
    read.u32(base, offset + 8 + index * 4),
  )
  return ["S", read.u8(base, offset), authority, ...subAuthorities].join("-")
}
