export * as ConfigHost from "./host.js"

import os from "os"
import path from "path"
import { execFile } from "child_process"
import { promisify } from "util"
import { isRecord } from "@opencode/util/record"

/** Without `bun:ffi` (the Node build), assume Windows' default directory rather than trust the environment. */
export const windowsDirectory = () => "C:\\Windows"

/** Node reads the effective user's account name from the user database, never `$USER`. */
export const userName = () => os.userInfo().username

/**
 * The `Config` string of `HKLM\SOFTWARE\Policies\opencode` in the 64-bit registry view, or undefined when it isn't
 * set. Without `bun:ffi` this asks reg.exe, which writes in the console code page, so non-ASCII text may not survive.
 */
export async function registryConfig() {
  const result = await promisify(execFile)(
    path.win32.join(windowsDirectory(), "System32", "reg.exe"),
    ["query", "HKLM\\SOFTWARE\\Policies\\opencode", "/v", "Config", "/reg:64"],
    { timeout: 10_000, windowsHide: true },
  ).catch((error: unknown) => {
    // reg.exe exits 1 when the key or value is missing, which means no policy is deployed.
    if (isRecord(error) && error.code === 1) return
    throw error
  })
  if (!result) return
  const value = parseRegistryConfig(result.stdout)
  if (value === undefined) throw new Error("reg.exe returned no Config REG_SZ value")
  return value
}

/** Reads the `Config` REG_SZ data from `reg.exe query <key> /v Config` output. */
export function parseRegistryConfig(output: string) {
  // The query names one value, so its data runs to the end of the output, line breaks included.
  const match = /^ +Config +REG_SZ {4}/m.exec(output)
  return match ? output.slice(match.index + match[0].length).trimEnd() : undefined
}
