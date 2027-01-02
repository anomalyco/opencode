/**
 * Auto-capture: end-of-task memory candidates that the user confirms.
 *
 * Flow:
 *   1. During a task the model may call `memory_capture` with 1–3 candidate facts
 *      (or, if it did not, the plugin builds a fallback candidate from the task
 *      request + final assistant summary when the turn used tools).
 *   2. Candidates are stored in <memoryRoot>/pending.json — NOT in memory yet.
 *   3. When the session goes idle the plugin asks the user with a real OpenCode form
 *      (boolean per candidate). Accepted candidates are written to memory with
 *      confirm=true; rejected ones are dismissed. If forms are unavailable
 *      (non-interactive run) a synthetic message lists `/memory save <id>` commands.
 *
 * Secrets are rejected at queue time and never stored. Sensitive / instruction-like
 * content is queued flagged and still goes through the normal confirmation path.
 */

import * as crypto from "node:crypto"
import * as path from "node:path"
import { readJson, writeJsonAtomic } from "./store.ts"
import { redactSecrets, scanText } from "./security.ts"
import {
  MEMORY_SCOPES,
  MEMORY_TYPES,
  MemoryEngine,
  normalizeSummary,
  type AddMemoryResult,
  type MemoryScope,
  type MemoryType,
} from "./memory.ts"

export interface CaptureCandidate {
  id: string
  scope: MemoryScope
  type: MemoryType
  content: string
  summary: string
  tags: string[]
  reason?: string
  createdAt: string
  /** Project the candidate was created in (so accepting later writes to the right project file). */
  projectKey: string
  sessionId?: string
  source: "model" | "fallback"
  /** Sensitive or instruction-like content: user approval is the confirmation. */
  needsConfirm?: boolean
  flags?: string[]
  askedAt?: string
  formId?: string
}

export interface CaptureSettings {
  /** Master switch for auto-capture (hint + end-of-task question). Default true. */
  autoCapture: boolean
  /** Build a fallback candidate when the model proposed none. Default true. */
  fallbackCapture: boolean
  /** Minimum successful tool calls in a turn before the fallback candidate is built. Default 1. */
  minTools: number
  /** Write troubleshooting lines to <memoryRoot>/debug.log. Default false. */
  debug: boolean
}

interface PendingFile {
  schemaVersion: 1
  candidates: CaptureCandidate[]
}

export interface AddCandidateInput {
  scope: MemoryScope
  type: MemoryType
  content: string
  summary?: string
  tags?: string[]
  reason?: string
  projectKey: string
  sessionId?: string
  source: "model" | "fallback"
}

export type AddCandidateResult =
  | { ok: true; candidate: CaptureCandidate; duplicate?: boolean }
  | { ok: false; reason: "secret" | "invalid"; message: string; redacted?: string }

export interface FallbackInput {
  userText: string
  assistantText?: string
  tools: string[]
  projectKey: string
  sessionId?: string
}

const MAX_PENDING = 100
const MAX_CONTENT = 4000

function newCandidateId(): string {
  return `cap_${Date.now().toString(36)}_${crypto.randomBytes(3).toString("hex")}`
}

function cleanText(text: string): string {
  return String(text ?? "").replace(/\s+/g, " ").trim()
}

const DEFAULT_SETTINGS: CaptureSettings = { autoCapture: true, fallbackCapture: true, minTools: 1, debug: false }

export class CaptureStore {
  root: string
  now: () => string

  constructor(opts: { root: string; now?: () => string }) {
    this.root = opts.root
    this.now = opts.now ?? (() => new Date().toISOString())
  }

  get pendingFile(): string {
    return path.join(this.root, "pending.json")
  }

  get settingsFile(): string {
    return path.join(this.root, "settings.json")
  }

  getSettings(): CaptureSettings {
    const raw = readJson<Partial<CaptureSettings>>(this.settingsFile, () => ({}))
    return {
      autoCapture: typeof raw.autoCapture === "boolean" ? raw.autoCapture : DEFAULT_SETTINGS.autoCapture,
      fallbackCapture: typeof raw.fallbackCapture === "boolean" ? raw.fallbackCapture : DEFAULT_SETTINGS.fallbackCapture,
      minTools: typeof raw.minTools === "number" && raw.minTools >= 0 ? raw.minTools : DEFAULT_SETTINGS.minTools,
      debug: typeof raw.debug === "boolean" ? raw.debug : DEFAULT_SETTINGS.debug,
    }
  }

  setSettings(patch: Partial<CaptureSettings>): CaptureSettings {
    const next = { ...this.getSettings(), ...patch }
    writeJsonAtomic(this.settingsFile, next)
    return next
  }

  private load(): PendingFile {
    const file = readJson<PendingFile>(this.pendingFile, () => ({ schemaVersion: 1, candidates: [] }))
    if (!Array.isArray(file.candidates)) file.candidates = []
    return file
  }

  private save(file: PendingFile): void {
    writeJsonAtomic(this.pendingFile, file)
  }

  listPending(): CaptureCandidate[] {
    return this.load().candidates
  }

