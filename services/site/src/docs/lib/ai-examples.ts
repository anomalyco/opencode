import { readdirSync } from "node:fs"
import { readFile } from "node:fs/promises"
import path from "node:path"

// The @opencode/ai docs pages (content/build/ai) show TypeScript and Rust code only as exact
// `// #region <id>` slices from real CI-tested example files:
// - TypeScript: packages/ai/examples/<topic>/<file>.ts (tested offline against cassettes in packages/ai)
// - Rust: packages/ai-rs/crates/opencode-ai/examples/<file>.rs (tested with `cargo test --examples`)
//
// Uses only Node stdlib APIs (`node:fs`, `node:path`) because Vite imports this module from
// `src/docs/vite.ts` under Node during `vite dev`.
const repository = path.join(import.meta.dirname, "../../../../..")
export const aiPages = path.join(repository, "services/site/src/docs/content/build/ai")
const tsExamplesDir = path.join(repository, "packages/ai/examples")
const rsExamplesDir = path.join(repository, "packages/ai-rs/crates/opencode-ai/examples")
const fence = /^```(\w+)([^\n]*)\n([\s\S]*?)^```$/gm

export type Examples = {
  /** Keyed by `<topic>/<file>#<region>`, plus `<topic>/<file>` when a file has a single region. */
  ts: Map<string, string>
  /** Keyed by `<file>#<region>`, plus `<file>` when a file has a single region. */
  rust: Map<string, string>
}

export async function loadExamples(): Promise<Examples> {
  const [ts, rust] = await Promise.all([
    loadDir(tsExamplesDir, ".ts", true),
    loadDir(rsExamplesDir, ".rs", false),
  ])
  return { ts, rust }
}

async function loadDir(dir: string, ext: string, nestedOnly: boolean) {
  const map = new Map<string, string>()
  const files = readdirSync(dir, { recursive: true, encoding: "utf8" })
    .map((file) => file.replaceAll("\\", "/"))
    .filter((file) => file.endsWith(ext) && (!nestedOnly || file.includes("/")))
    .toSorted()

  await Promise.all(
    files.map(async (file) => {
      const source = await readFile(path.join(dir, file), "utf8")
      const grouped = Object.groupBy(parseRegions(source), (region) => region.id)
      const entries = Object.entries(grouped)
      const base = file.slice(0, -ext.length)
      for (const [id, parts] of entries) {
        const code = (parts ?? []).map((part) => part.code).join("\n\n")
        map.set(`${base}#${id}`, code)
        if (entries.length === 1) map.set(base, code)
      }
    }),
  )
  return map
}

/** The page with every TypeScript and Rust fence synced verbatim from its example region. */
export function syncExamples(source: string, page: string, examples: Examples) {
  return source.replace(fence, (block, lang: string, meta: string) => {
    const title = /title="([^"]+)"/.exec(meta)?.[1]
    const region = /region="([^"]+)"/.exec(meta)?.[1]
    if (["ts", "typescript", "tsx", "js", "javascript"].includes(lang)) {
      const base = title?.replace(/\.ts$/, "")
      const key = base === undefined ? undefined : region ? `${base}#${region}` : base
      const code = key === undefined ? undefined : examples.ts.get(key)
      if (!key || code === undefined) {
        throw new Error(
          `${page}: a TypeScript block must reference a region in packages/ai/examples (use title="<topic>/<file>.ts"${region ? ` and region="${region}"` : ""})`,
        )
      }
      return `\`\`\`${lang}${meta}\n${code}\n\`\`\``
    }
    if (lang === "rust" || lang === "rs") {
      const base = title?.replace(/\.rs$/, "")
      const key = base === undefined ? undefined : region ? `${base}#${region}` : base
      const code = key === undefined ? undefined : examples.rust.get(key)
      if (!key || code === undefined) {
        throw new Error(
          `${page}: a Rust block must reference a region in packages/ai-rs/crates/opencode-ai/examples (use title="<file>.rs"${region ? ` and region="${region}"` : ""})`,
        )
      }
      return `\`\`\`${lang}${meta}\n${code}\n\`\`\``
    }
    return block
  })
}

export function pagesOf() {
  return readdirSync(aiPages, { recursive: true, encoding: "utf8" })
    .map((file) => file.replaceAll("\\", "/"))
    .filter((file) => file.endsWith(".mdx"))
    .map((file) => path.join(aiPages, file))
    .toSorted()
}

function parseRegions(text: string) {
  const lines = text.split("\n")
  return lines.flatMap((line, index) => {
    const id = /^\s*\/\/ #region (\S+)/.exec(line)?.[1]
    if (id === undefined) return []
    const end = lines.findIndex((next, at) => at > index && /^\s*\/\/ #endregion/.test(next))
    if (end === -1) throw new Error(`Region ${id} has no #endregion`)
    return [{ id, code: dedent(lines.slice(index + 1, end)) }]
  })
}

function dedent(lines: ReadonlyArray<string>) {
  const indent = Math.min(...lines.filter((line) => line.trim() !== "").map((line) => /^ */.exec(line)![0].length))
  return lines.map((line) => line.slice(indent)).join("\n").trimEnd()
}