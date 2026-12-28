/**
 * Profile manager: isolated config, sessions, memory, skills and MCP/tool settings.
 *
 * OpenCode v2 has no native profile concept, but it resolves its global config from
 * `$XDG_CONFIG_HOME/opencode` (or OPENCODE_CONFIG_DIR) and its data (sessions DB,
 * plugin storage, logs) from `$XDG_DATA_HOME/opencode`. A profile is therefore a
 * pair of directories plus the environment that points OpenCode at them:
 *
 *   <profilesRoot>/<name>/config/opencode   -> XDG_CONFIG_HOME=<...>/config, OPENCODE_CONFIG_DIR=<...>/config/opencode
 *   <profilesRoot>/<name>/data/opencode     -> XDG_DATA_HOME=<...>/data
 *
 * Switching writes the active profile in <profilesRoot>/profiles.json. A running
 * OpenCode server cannot be re-rooted, so the switch takes effect on the next launch
 * (use `profile.ps1 run` / `opencode-profile` wrapper).
 */

import * as fs from "node:fs"
import * as os from "node:os"
import * as path from "node:path"
import { copyDir, readJson, removeDirIfExists, writeJsonAtomic } from "./store.ts"

export interface ProfileRecord {
  name: string
  createdAt: string
  copiedFrom?: string
}

export interface ProfilesRegistry {
  version: 1
  active: string
  profiles: ProfileRecord[]
}

export interface ProfileView {
  name: string
  isDefault: boolean
  active: boolean
  configHome: string
  dataHome: string
  configDir: string
  dataDir: string
  memoryRoot: string
  skillsDir: string
  createdAt?: string
  copiedFrom?: string
}

export interface ProfileManagerOptions {
  /** Root holding profiles.json and per-profile folders. */
  root?: string
  /** User home used for the implicit "default" profile. */
  home?: string
  now?: () => string
  /** Absolute path of the plugin directory to reference in fresh profile configs. */
  pluginPath?: string
  /** Environment used to detect which profile this process is running under (default process.env). */
  env?: Record<string, string | undefined>
}

export interface CreateProfileOptions {
  copyFrom?: string
  includeSessions?: boolean
  /** Copy only config (providers, MCP, agents, skills) — no memory/sessions data. */
  configOnly?: boolean
}

export const DEFAULT_PROFILE = "default"
const PROFILE_NAME_RE = /^[a-z0-9][a-z0-9_-]{0,30}$/

function defaultRegistry(): ProfilesRegistry {
  return { version: 1, active: DEFAULT_PROFILE, profiles: [] }
}

export class ProfileManager {
  root: string
  home: string
  now: () => string
  pluginPath?: string
  env: Record<string, string | undefined>

  constructor(opts: ProfileManagerOptions = {}) {
    this.root = opts.root ?? path.join(os.homedir(), ".config", "opencode-profiles")
    this.home = opts.home ?? os.homedir()
    this.now = opts.now ?? (() => new Date().toISOString())
    this.pluginPath = opts.pluginPath
    this.env = opts.env ?? process.env
  }

  get registryFile(): string {
    return path.join(this.root, "profiles.json")
  }

  registry(): ProfilesRegistry {
    const reg = readJson<ProfilesRegistry>(this.registryFile, defaultRegistry)
    if (!Array.isArray(reg.profiles)) reg.profiles = []
    if (!reg.active) reg.active = DEFAULT_PROFILE
    return reg
  }

  private save(reg: ProfilesRegistry): void {
    writeJsonAtomic(this.registryFile, reg)
  }

  private pathsFor(name: string): Pick<ProfileView, "configHome" | "dataHome" | "configDir" | "dataDir" | "memoryRoot" | "skillsDir"> {
    if (name === DEFAULT_PROFILE) {
      const configHome = path.join(this.home, ".config")
      const dataHome = path.join(this.home, ".local", "share")
      return {
        configHome,
        dataHome,
        configDir: path.join(configHome, "opencode"),
        dataDir: path.join(dataHome, "opencode"),
        memoryRoot: path.join(dataHome, "opencode", "memory"),
        skillsDir: path.join(configHome, "opencode", "skills"),
      }
    }
    const configHome = path.join(this.root, name, "config")
    const dataHome = path.join(this.root, name, "data")
    const configDir = path.join(configHome, "opencode")
    const dataDir = path.join(dataHome, "opencode")
    return {
      configHome,
      dataHome,
      configDir,
      dataDir,
      memoryRoot: path.join(dataDir, "memory"),
      skillsDir: path.join(configDir, "skills"),
    }
  }

