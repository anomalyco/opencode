/**
 * Learned skills ("skillbook").
 *
 * - Skills proposed by the agent (e.g. after a repeated successful procedure)
 *   are stored in a registry with created date, source and approval status.
 * - Only user-approved + enabled skills are materialized as real SKILL.md files
 *   inside the native OpenCode skills directory (<configDir>/skills/<id>/SKILL.md),
 *   so discovery, description-based relevance and full-text loading keep using
 *   OpenCode's own skill mechanism and `skill` tool.
 * - Disabled skills stay on disk with `opencode/autoinvoke: false` (hidden from
 *   the model, still loadable explicitly by ID). Rejected/deleted ones are removed.
 */

import * as fs from "node:fs"
import * as path from "node:path"
import { readJson, writeJsonAtomic, removeDirIfExists } from "./store.ts"
import { redactSecrets, scanText } from "./security.ts"
import { tokenize } from "./memory.ts"

export type SkillStatus = "proposed" | "approved" | "rejected"

export interface SkillSource {
  kind: "session" | "tool" | "command" | "manual" | "procedure"
  sessionId?: string
  note?: string
}

export interface LearnedSkill {
  id: string
  name: string
  description: string
  content: string
  tags: string[]
  createdAt: string
  updatedAt: string
  source: SkillSource
  status: SkillStatus
  enabled: boolean
  approvedAt?: string
  rejectedAt?: string
  signature?: string
  usageCount: number
  lastUsedAt?: string
  file?: string
}

export interface ProcedureRecord {
  signature: string
  count: number
  tools: string[]
  sample: string
  firstAt: string
  lastAt: string
  suggestedCount?: number
  suggestedAt?: string
  skillId?: string
}

export interface SkillRegistry {
  schemaVersion: 1
  skills: LearnedSkill[]
  procedures: Record<string, ProcedureRecord>
}

export interface ProposeSkillInput {
  /** Display name; the ID is its kebab-case slug (or explicit `id`). */
  name: string
  id?: string
  description: string
  content: string
  tags?: string[]
  source?: SkillSource
  signature?: string
  /** Replace a previously approved skill with the same id. */
  overwrite?: boolean
}

export type ProposeSkillResult =
  | { ok: true; skill: LearnedSkill; updated?: boolean }
  | { ok: false; reason: "secret" | "invalid" | "exists"; message: string; skill?: LearnedSkill; redacted?: string }

export interface SkillBookOptions {
  /** Registry file path, e.g. <dataDir>/learned-skills/registry.json */
  registryFile: string
  /** Native skills dir to materialize into, e.g. <configDir>/skills */
  skillsRoot: string
  now?: () => string
  /** How many occurrences of the same procedure make a suggestion due (default 2). */
  suggestionThreshold?: number
}

const MAX_DESCRIPTION = 300
const MAX_CONTENT = 8000
const LEARNED_MARKER = "learned: true"

export function slugifySkill(name: string): string {
  return name
    .toLowerCase()
    .trim()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64)
}

export function isValidSkillId(id: string): boolean {
  return /^[a-z0-9]+(-[a-z0-9]+)*$/.test(id) && id.length >= 1 && id.length <= 64
}

export function renderSkillMarkdown(skill: LearnedSkill): string {
  const q = (v: string) => JSON.stringify(v)
  const lines = [
    "---",
    `name: ${q(skill.name)}`,
    `description: ${q(skill.description)}`,
    "metadata:",
    `  opencode/autoinvoke: ${skill.enabled ? "true" : "false"}`,
    "  learned: true",
    `  learned-id: ${q(skill.id)}`,
    `  source: ${q(skill.source.kind)}`,
    `  created: ${q(skill.createdAt)}`,
    `  approved: ${q(skill.approvedAt ?? "")}`,
    `  status: ${q(skill.approvedAt ? (skill.enabled ? "approved" : "disabled") : skill.status)}`,
  ]
  if (skill.tags.length > 0) lines.push(`  tags: ${JSON.stringify(skill.tags)}`)
  lines.push("---", "", skill.content.trim(), "")
  return lines.join("\n")
}

export class SkillBook {
  registryFile: string
  skillsRoot: string
  now: () => string
  suggestionThreshold: number

  constructor(opts: SkillBookOptions) {
    this.registryFile = opts.registryFile
    this.skillsRoot = opts.skillsRoot
    this.now = opts.now ?? (() => new Date().toISOString())
    this.suggestionThreshold = opts.suggestionThreshold ?? 2
  }

  load(): SkillRegistry {
    const reg = readJson<SkillRegistry>(this.registryFile, () => ({ schemaVersion: 1, skills: [], procedures: {} }))
    if (!Array.isArray(reg.skills)) reg.skills = []
    if (!reg.procedures || typeof reg.procedures !== "object") reg.procedures = {}
    return reg
  }

  save(reg: SkillRegistry): void {
    writeJsonAtomic(this.registryFile, reg)
  }

