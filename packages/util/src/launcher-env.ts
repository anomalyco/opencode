const MARKER = "OPENCODE_LAUNCHER_ENV"

/**
 * Drops `OPENCODE_LAUNCHER_ENV` and every variable name it lists from `env`.
 * The standalone Node launcher sets these for its own extracted assets; child
 * shells, terminals, and uploaded session environments must not inherit them.
 */
export function stripLauncherEnv(
  env: Readonly<Record<string, string | undefined>>,
  platform: NodeJS.Platform = globalThis.process.platform,
): Record<string, string> {
  const normalize = platform === "win32" ? (name: string) => name.toUpperCase() : (name: string) => name
  const listed = Object.entries(env)
    .filter(([name, value]) => value !== undefined && normalize(name) === MARKER)
    .flatMap(([, value]) => (value ?? "").split(",").filter(Boolean).map(normalize))
  const excluded = new Set([MARKER, ...listed])
  return Object.fromEntries(
    Object.entries(env).filter(
      (entry): entry is [string, string] => entry[1] !== undefined && !excluded.has(normalize(entry[0])),
    ),
  )
}
