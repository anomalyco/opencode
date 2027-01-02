/**
 * Path resolution for the persistent-memory layer.
 *
 * OpenCode v2 stores global config in `$XDG_CONFIG_HOME/opencode` (default ~/.config/opencode)
 * and data in `$XDG_DATA_HOME/opencode` (default ~/.local/share/opencode).
 * Profiles work by pointing XDG_CONFIG_HOME / XDG_DATA_HOME (and OPENCODE_CONFIG_DIR)
 * at a profile-specific directory, so resolving paths from the environment gives
 * per-profile isolation for free.
 */

import * as os from "node:os"
import * as path from "node:path"
import * as crypto from "node:crypto"

export type EnvLike = Record<string, string | undefined>

export function resolveDataDir(env: EnvLike = process.env): string {
  if (env.OPENCODE_MEMORY_DATA_DIR) return path.resolve(env.OPENCODE_MEMORY_DATA_DIR)
  const base = env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share")
  return path.join(base, "opencode")
}

export function resolveConfigDir(env: EnvLike = process.env): string {
  if (env.OPENCODE_MEMORY_CONFIG_DIR) return path.resolve(env.OPENCODE_MEMORY_CONFIG_DIR)
  if (env.OPENCODE_CONFIG_DIR) return path.resolve(env.OPENCODE_CONFIG_DIR)
  const base = env.XDG_CONFIG_HOME || path.join(os.homedir(), ".config")
  return path.join(base, "opencode")
}

/** Root for memory files: <dataDir>/memory */
export function memoryRoot(env: EnvLike = process.env): string {
  return path.join(resolveDataDir(env), "memory")
}

/** Root for learned-skill registry: <dataDir>/learned-skills */
export function learnedSkillsRoot(env: EnvLike = process.env): string {
  return path.join(resolveDataDir(env), "learned-skills")
}

/** Native OpenCode skills directory for this config dir: <configDir>/skills */
export function skillsDir(env: EnvLike = process.env): string {
  return path.join(resolveConfigDir(env), "skills")
}

/** Stable short key for a project directory (used to isolate project-scoped memory). */
export function projectKey(directory: string): string {
  return crypto.createHash("sha256").update(path.resolve(directory)).digest("hex").slice(0, 16)
}

/** Directory where profile registry + profile folders live (independent from active profile env). */
export function profilesRoot(env: EnvLike = process.env): string {
  if (env.OPENCODE_PROFILES_DIR) return path.resolve(env.OPENCODE_PROFILES_DIR)
  return path.join(os.homedir(), ".config", "opencode-profiles")
}
