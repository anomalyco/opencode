export * as HiddenConsole from "./hidden-console.bun"

import { dlopen } from "bun:ffi"
import os from "node:os"

// AllocConsoleWithOptions was added in Windows 11 24H2 (build 26100).
const minimumBuild = 26100
// ALLOC_CONSOLE_MODE_NO_WINDOW creates a console with no HWND (GetConsoleWindow() === 0).
const allocConsoleModeNoWindow = 2
// STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE.
const standardHandles = [-10, -11, -12] as const
const invalidHandle = 0xffff_ffff_ffff_ffffn

/**
 * Attach a windowless console to a detached Windows service process so child processes spawned
 * without CREATE_NO_WINDOW (such as plugins, hooks, or Bun.$) inherit it instead of flashing a
 * visible console window. Preserves redirected standard handles and skips when already attached.
 * Returns the non-zero HRESULT when allocation fails, or undefined on success / no-op.
 */
export function attach(): number | undefined {
  if (process.platform !== "win32") return undefined
  const build = Number(os.release().split(".")[2])
  if (!Number.isInteger(build) || build < minimumBuild) return undefined

  // kernel32 is a KnownDLL, so it always loads from System32.
  const kernel32 = dlopen("kernel32.dll", {
    AllocConsoleWithOptions: { args: ["buffer", "ptr"], returns: "i32" },
    GetConsoleProcessList: { args: ["buffer", "u32"], returns: "u32" },
    GetStdHandle: { args: ["i32"], returns: "u64" },
    SetStdHandle: { args: ["i32", "u64"], returns: "i32" },
  })
  try {
    const attached = new Uint32Array(1)
    if (kernel32.symbols.GetConsoleProcessList(attached, attached.length) > 0) return undefined
    const handles = standardHandles.map((id) => [id, kernel32.symbols.GetStdHandle(id)] as const)
    // ALLOC_CONSOLE_OPTIONS: { mode: i32, useShowWindow: i32, showWindow: u16 (+ 2B pad) }.
    const options = new Int32Array([allocConsoleModeNoWindow, 0, 0])
    const status = kernel32.symbols.AllocConsoleWithOptions(options, null)
    if (status !== 0) return status
    for (const [id, handle] of handles) {
      if (handle !== invalidHandle) kernel32.symbols.SetStdHandle(id, handle)
    }
    return undefined
  } finally {
    kernel32.close()
  }
}
