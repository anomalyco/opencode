export * as JobOwner from "./owner.js"

import { readFileSync, readlinkSync } from "node:fs"
import { hostname } from "node:os"
import { Schema } from "effect"
import { lazy } from "../util/lazy.js"

export const Info = Schema.Struct({ host: Schema.String, pid: Schema.Int })
export type Info = typeof Info.Type

// A PID from another container can be invisible even on the same machine.
export const current = lazy((): Info | undefined => {
  try {
    const host =
      process.platform === "linux"
        ? `${readFileSync("/proc/sys/kernel/random/boot_id", "utf8").trim()}:${readlinkSync("/proc/self/ns/pid")}`
        : `${process.platform}:${hostname()}`
    return { host, pid: process.pid }
  } catch {
    return undefined
  }
})

export function exited(owner: Info) {
  if (owner.pid <= 0 || owner.pid > 0x7fffffff || owner.host !== current()?.host) return false
  try {
    process.kill(owner.pid, 0)
    return false
  } catch (error) {
    // EPERM and PID reuse are inconclusive. Only an absent process is safe to reclaim.
    return (error as NodeJS.ErrnoException).code === "ESRCH"
  }
}
