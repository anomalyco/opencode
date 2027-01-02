import type { DiscoverOptions } from "./service.js"

export function matchesVersion(version: string | undefined, options: DiscoverOptions) {
  if (options.version === undefined) return true
  if (version === undefined) return false
  if (typeof options.version === "function") return options.version(version)
  return version === options.version
}

/**
 * Whether a service of version `running` is older than the required version. Releases order by
 * `major.minor.patch`, and `0.0.0-dev-<n>[.<m>]` builds order numerically by run and attempt. Other builds
 * (such as `local`) and cross-kind pairs have no order: neither is older.
 */
export function older(running: string, required: string) {
  const release = (version: string) => {
    const parts = version.split(/[-+]/)[0]?.split(".")
    if (parts === undefined || parts.length !== 3) return
    const major = parseComponent(parts[0])
    const minor = parseComponent(parts[1])
    const patch = parseComponent(parts[2])
    if (major === undefined || minor === undefined || patch === undefined) return
    if (major === 0 && minor === 0 && patch === 0) return
    return [major, minor, patch] as const
  }
  const dev = (version: string) => {
    if (!version.startsWith("0.0.0-dev-")) return
    const rest = version.slice("0.0.0-dev-".length)
    const dot = rest.indexOf(".")
    const run = parseComponent(dot === -1 ? rest : rest.slice(0, dot))
    const attempt = parseComponent(dot === -1 ? "0" : rest.slice(dot + 1))
    if (run === undefined || attempt === undefined) return
    return [run, attempt] as const
  }
  const runningRelease = release(running)
  const requiredRelease = release(required)
  if (runningRelease !== undefined && requiredRelease !== undefined) return less(runningRelease, requiredRelease)
  const runningDev = dev(running)
  const requiredDev = dev(required)
  return runningDev !== undefined && requiredDev !== undefined && less(runningDev, requiredDev)
}

function parseComponent(value: string | undefined) {
  if (value === undefined || !/^[0-9]+$/.test(value)) return
  const parsed = Number(value)
  return Number.isSafeInteger(parsed) ? parsed : undefined
}

function less(left: ReadonlyArray<number>, right: ReadonlyArray<number>) {
  const difference = left.findIndex((value, index) => value !== right[index])
  return difference !== -1 && left[difference] < right[difference]
}