  list(filter: { status?: SkillStatus } = {}): LearnedSkill[] {
    const skills = this.load().skills
    const out = filter.status ? skills.filter((s) => s.status === filter.status) : skills
    return [...out].sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
  }

  get(id: string): LearnedSkill | undefined {
    return this.load().skills.find((s) => s.id === id)
  }

  dirFor(id: string): string {
    return path.join(this.skillsRoot, id)
  }

  fileFor(id: string): string {
    return path.join(this.dirFor(id), "SKILL.md")
  }

  private isLearnedDir(id: string): boolean {
    try {
      const raw = fs.readFileSync(this.fileFor(id), "utf8")
      return raw.includes(LEARNED_MARKER)
    } catch {
      return false
    }
  }

  propose(input: ProposeSkillInput): ProposeSkillResult {
    const name = String(input.name ?? "").trim()
    const id = input.id ? String(input.id).trim() : slugifySkill(name)
    if (!isValidSkillId(id)) {
      return {
        ok: false,
        reason: "invalid",
        message: `Invalid skill id "${id}". Use lowercase kebab-case (letters, digits, hyphens; max 64 chars).`,
      }
    }
    const description = String(input.description ?? "").trim()
    if (!description) return { ok: false, reason: "invalid", message: "Description is required (used for relevance detection)." }
    if (description.length > MAX_DESCRIPTION) return { ok: false, reason: "invalid", message: `Description too long (> ${MAX_DESCRIPTION} chars).` }
    const content = String(input.content ?? "").trim()
    if (!content) return { ok: false, reason: "invalid", message: "Skill content is empty." }
    if (content.length > MAX_CONTENT) return { ok: false, reason: "invalid", message: `Skill content too long (> ${MAX_CONTENT} chars).` }

    const scan = scanText(`${content}\n${description}`)
    if (scan.secrets.length > 0) {
      return {
        ok: false,
        reason: "secret",
        message: "Refused: skill content looks like it contains a secret (" + scan.secrets.map((f) => f.label).join(", ") + ").",
        redacted: redactSecrets(content),
      }
    }

    const reg = this.load()
    const ts = this.now()
    const tags = (input.tags ?? []).map((t) => String(t).trim().toLowerCase()).filter(Boolean).slice(0, 12)
    const existing = reg.skills.find((s) => s.id === id)
    if (existing) {
      if (existing.status === "approved" && !input.overwrite) {
        return {
          ok: false,
          reason: "exists",
          message: `Skill "${id}" already exists and is ${existing.status}. Pass overwrite=true to replace its content.`,
          skill: existing,
        }
      }
      existing.name = name || existing.name
      existing.description = description
      existing.content = content
      existing.tags = tags
      existing.updatedAt = ts
      existing.source = input.source ?? existing.source
      if (input.signature) existing.signature = input.signature
      if (existing.status === "rejected") {
        existing.status = "proposed"
        delete existing.rejectedAt
      }
      if (input.signature) this.linkProcedure(reg, input.signature, id)
      this.save(reg)
      return { ok: true, skill: existing, updated: true }
    }

    const skill: LearnedSkill = {
      id,
      name: name || id,
      description,
      content,
      tags,
      createdAt: ts,
      updatedAt: ts,
      source: input.source ?? { kind: "manual" },
      status: "proposed",
      enabled: false,
      usageCount: 0,
    }
    if (input.signature) skill.signature = input.signature
    reg.skills.push(skill)
    if (input.signature) this.linkProcedure(reg, input.signature, id)
    this.save(reg)
    return { ok: true, skill }
  }

  private linkProcedure(reg: SkillRegistry, signature: string, skillId: string): void {
    const proc = reg.procedures[signature]
    if (proc) proc.skillId = skillId
  }

  private materializeIn(skill: LearnedSkill): void {
    if (skill.status !== "approved") {
      this.cleanupLearnedDir(skill.id)
      delete skill.file
      return
    }
    const dir = this.dirFor(skill.id)
    fs.mkdirSync(dir, { recursive: true })
    const file = this.fileFor(skill.id)
    fs.writeFileSync(file, renderSkillMarkdown(skill), "utf8")
    skill.file = file
  }

  private cleanupLearnedDir(id: string): void {
    if (this.isLearnedDir(id)) removeDirIfExists(this.dirFor(id))
  }

  approve(id: string): LearnedSkill | undefined {
    const reg = this.load()
    const skill = reg.skills.find((s) => s.id === id)
    if (!skill) return undefined
    const ts = this.now()
    skill.status = "approved"
    skill.enabled = true
    skill.approvedAt = ts
    skill.updatedAt = ts
    delete skill.rejectedAt
    this.materializeIn(skill)
    this.save(reg)
    return skill
  }