  get(id: string): CaptureCandidate | undefined {
    return this.load().candidates.find((c) => c.id === id)
  }

  addCandidate(input: AddCandidateInput): AddCandidateResult {
    if (!MEMORY_SCOPES.includes(input.scope)) {
      return { ok: false, reason: "invalid", message: `Invalid scope "${input.scope}". Use: ${MEMORY_SCOPES.join(", ")}` }
    }
    if (!MEMORY_TYPES.includes(input.type)) {
      return { ok: false, reason: "invalid", message: `Invalid type "${input.type}". Use: ${MEMORY_TYPES.join(", ")}` }
    }
    const content = String(input.content ?? "").trim()
    if (!content) return { ok: false, reason: "invalid", message: "Candidate content is empty." }
    if (content.length > MAX_CONTENT) {
      return { ok: false, reason: "invalid", message: `Candidate content too long (${content.length} > ${MAX_CONTENT}).` }
    }
    const summary = normalizeSummary(content, input.summary)
    const scan = scanText(`${content}\n${summary}`)
    if (scan.secrets.length > 0) {
      return {
        ok: false,
        reason: "secret",
        message:
          "Refused: candidate looks like it contains a secret (" + scan.secrets.map((f) => f.label).join(", ") + "). Secrets are never stored.",
        redacted: redactSecrets(content),
      }
    }

    const file = this.load()
    const norm = content.toLowerCase().replace(/\s+/g, " ")
    const existing = file.candidates.find((c) => c.content.toLowerCase().replace(/\s+/g, " ") === norm)
    if (existing) return { ok: true, candidate: existing, duplicate: true }

    const reasons: string[] = []
    if (scan.sensitive.length > 0) reasons.push(...scan.sensitive.map((f) => `sensitive:${f.label}`))
    if (scan.injection.length > 0) reasons.push(...scan.injection.map((r) => `instruction-like:${r}`))

    const candidate: CaptureCandidate = {
      id: newCandidateId(),
      scope: input.scope,
      type: input.type,
      content,
      summary,
      tags: (input.tags ?? []).map((t) => String(t).trim().toLowerCase()).filter(Boolean).slice(0, 12),
      reason: input.reason ? String(input.reason).slice(0, 240) : undefined,
      createdAt: this.now(),
      projectKey: input.projectKey,
      sessionId: input.sessionId,
      source: input.source,
    }
    if (reasons.length > 0) {
      candidate.needsConfirm = true
      candidate.flags = reasons
    }

    file.candidates.push(candidate)
    if (file.candidates.length > MAX_PENDING) file.candidates.splice(0, file.candidates.length - MAX_PENDING)
    this.save(file)
    return { ok: true, candidate }
  }

  markAsked(ids: string[], formId?: string): void {
    const file = this.load()
    const ts = this.now()
    for (const id of ids) {
      const c = file.candidates.find((x) => x.id === id)
      if (!c) continue
      c.askedAt = ts
      if (formId) c.formId = formId
    }
    this.save(file)
  }

  remove(id: string): boolean {
    const file = this.load()
    const idx = file.candidates.findIndex((c) => c.id === id)
    if (idx < 0) return false
    file.candidates.splice(idx, 1)
    this.save(file)
    return true
  }

  dismiss(id: string | "all"): number {
    const file = this.load()
    const before = file.candidates.length
    if (id === "all") file.candidates = []
    else file.candidates = file.candidates.filter((c) => c.id !== id)
    this.save(file)
    return before - file.candidates.length
  }
}

/**
 * Write an accepted candidate into memory. Uses the candidate's original project key
 * so accepting later (from another project/session) still targets the right project file.
 */
export function saveCandidate(candidate: CaptureCandidate, memory: MemoryEngine): AddMemoryResult {
  const engine =
    candidate.projectKey && candidate.projectKey !== memory.projectKey
      ? new MemoryEngine({ root: memory.root, projectKey: candidate.projectKey, now: memory.now })
      : memory
  return engine.add({
    scope: candidate.scope,
    type: candidate.type,
    content: candidate.content,
    summary: candidate.summary,
    tags: candidate.tags,
    confirm: true,
    source: { kind: "session", sessionId: candidate.sessionId, note: candidate.reason },
  })
}

/** Build the heuristic fallback candidate when the model proposed nothing. */
export function buildFallbackCandidate(input: FallbackInput): AddCandidateInput {
  const task = cleanText(input.userText)
  const outcome = cleanText(input.assistantText ?? "")
  const tools = [...new Set(input.tools)].slice(0, 5)
  const outcomeText = outcome || (tools.length > 0 ? `Completed using tools: ${tools.join(", ")}` : "Completed")
  const content = `Task: ${task.slice(0, 200)}\nOutcome: ${outcomeText.slice(0, 320)}`
  const summary = task.slice(0, 110) || "Completed task"
  return {
    scope: "project",
    type: "lesson",
    content,
    summary,
    tags: ["auto-capture", ...tools.slice(0, 3)],
    reason: "Auto-captured from a completed task (fallback)",
    projectKey: input.projectKey,
    sessionId: input.sessionId,
    source: "fallback",
  }
}
