export * as WindowsDirectory from "./windows-directory.bun.js"

import { dlopen } from "bun:ffi"
import { lazy } from "../util/lazy.js"

/**
 * Windows' own directory (`C:\Windows`), read from the kernel. `%SystemRoot%` and `%windir%` are whatever the launching
 * process set. kernel32 is a KnownDLL, so it always loads from System32.
 */
export const system = lazy(() => {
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
})
