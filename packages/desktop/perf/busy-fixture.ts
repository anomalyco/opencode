// Deterministic "crazy-busy" fixture generator modeled strictly on
// `packages/desktop/apps/desktop/assets/fixture.json`. Deep-clones the base fixture first so
// every required field stays valid, then scales tabs, turns, subagent children, diffs, and files
// with a fixed Mulberry32 PRNG (zero randomness or wall-clock timestamps across runs).
import { createHash } from "node:crypto"
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"

export const BUSY_FIXTURE_VERSION = "1"
export const BUSY_ACTIVE_SESSION_ID = "ses_fx0001aaaaaaaaaaaaaaaaaa"

export interface BusyFixtureOptions {
  baseFixturePath?: string
  activeTurns?: number
  secondaryTurns?: number
  extraTabs?: number
  subagents?: number
  seed?: number
}

interface FixtureModel {
  id: string
  provider: string
  group?: string
  name?: string
  variants?: string[]
  limit?: { context?: number }
}

interface FixtureSession {
  id: string
  projectID: string
  agent: string
  model: { id: string; providerID: string; variant?: string }
  cost: number
  tokens: { input: number; output: number; reasoning: number; cache: { read: number; write: number } }
  time: { created: number; updated: number; idle?: number; viewed?: number }
  title: string
  location: { directory: string }
  parentID?: string
  outcome?: string
}

interface FixtureFileEntry {
  path: string
  type: "file" | "directory"
}

interface FixtureDiffEntry {
  file: string
  status: "added" | "modified" | "deleted"
  additions: number
  deletions: number
  patch: string
}

interface FixtureDoc {
  now: number
  home: string
  models: FixtureModel[]
  projects: Array<{ id: string; canonical: string; vcs?: string; sandboxes?: string[] }>
  sessions: FixtureSession[]
  messages: Record<string, Array<Record<string, unknown>>>
  open: string
  tabs: string[]
  files: FixtureFileEntry[]
  diffs: Record<string, FixtureDiffEntry[]>
  file_contents: Record<string, string>
  [key: string]: unknown
}

const DEFAULT_SEED = 0x52554e45
const DEFAULT_BASE_FIXTURE = resolve(import.meta.dir, "../apps/desktop/assets/fixture.json")

const LANGUAGES = ["rust", "typescript", "sql", "json", "bash"] as const

const TOPICS = [
  "stream reconnect jitter",
  "virtual list height clamping",
  "sidebar title truncation",
  "retained region invalidation",
  "cold chunk unpacking",
  "composer undo coalescing",
  "popover viewport clamping",
  "tab switch cache eviction",
  "subagent row lifecycle",
  "diff tree incremental fold",
  "update handoff identity",
  "glyph shaping ASCII fast path",
] as const

const PROSE_FRAGMENTS = [
  "The client opens one event stream and previously skipped silence checks after system sleep — leaving the socket half-open with no error event fired.",
  "Keeping a single pending reconnect attempt lets concurrent callers join in flight rather than racing two backoff timers… which used to double peak jitter.",
  "Inspecting the cached transcript page showed ‘stale’ row heights surviving across width changes whenever a narrow clamp skipped the trailing sentinel.",
  "We grouped the diagnostic summary into compact `·`-separated labels: “Ran 3 commands · Read 5 files · 0 errors” so the header stays scannable at 1280×820.",
  "Freezing immutable tail strings into compact slices trims per-turn heap overhead while keeping zero-copy rendering intact on rapid `Alt+Down` tab switches.",
  "Each worker drains pending deltas in bounded batches before updating tracked state — preventing coarse invalidations from waking idle sidebar panes.",
] as const