  reject(id: string): LearnedSkill | undefined {
    const reg = this.load()
    const skill = reg.skills.find((s) => s.id === id)
    if (!skill) return undefined
    const ts = this.now()
    skill.status = "rejected"
    skill.enabled = false
    skill.rejectedAt = ts
    skill.updatedAt = ts
    this.cleanupLearnedDir(id)
    delete skill.file
    this.save(reg)
    return skill
  }

  enable(id: string): LearnedSkill | undefined {
    const reg = this.load()
    const skill = reg.skills.find((s) => s.id === id)
    if (!skill || skill.status !== "approved") return undefined
    skill.enabled = true
    skill.updatedAt = this.now()
    this.materializeIn(skill)
    this.save(reg)
    return skill
  }

  disable(id: string): LearnedSkill | undefined {
    const reg = this.load()
    const skill = reg.skills.find((s) => s.id === id)
    if (!skill || skill.status !== "approved") return undefined
    skill.enabled = false
    skill.updatedAt = this.now()
    this.materializeIn(skill)
    this.save(reg)
    return skill
  }

  remove(id: string): boolean {
    const reg = this.load()
    const idx = reg.skills.findIndex((s) => s.id === id)
    if (idx < 0) return false
    reg.skills.splice(idx, 1)
    this.cleanupLearnedDir(id)
    this.save(reg)
    return true
  }

  /** Materialize every approved skill and clean up files for non-approved ones. */
  syncAll(): { materialized: number; removed: number } {
    const reg = this.load()
    let materialized = 0
    let removed = 0
    for (const skill of reg.skills) {
      if (skill.status === "approved") {
        this.materializeIn(skill)
        materialized++
      } else if (this.isLearnedDir(skill.id)) {
        this.cleanupLearnedDir(skill.id)
        removed++
      }
    }
    // Orphan learned directories (registry entry deleted externally) are left alone on purpose.
    this.save(reg)
    return { materialized, removed }
  }

  /** Description/tag based relevance between task text and approved+enabled skills. */
  findRelevant(taskText: string, limit = 3): Array<{ skill: LearnedSkill; score: number }> {
    const taskTokens = new Set(tokenize(taskText))
    if (taskTokens.size === 0) return []
    const out: Array<{ skill: LearnedSkill; score: number }> = []
    for (const skill of this.load().skills) {
      if (skill.status !== "approved" || !skill.enabled) continue
      const descTokens = tokenize(`${skill.description} ${skill.name} ${skill.tags.join(" ")}`)
      let score = 0
      for (const t of descTokens) {
        if (taskTokens.has(t)) score += 2
        else if (taskText.toLowerCase().includes(t)) score += 1
      }
      for (const tag of skill.tags) {
        if (taskText.toLowerCase().includes(tag)) score += 2
      }
      if (score >= 3) out.push({ skill, score })
    }
    out.sort((a, b) => b.score - a.score)
    return out.slice(0, limit)
  }

  recordUsage(id: string): void {
    const reg = this.load()
    const skill = reg.skills.find((s) => s.id === id)
    if (!skill) return
    skill.usageCount += 1
    skill.lastUsedAt = this.now()
    this.save(reg)
  }

  recordProcedure(signature: string, info: { tools: string[]; sample: string }): ProcedureRecord {
    const reg = this.load()
    const ts = this.now()
    const existing = reg.procedures[signature]
    if (existing) {
      existing.count += 1
      existing.lastAt = ts
      existing.tools = [...new Set([...existing.tools, ...info.tools])].slice(0, 12)
      if (!existing.sample && info.sample) existing.sample = info.sample
    } else {
      reg.procedures[signature] = {
        signature,
        count: 1,
        tools: [...new Set(info.tools)].slice(0, 12),
        sample: info.sample.slice(0, 160),
        firstAt: ts,
        lastAt: ts,
      }
    }
    this.save(reg)
    return reg.procedures[signature]
  }

  /** Procedures repeated enough times that a skill proposal is due and was not suggested yet. */
  dueSuggestions(): ProcedureRecord[] {
    const reg = this.load()
    const threshold = this.suggestionThreshold
    const out: ProcedureRecord[] = []
    for (const proc of Object.values(reg.procedures)) {
      if (proc.skillId) continue
      if (proc.count < threshold) continue
      if (proc.suggestedCount !== undefined && proc.count < proc.suggestedCount + threshold) continue
      out.push(proc)
    }
    return out
  }

  markSuggested(signatures: string[]): void {
    const reg = this.load()
    const ts = this.now()
    for (const sig of signatures) {
      const proc = reg.procedures[sig]
      if (!proc) continue
      proc.suggestedCount = proc.count
      proc.suggestedAt = ts
    }
    this.save(reg)
  }

  stats() {
    const reg = this.load()
    const byStatus: Record<string, number> = { proposed: 0, approved: 0, rejected: 0 }
    for (const s of reg.skills) byStatus[s.status] = (byStatus[s.status] ?? 0) + 1
    return { total: reg.skills.length, byStatus, procedures: Object.keys(reg.procedures).length }
  }
}
