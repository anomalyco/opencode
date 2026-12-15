export * as ConfigHost from "./host.bun.js"

import { CString, dlopen, read } from "bun:ffi"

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

/**
 * The `Config` string of `HKLM\SOFTWARE\Policies\opencode` in the 64-bit registry view, or undefined when it isn't
 * set. advapi32 is a KnownDLL, so it always loads from System32.
 */
let advapi32: ReturnType<typeof openAdvapi32> | undefined
export async function registryConfig() {
  advapi32 ??= openAdvapi32()
  const key = Buffer.from("SOFTWARE\\Policies\\opencode\0", "utf16le")
  const value = Buffer.from("Config\0", "utf16le")
  const flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY
  const size = new Uint32Array(1)
  const status = advapi32.symbols.RegGetValueW(HKEY_LOCAL_MACHINE, key, value, flags, null, null, size)
  if (status === ERROR_FILE_NOT_FOUND) return
  if (status !== 0) throw new Error(`RegGetValueW failed with status ${status}`)
  const data = Buffer.alloc(size[0])
  const read = advapi32.symbols.RegGetValueW(HKEY_LOCAL_MACHINE, key, value, flags, null, data, size)
  if (read !== 0) throw new Error(`RegGetValueW failed with status ${read}`)
  return data.subarray(0, size[0]).toString("utf16le").replace(/\0$/, "")
}

// The predefined handle 0x80000002, sign-extended as Windows does.
const HKEY_LOCAL_MACHINE = -0x7ffffffen
const RRF_RT_REG_SZ = 0x2
const RRF_SUBKEY_WOW6464KEY = 0x10000
const ERROR_FILE_NOT_FOUND = 2

function openAdvapi32() {
  return dlopen("advapi32.dll", {
    RegGetValueW: { args: ["i64", "ptr", "ptr", "u32", "ptr", "ptr", "ptr"], returns: "i32" },
  })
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