const CODE_SNIPPETS: Record<(typeof LANGUAGES)[number], string[]> = {
  rust: [
    "pub fn clamp_extent(height: f32, viewport: f32) -> f32 {\n    if !height.is_finite() {\n        return viewport.max(0.0);\n    }\n    height.max(viewport).min(1_000_000.0)\n}",
    "pub struct Backoff {\n    attempt: u32,\n    base_ms: u64,\n    cap_ms: u64,\n}\n\nimpl Backoff {\n    pub fn next_delay_ms(&mut self) -> u64 {\n        let shift = self.attempt.min(16);\n        self.attempt = self.attempt.saturating_add(1);\n        (self.base_ms << shift).min(self.cap_ms)\n    }\n}",
  ],
  typescript: [
    "export function joinInFlight<T>(current: Promise<T> | null, start: () => Promise<T>): Promise<T> {\n  if (current) return current\n  return start()\n}",
    "export function boundedSlice<T>(items: readonly T[], limit: number): T[] {\n  return items.length <= limit ? [...items] : items.slice(items.length - limit)\n}",
  ],
  sql: [
    "SELECT session_id, COUNT(*) AS rows, MAX(updated_at) AS latest\nFROM transcript_page\nWHERE archived = 0\nGROUP BY session_id\nORDER BY latest DESC\nLIMIT 50;",
    "CREATE INDEX IF NOT EXISTS idx_session_parent_updated\nON session (parent_id, updated_at DESC);",
  ],
  json: [
    '{\n  "version": "2.6.0",\n  "stream": { "watchdogMs": 25000, "healthyResetMs": 60000 },\n  "limits": { "batch": 64, "page": 200 }\n}',
  ],
  bash: [
    "set -eu\nbun run scripts/guardrails/private-strings.mjs\ngit diff --check",
  ],
}

/** Returns the default cache path for the generated busy fixture outside the repository. */
export function defaultBusyFixturePath(): string {
  const cacheDir = process.env.OPENCODE_PERF_CACHE ?? join(tmpdir(), "opencode-rune-perf")
  return join(cacheDir, "busy-fixture.json")
}

/**
 * Generates and writes the deterministic busy fixture to `outPath` if missing or stale.
 * Skips rewriting when the existing file matches the expected input digest.
 */
export function ensureBusyFixture(outPath: string, options: BusyFixtureOptions = {}): string {
  const target = resolve(outPath)
  const basePath = resolveBaseFixturePath(options.baseFixturePath)
  const baseRaw = readFileSync(basePath, "utf8")
  const normalized = normalizeOptions(options)
  const stamp = createHash("sha256")
    .update(BUSY_FIXTURE_VERSION)
    .update("\0")
    .update(JSON.stringify(normalized))
    .update("\0")
    .update(baseRaw)
    .digest("hex")
  const stampPath = `${target}.sha256`

  if (existsSync(target) && existsSync(stampPath)) {
    const prev = readFileSync(stampPath, "utf8").trim()
    if (prev === stamp) return target
  }

  const doc = buildBusyFixture(JSON.parse(baseRaw) as FixtureDoc, normalized)
  const serialized = JSON.stringify(doc)
  mkdirSync(dirname(target), { recursive: true })
  writeFileSync(target, serialized)
  writeFileSync(stampPath, `${stamp}\n`)
  return target
}

/** Builds the in-memory deterministic busy fixture object without writing to disk. */
export function generateBusyFixture(options: BusyFixtureOptions = {}): FixtureDoc {
  const basePath = resolveBaseFixturePath(options.baseFixturePath)
  const base = JSON.parse(readFileSync(basePath, "utf8")) as FixtureDoc
  return buildBusyFixture(base, normalizeOptions(options))
}

interface NormalizedOptions {
  activeTurns: number
  secondaryTurns: number
  extraTabs: number
  subagents: number
  seed: number
}

function normalizeOptions(options: BusyFixtureOptions): NormalizedOptions {
  return {
    activeTurns: options.activeTurns ?? 260,
    secondaryTurns: options.secondaryTurns ?? 120,
    extraTabs: options.extraTabs ?? 2,
    subagents: options.subagents ?? 16,
    seed: (options.seed ?? DEFAULT_SEED) >>> 0,
  }
}

function resolveBaseFixturePath(explicit?: string): string {
  const candidate = explicit ?? process.env.OPENCODE_PERF_BASE_FIXTURE ?? DEFAULT_BASE_FIXTURE
  const resolved = resolve(candidate)
  if (!existsSync(resolved)) throw new Error(`base fixture not found: ${resolved}`)
  return resolved
}

