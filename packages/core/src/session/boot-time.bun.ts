import { dlopen } from "bun:ffi"

let read: (() => bigint | undefined) | null | undefined

export function bootTimeNs() {
  try {
    if (read === undefined) read = nativeClock() ?? null
    const tick = read?.()
    return tick !== undefined && tick > 0n ? tick.toString() : undefined
  } catch {
    // Cache a missing native symbol, but allow a later attempt after a failed read.
    if (read === undefined) read = null
    return undefined
  }
}

function nativeClock() {
  if (process.platform === "darwin") {
    const libc = dlopen("/usr/lib/libSystem.B.dylib", {
      clock_gettime_nsec_np: { args: ["i32"], returns: "u64" },
    })
    const CLOCK_MONOTONIC_RAW = 4
    return () => libc.symbols.clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW)
  }
  if (process.platform === "win32") {
    const kernelbase = dlopen("kernelbase.dll", { QueryInterruptTime: { args: ["ptr"], returns: "void" } })
    const time = new BigUint64Array(1)
    return () => {
      kernelbase.symbols.QueryInterruptTime(time)
      return time[0] * 100n
    }
  }
  if (process.platform !== "linux") return
  // Bun's process.hrtime is process-relative and os.uptime rounds to seconds on Linux.
  const libc = linuxLibc()
  const time = new BigInt64Array(2)
  const CLOCK_BOOTTIME = 7
  return () => {
    if (libc.symbols.clock_gettime(CLOCK_BOOTTIME, time) !== 0) return
    return time[0] * 1_000_000_000n + time[1]
  }
}

function linuxLibc() {
  const symbols = { clock_gettime: { args: ["i32", "ptr"], returns: "i32" } } as const
  try {
    return dlopen("libc.so.6", symbols)
  } catch {
    return dlopen(`libc.musl-${process.arch === "arm64" ? "aarch64" : "x86_64"}.so.1`, symbols)
  }
}
