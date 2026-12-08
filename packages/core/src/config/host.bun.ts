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
