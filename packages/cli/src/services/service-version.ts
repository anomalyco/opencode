import { parseReleaseVersion } from "./updater-action"

/** Only ordered release numbers permit replacing a shared service; prereleases share their release's order. */
export function older(running: string, current: string) {
  const previous = parseReleaseVersion(running)
  const next = parseReleaseVersion(current)
  // Development builds have no release order and must not replace a user's running service.
  if (!previous || !next || previous.core === "0.0.0" || next.core === "0.0.0") return false
  return Bun.semver.order(previous.core, next.core) < 0
}