  /** Profile implied by explicit config env vars of this process, if any. */
  private envProfile(): string | undefined {
    const explicit = this.env.OPENCODE_CONFIG_DIR || (this.env.XDG_CONFIG_HOME ? path.join(this.env.XDG_CONFIG_HOME, "opencode") : undefined)
    if (!explicit) return undefined
    const cur = path.resolve(explicit)
    for (const p of this.registry().profiles) {
      if (this.pathsFor(p.name).configDir === cur) return p.name
    }
    return undefined
  }

  private viewOf(name: string, reg: ProfilesRegistry): ProfileView | undefined {
    const active = this.getActive() === name
    if (name === DEFAULT_PROFILE) {
      return { name: DEFAULT_PROFILE, isDefault: true, active, ...this.pathsFor(name) }
    }
    const rec = reg.profiles.find((p) => p.name === name)
    if (!rec) return undefined
    return {
      name,
      isDefault: false,
      active,
      ...this.pathsFor(name),
      createdAt: rec.createdAt,
      copiedFrom: rec.copiedFrom,
    }
  }

  list(): ProfileView[] {
    const reg = this.registry()
    const out: ProfileView[] = [this.viewOf(DEFAULT_PROFILE, reg)!]
    for (const p of reg.profiles) {
      const view = this.viewOf(p.name, reg)
      if (view) out.push(view)
    }
    return out
  }

  /**
   * Active profile: if this process was launched with a profile's env (OPENCODE_CONFIG_DIR /
   * XDG_CONFIG_HOME pointing into a profile dir) that profile wins; otherwise the registry's
   * selected profile (used by the next `profile.ps1 run`).
   */
  getActive(): string {
    const reg = this.registry()
    const fromEnv = this.envProfile()
    if (fromEnv) return fromEnv
    if (reg.active !== DEFAULT_PROFILE && !reg.profiles.some((p) => p.name === reg.active)) {
      return DEFAULT_PROFILE
    }
    return reg.active
  }

  get(name: string): ProfileView | undefined {
    return this.viewOf(name, this.registry())
  }

  /** Environment variables that point OpenCode at the given profile. */
  envFor(name: string): Record<string, string> {
    const view = this.get(name)
    if (!view) throw new Error(`Profile "${name}" not found. Available: ${this.list().map((p) => p.name).join(", ")}`)
    return {
      XDG_CONFIG_HOME: view.configHome,
      XDG_DATA_HOME: view.dataHome,
      OPENCODE_CONFIG_DIR: view.configDir,
    }
  }

  create(name: string, opts: CreateProfileOptions = {}): ProfileView {
    if (name === DEFAULT_PROFILE) throw new Error(`"${DEFAULT_PROFILE}" is implicit and always exists.`)
    if (!PROFILE_NAME_RE.test(name)) {
      throw new Error(`Invalid profile name "${name}". Use lowercase letters, digits, "-" or "_" (max 31 chars).`)
    }
    const reg = this.registry()
    if (reg.profiles.some((p) => p.name === name)) throw new Error(`Profile "${name}" already exists.`)

    const view: ProfileView = { name, isDefault: false, active: reg.active === name, ...this.pathsFor(name) }
    fs.mkdirSync(view.configDir, { recursive: true })
    fs.mkdirSync(view.dataDir, { recursive: true })

    if (opts.copyFrom) {
      this.copyContents(opts.copyFrom, view, { includeSessions: opts.includeSessions, configOnly: opts.configOnly })
    }

    this.ensurePluginEntry(view.configDir)

    const record: ProfileRecord = { name, createdAt: this.now() }
    if (opts.copyFrom) record.copiedFrom = opts.copyFrom
    reg.profiles.push(record)
    this.save(reg)
    return { ...view, createdAt: record.createdAt, copiedFrom: record.copiedFrom, active: reg.active === name }
  }