function mulberry32(seed: number): () => number {
  let state = seed >>> 0
  return () => {
    state = (state + 0x6d2b79f5) >>> 0
    let t = Math.imul(state ^ (state >>> 15), 1 | state)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

function pick<T>(rng: () => number, items: readonly T[]): T {
  return items[Math.floor(rng() * items.length)]!
}

function buildBusyFixture(base: FixtureDoc, opts: NormalizedOptions): FixtureDoc {
  const doc = structuredClone(base)
  const rng = mulberry32(opts.seed)
  const now = doc.now
  const primaryModel = doc.models[0] ?? { id: "example", provider: "example", variants: ["high"] }
  const altModel = doc.models[2] ?? primaryModel
  const mainProject = doc.projects[0] ?? { id: "6c756d656e000000", canonical: "/Users/demo/code/lumen" }
  const activeId = doc.open || doc.tabs[0] || BUSY_ACTIVE_SESSION_ID
  doc.open = activeId

  const makeModelRef = (idx: number) => {
    const m = idx % 5 === 0 ? altModel : primaryModel
    return { id: m.id, providerID: m.provider, variant: m.variants?.[m.variants.length - 1] ?? "high" }
  }

  // Ensure at least 8 + extraTabs open tabs with valid session rows.
  const existingIds = new Set(doc.sessions.map((s) => s.id))
  for (let i = 0; i < opts.extraTabs; i++) {
    const tabId = `ses_busy_tab_${String(i + 1).padStart(15, "0")}`
    if (!existingIds.has(tabId)) {
      const proj = doc.projects[i % doc.projects.length] ?? mainProject
      doc.sessions.push({
        id: tabId,
        projectID: proj.id,
        agent: "build",
        model: makeModelRef(i),
        cost: 1.25 + i * 0.4,
        tokens: { input: 4200, output: 3100, reasoning: 640, cache: { read: 38000, write: 1600 } },
        time: { created: now - 3_600_000, updated: now - (i + 1) * 30_000, idle: now - (i + 1) * 30_000, viewed: now - (i + 1) * 30_000 },
        title: `Audit ${TOPICS[i % TOPICS.length]} · ${i + 1} files`,
        location: { directory: proj.canonical },
      })
      existingIds.add(tabId)
    }
    if (!doc.tabs.includes(tabId)) doc.tabs.push(tabId)
  }

  // Add deterministic subagent child rows attached to the active session.
  const existingChildren = doc.sessions.filter((s) => s.parentID === activeId)
  const childIds: string[] = existingChildren.map((s) => s.id)
  for (let i = childIds.length; i < opts.subagents; i++) {
    const childId = `ses_busy_sub_${String(i + 1).padStart(15, "0")}`
    const topic = TOPICS[i % TOPICS.length]
    const created = now - (opts.subagents - i) * 45_000
    doc.sessions.push({
      id: childId,
      projectID: mainProject.id,
      agent: i % 2 === 0 ? "explore" : "general",
      model: makeModelRef(i + 1),
      cost: 0.14 + (i % 4) * 0.05,
      tokens: { input: 1600 + i * 80, output: 1100 + i * 60, reasoning: 320, cache: { read: 14000, write: 900 } },
      time: { created, updated: created + 18_000, idle: created + 18_000 },
      title: `Inspect ${topic} — pass ${i + 1}`,
      location: { directory: mainProject.canonical },
      parentID: activeId,
      outcome: "succeeded",
    })
    doc.messages[childId] = buildConversation({
      rng,
      sessionTag: `sub${String(i + 1).padStart(2, "0")}`,
      turns: 4,
      now: created + 18_000,
      dir: mainProject.canonical,
      makeModelRef,
      childIds: [],
      includeRich: false,
    })
    childIds.push(childId)
  }

  // Populate the active tab and two heavy secondary tabs for realistic scrolling and tab switching.
  doc.messages[activeId] = buildConversation({
    rng,
    sessionTag: "main",
    turns: opts.activeTurns,
    now,
    dir: mainProject.canonical,
    makeModelRef,
    childIds,
    includeRich: true,
  })

  for (let t = 1; t < doc.tabs.length; t++) {
    const tabId = doc.tabs[t]!
    const turns = t <= 2 ? opts.secondaryTurns : 24
    doc.messages[tabId] = buildConversation({
      rng,
      sessionTag: `tab${String(t).padStart(2, "0")}`,
      turns,
      now: now - t * 15_000,
      dir: mainProject.canonical,
      makeModelRef,
      childIds: [],
      includeRich: t <= 2,
    })
  }

  // Expand file tree entries, file contents, and git diffs deterministically.
  const existingFiles = new Set(doc.files.map((f) => f.path))
  const moduleDirs = [
    "src/stream/",
    "src/sidebar/",
    "src/timeline/",
    "src/composer/",
    "src/updater/",
    "src/layout/",
    "src/render/",
    "src/cache/",
  ]
  for (const dir of moduleDirs) {
    if (!existingFiles.has(dir)) {
      doc.files.push({ path: dir, type: "directory" })
      existingFiles.add(dir)
    }
    for (let f = 1; f <= 5; f++) {
      const ext = f % 2 === 0 ? "rs" : "ts"
      const filePath = `${dir}module_${String(f).padStart(2, "0")}.${ext}`
      if (existingFiles.has(filePath)) continue
      doc.files.push({ path: filePath, type: "file" })
      existingFiles.add(filePath)
      doc.file_contents[filePath] = ext === "rs"
        ? `// Module ${filePath}\n${CODE_SNIPPETS.rust[f % CODE_SNIPPETS.rust.length]}\n`
        : `// Module ${filePath}\n${CODE_SNIPPETS.typescript[f % CODE_SNIPPETS.typescript.length]}\n`
    }
  }

  const gitDiffs = Array.isArray(doc.diffs.git) ? doc.diffs.git : []
  const existingDiffFiles = new Set(gitDiffs.map((d) => d.file))
  for (let i = 0; i < 16; i++) {
    const file = `src/perf_area/handler_${String(i + 1).padStart(2, "0")}.ts`
    if (existingDiffFiles.has(file)) continue
    const additions = 12 + (i % 7) * 4
    const deletions = 2 + (i % 5) * 2
    gitDiffs.push({
      file,
      status: i % 4 === 0 ? "added" : "modified",
      additions,
      deletions,
      patch: [
        `diff --git a/${file} b/${file}`,
        i % 4 === 0 ? "--- /dev/null" : `--- a/${file}`,
        `+++ b/${file}`,
        "@@ -1,4 +1,9 @@",
        `+// Perf benchmark patch for ${TOPICS[i % TOPICS.length]}`,
        " export function handleBatch(size: number) {",
        "-  return size",
        "+  const clamped = Math.min(256, Math.max(1, size))",
        "+  return clamped",
        " }",
        "",
      ].join("\n"),
    })
    existingDiffFiles.add(file)
  }
  doc.diffs.git = gitDiffs

  return doc
}

function buildConversation(args: {
  rng: () => number
  sessionTag: string
  turns: number
  now: number
  dir: string
  makeModelRef: (idx: number) => { id: string; providerID: string; variant: string }
  childIds: string[]
  includeRich: boolean
}): Array<Record<string, unknown>> {
  const out: Array<Record<string, unknown>> = []
  const stepMs = 4_000
  const startMs = args.now - args.turns * stepMs
  let subagentCursor = 0

  for (let i = 0; i < args.turns; i++) {
    const created = startMs + i * stepMs
    const seq = String(i + 1).padStart(5, "0")
    const id = `msg_002b${args.sessionTag}${seq}busy00`
    const topic = TOPICS[i % TOPICS.length]

    if (i % 2 === 0) {
      const prompt = i === 0
        ? "The event stream drops after the laptop sleeps, and the sidebar stops updating until reload — can you inspect every caller and fix the jitter?"
        : `Step ${i / 2 + 1}: verify ${topic} across rapid scroll, tab switching, and ‘reconnect’ edge cases…`
      out.push({ id, type: "user", text: prompt, time: { created } })
      continue
    }

    const content: Array<Record<string, unknown>> = []
    if (args.includeRich || i % 4 === 1) {
      content.push({
        type: "reasoning",
        text: `Checking ${topic} invariants. ${pick(args.rng, PROSE_FRAGMENTS)} Next step — compare cached widths and verify zero extra allocations…`,
        time: { created: created + 120, completed: created + 980 },
      })
    }

    const lang = LANGUAGES[i % LANGUAGES.length]!
    const snippet = pick(args.rng, CODE_SNIPPETS[lang])
    const cmds = 1 + (i % 4)
    const reads = 2 + (i % 6)
    const edits = i % 3
    const summaryLabel = edits > 0
      ? `Ran ${cmds} commands · Read ${reads} files · Edited ${edits} files`
      : `Ran ${cmds} commands · Read ${reads} files`

    const paragraphs = [
      `### ${summaryLabel}`,
      "",
      `${pick(args.rng, PROSE_FRAGMENTS)} ${pick(args.rng, PROSE_FRAGMENTS)}`,
      "",
      `- **Scope**: \`${topic}\` — verified with deterministic fixture replay.`,
      `- **Summary**: ${summaryLabel} · kept ‘strict’ bounds on retry timers…`,
      "",
      `\`\`\`${lang}`,
      snippet,
      "```",
    ]

    if (args.includeRich && i % 6 === 1) {
      paragraphs.push(
        "",
        "| Stage | Before (ms) | After (ms) | Notes |",
        "| --- | ---: | ---: | --- |",
        `| View | ${(2.1 + (i % 5) * 0.2).toFixed(1)} | ${(1.4 + (i % 3) * 0.1).toFixed(1)} | Narrow stamp · cached |`,
        `| Paint | ${(3.8 + (i % 4) * 0.3).toFixed(1)} | ${(1.9 + (i % 2) * 0.1).toFixed(1)} | Zero extra shaping… |`,
        `| Encode | ${(0.9 + (i % 3) * 0.1).toFixed(1)} | ${(0.7 + (i % 2) * 0.1).toFixed(1)} | Steady at 120 Hz |`,
      )
    }

    content.push({ type: "text", text: paragraphs.join("\n") })

    if (args.includeRich && i % 4 === 1) {
      content.push(
        {
          type: "tool",
          id: `call_grep_${args.sessionTag}_${seq}`,
          name: "grep",
          executed: true,
          state: { status: "completed", input: { pattern: "EventSource|watchdog|Backoff" } },
          time: { created: created + 1_100, completed: created + 1_350 },
        },
        {
          type: "tool",
          id: `call_read_${args.sessionTag}_${seq}`,
          name: "read",
          executed: true,
          state: {
            status: "completed",
            input: { filePath: `${args.dir}/src/stream/module_01.ts`, offset: 1, limit: 40 },
          },
          time: { created: created + 1_400, completed: created + 1_650 },
        },
      )
    }

    if (args.childIds.length > 0 && subagentCursor < args.childIds.length && i % 8 === 3) {
      const childId = args.childIds[subagentCursor]!
      subagentCursor++
      content.push({
        type: "tool",
        id: `call_sub_${args.sessionTag}_${seq}`,
        name: "subagent",
        executed: true,
        state: {
          status: "completed",
          input: {
            agent: subagentCursor % 2 === 0 ? "explore" : "general",
            description: `Inspect ${topic} — pass ${subagentCursor}`,
            prompt: `Review ${topic} and report any redundant allocations.`,
          },
          metadata: { sessionID: childId, status: "completed" },
        },
        time: { created: created + 1_700, completed: created + 2_600 },
      })
    }

    out.push({
      id,
      type: "assistant",
      agent: "build",
      model: args.makeModelRef(i),
      content,
      time: {
        created,
        firstToken: created + 250,
        streamed: created + 3_100,
        completed: created + 3_250,
      },
      finish: "stop",
      cost: 0.04 + (i % 5) * 0.01,
      tokens: {
        input: 120 + i * 2,
        output: 380 + (i % 7) * 40,
        reasoning: 140,
        cache: { read: 24000 + i * 10, write: 600 },
      },
    })
  }

  return out
}

if (import.meta.main) {
  const out = process.argv[2] ?? defaultBusyFixturePath()
  const written = ensureBusyFixture(out)
  console.log(written)
}