  switch(name: string): { profile: ProfileView; env: Record<string, string> } {
    const reg = this.registry()
    const profile = this.viewOf(name, reg)
    if (!profile) {
      throw new Error(`Profile "${name}" not found. Available: ${this.list().map((p) => p.name).join(", ")}`)
    }
    reg.active = name
    this.save(reg)
    return { profile: { ...profile, active: true }, env: this.envFor(name) }
  }

  remove(name: string, opts: { purge?: boolean } = {}): boolean {
    if (name === DEFAULT_PROFILE) throw new Error(`The "${DEFAULT_PROFILE}" profile cannot be deleted.`)
    const reg = this.registry()
    const idx = reg.profiles.findIndex((p) => p.name === name)
    if (idx < 0) return false
    reg.profiles.splice(idx, 1)
    if (reg.active === name) reg.active = DEFAULT_PROFILE
    this.save(reg)
    if (opts.purge) removeDirIfExists(path.join(this.root, name))
    return true
  }

  /** Copy config/data from one profile into an existing destination profile. */
  migrate(from: string, to: string, opts: { includeSessions?: boolean } = {}): { copiedConfig: number; copiedData: number } {
    const dest = this.get(to)
    if (!dest) throw new Error(`Profile "${to}" not found.`)
    if (dest.isDefault) throw new Error(`Refusing to migrate into the default profile. Create a named profile instead.`)
    const res = this.copyContents(from, dest, { includeSessions: opts.includeSessions })
    this.ensurePluginEntry(dest.configDir)
    return res
  }

  private copyContents(from: string, dest: ProfileView, opts: { includeSessions?: boolean; configOnly?: boolean }): { copiedConfig: number; copiedData: number } {
    const source = this.get(from)
    if (!source) throw new Error(`Source profile "${from}" not found.`)
    const skipVolatile = new Set(["log", "tool-output", "shell", "repos", "worktree", "node_modules", ".git"])

    const copiedConfig = copyDir(source.configDir, dest.configDir, (_srcPath, name, isDir) => {
      if (isDir && skipVolatile.has(name)) return false
      // Never copy the background-service registration/secret file between profiles.
      if (!isDir && name === "service.json") return false
      return true
    })

    if (opts.configOnly) return { copiedConfig, copiedData: 0 }

    const copiedData = copyDir(source.dataDir, dest.dataDir, (_srcPath, name, isDir) => {
      if (isDir && skipVolatile.has(name)) return false
      if (!isDir) {
        if (/^opencode\.db/.test(name) && !opts.includeSessions) return false
        if (name.includes(".corrupt-") || name.includes(".tmp-")) return false
      }
      return true
    })
    return { copiedConfig, copiedData }
  }

  /** Make sure the profile's opencode.json references this plugin. */
  ensurePluginEntry(configDir: string, pluginPath: string | undefined = this.pluginPath): void {
    const file = path.join(configDir, "opencode.json")
    if (!pluginPath) return
    // If the plugin was copied into <configDir>/plugins/, OpenCode auto-discovers it;
    // listing it in `plugins` too would register it twice.
    const autoDir = path.join(configDir, "plugins", "persistent-memory")
    if (fs.existsSync(path.join(autoDir, "index.ts")) || fs.existsSync(path.join(autoDir, "package.json"))) return
    let config: any = null
    if (fs.existsSync(file)) {
      try {
        config = JSON.parse(fs.readFileSync(file, "utf8"))
      } catch {
        return // JSONC or unusual config: leave it untouched
      }
    }
    if (!config || typeof config !== "object") config = {}
    if (!config.$schema) config.$schema = "https://opencode.ai/config.json"
    if (!Array.isArray(config.plugins)) config.plugins = []
    const already = config.plugins.some((p: any) => p === pluginPath || (p && typeof p === "object" && p.package === pluginPath))
    if (!already) config.plugins.push(pluginPath)
    writeJsonAtomic(file, config)
  }
}
