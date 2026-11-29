import fs from "node:fs"
import fsp from "node:fs/promises"
import path from "node:path"
import { fileURLToPath } from "node:url"
import { Effect, Layer } from "effect"
import fuzzysort from "fuzzysort"
import ts from "typescript"
import { native } from "#native"
import { CodeAst } from "../src/ast/index.js"
import { Environment } from "../src/environment/index.js"
import { Location } from "../src/location.js"
import { ModelsDev } from "../src/models-dev.js"
import { Ripgrep } from "../src/ripgrep.js"
import { AbsolutePath } from "../src/schema.js"
import { ShellScan } from "../src/shell/scan.js"
import { VcsPatch } from "../src/vcs/patch.js"
import { AppNodeBuilder } from "../src/effect/app-node-builder.js"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "../test/fixture/location.js"

interface BenchResult {
  scenario: string
  mode: "baseline" | "rust"
  durationMs: number
  opsPerSec?: number
  itemsProcessed?: number
  rssBytes: number
  peakRssBytes: number
  heapUsedBytes: number
  heapTotalBytes: number
  deltaRssBytes: number
  deltaHeapBytes: number
  extra?: Record<string, unknown>
}

function readProcMemory(): { rss: number; peakRss: number } {
  try {
    const status = fs.readFileSync("/proc/self/status", "utf8")
    let rss = 0
    let peakRss = 0
    for (const line of status.split("\n")) {
      if (line.startsWith("VmRSS:")) rss = Number.parseInt(line.slice(6).trim(), 10) * 1024
      else if (line.startsWith("VmHWM:")) peakRss = Number.parseInt(line.slice(6).trim(), 10) * 1024
    }
    return { rss, peakRss }
  } catch {
    const m = process.memoryUsage()
    return { rss: m.rss, peakRss: m.rss }
  }
}

function gcNow() {
  if (typeof Bun !== "undefined" && typeof Bun.gc === "function") {
    Bun.gc(true)
  }
}

function measure<T>(scenario: string, mode: "baseline" | "rust", fn: () => T): { result: BenchResult; value: T } {
  gcNow()
  const memBefore = process.memoryUsage()
  const procBefore = readProcMemory()
  const t0 = performance.now()
  const value = fn()
  const durationMs = performance.now() - t0
  const memAfter = process.memoryUsage()
  const procAfter = readProcMemory()
  return {
    value,
    result: {
      scenario,
      mode,
      durationMs,
      rssBytes: procAfter.rss || memAfter.rss,
      peakRssBytes: procAfter.peakRss || memAfter.rss,
      heapUsedBytes: memAfter.heapUsed,
      heapTotalBytes: memAfter.heapTotal,
      deltaRssBytes: (procAfter.rss || memAfter.rss) - (procBefore.rss || memBefore.rss),
      deltaHeapBytes: memAfter.heapUsed - memBefore.heapUsed,
    },
  }
}

async function measureAsync<T>(
  scenario: string,
  mode: "baseline" | "rust",
  fn: () => Promise<T>,
): Promise<{ result: BenchResult; value: T }> {
  gcNow()
  const memBefore = process.memoryUsage()
  const procBefore = readProcMemory()
  const t0 = performance.now()
  const value = await fn()
  const durationMs = performance.now() - t0
  const memAfter = process.memoryUsage()
  const procAfter = readProcMemory()
  return {
    value,
    result: {
      scenario,
      mode,
      durationMs,
      rssBytes: procAfter.rss || memAfter.rss,
      peakRssBytes: procAfter.peakRss || memAfter.rss,
      heapUsedBytes: memAfter.heapUsed,
      heapTotalBytes: memAfter.heapTotal,
      deltaRssBytes: (procAfter.rss || memAfter.rss) - (procBefore.rss || memBefore.rss),
      deltaHeapBytes: memAfter.heapUsed - memBefore.heapUsed,
    },
  }
}

function makeRipgrepRuntime(cwd: string) {
  const ref = Location.Ref.make({ directory: AbsolutePath.make(cwd) })
  const locLayer = Layer.succeed(Location.Service, Location.Service.of(location(ref)))
  const appLayer = AppNodeBuilder.build(LayerNode.group([Ripgrep.node, Environment.node]), [
    Location.node.replace(locLayer),
  ])
  return { appLayer }
}

const [, , scenario, mode, corpusDir] = process.argv as [string, string, string, "baseline" | "rust", string]

async function main() {
  let out: BenchResult
  if (scenario === "file-index-ram" || scenario === "file-index-20k-ram") {
    const basePaths = await collectPaths(corpusDir)
    const paths =
      scenario === "file-index-20k-ram"
        ? Array.from({ length: 5 }, (_, k) => basePaths.map((p) => `ws_${k}/${p}`)).flat()
        : basePaths
    if (mode === "baseline") {
      const { result, value } = measure(scenario, mode, () => {
        const files = new Map<string, ReturnType<typeof fuzzysort.prepare>>()
        const dirs = new Map<string, ReturnType<typeof fuzzysort.prepare>>()
        for (const p of paths) {
          files.set(p, fuzzysort.prepare(p))
          const parts = p.split("/")
          for (let i = 0; i < parts.length - 1; i++) {
            const d = parts.slice(0, i + 1).join("/") + "/"
            if (!dirs.has(d)) dirs.set(d, fuzzysort.prepare(d))
          }
        }
        const queries = [
          "service",
          "button",
          "handler",
          "config",
          "auth",
          "router",
          "schema",
          "worker",
          "parser",
          "index",
        ]
        let totalHits = 0
        for (let r = 0; r < 5; r++) {
          for (const q of queries) {
            const all = [...files.values(), ...dirs.values()]
            totalHits += fuzzysort.go(q, all, { limit: 50 }).length
            fuzzysort.cleanup()
          }
        }
        return { files, dirs, totalHits }
      })
      out = {
        ...result,
        itemsProcessed: paths.length,
        extra: { entries: value.files.size + value.dirs.size, totalHits: value.totalHits },
      }
    } else {
      const idx = native.createFileIndex()
      const { result, value } = measure(scenario, mode, () => {
        const count = idx.populate(paths, "/")
        const queries = [
          "service",
          "button",
          "handler",
          "config",
          "auth",
          "router",
          "schema",
          "worker",
          "parser",
          "index",
        ]
        let totalHits = 0
        for (let r = 0; r < 5; r++) {
          for (const q of queries) {
            totalHits += idx.search(q, undefined, 50).length
          }
        }
        const stats = idx.stats()
        return { count, totalHits, stats }
      })
      out = {
        ...result,
        itemsProcessed: paths.length,
        extra: {
          entries: value.count,
          totalHits: value.totalHits,
          rustArenaBytes: value.stats.arena_bytes + value.stats.metadata_bytes,
        },
      }
      idx.destroy()
    }
  } else if (scenario === "models-dev-ram") {
    const snapshotPath = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src/models-dev/snapshot.txt")
    const rawSize = fs.statSync(snapshotPath).size
    const queries: ReadonlyArray<readonly [string, string]> = [
      ["anthropic", "claude-opus-4-8"],
      ["anthropic", "claude-haiku-5-5"],
      ["openai", "gpt-5.1"],
      ["openai", "gpt-4o-2024-11-20"],
      ["google", "gemini-flash-lite-latest"],
      ["google", "gemini-3.7-flash"],
      ["deepseek", "deepseek-v4-pro"],
      ["deepseek", "deepseek-v4-flash"],
      ["xai", "grok-4.6"],
      ["xai", "grok-4.20-0309-non-reasoning"],
      ["mistral", "mistral-large-latest"],
      ["mistral", "codestral-latest"],
      ["groq", "llama-3.1-8b-instant"],
      ["groq", "llama-3.3-70b-versatile"],
      ["opencode", "big-pickle"],
      ["opencode", "kimi-k3"],
      ["amazon-bedrock", "us.anthropic.claude-opus-5-5"],
      ["amazon-bedrock", "global.anthropic.claude-sonnet-4-6"],
      ["azure", "mistral-small-2503"],
      ["azure", "gpt-chat-latest"],
    ]
    if (mode === "baseline") {
      const { result, value } = await measureAsync(scenario, mode, async () => {
        const raw = await fsp.readFile(snapshotPath, "utf8")
        const snapshots = await Effect.runPromise(ModelsDev.decodeSnapshot(raw, false))
        const byProvider = new Map(
          snapshots.map((s) => [s.info.id as string, new Map(s.models.map((m) => [m.id as string, m]))]),
        )
        const resolved = queries.map(([providerId, modelId]) => byProvider.get(providerId)?.get(modelId))
        return { snapshots, resolved }
      })
      out = {
        ...result,
        itemsProcessed: value.resolved.filter(Boolean).length,
        extra: {
          rawBytes: rawSize,
          providers: value.snapshots.length,
          resolvedCount: value.resolved.filter(Boolean).length,
        },
      }
    } else {
      const { result, value } = await measureAsync(scenario, mode, async () => {
        const store = await Effect.runPromise(ModelsDev.openCatalogFile(snapshotPath))
        const resolved = queries.map(([providerId, modelId]) =>
          ModelsDev.getProviderModel(store, providerId, modelId, false),
        )
        const stats = store.stats()
        return { store, resolved, stats }
      })
      out = {
        ...result,
        itemsProcessed: value.resolved.filter(Boolean).length,
        extra: {
          rawBytes: rawSize,
          providers: value.stats.providers,
          models: value.stats.models,
          arenaBytes: value.stats.arenaBytes + value.stats.metadataBytes,
          resolvedCount: value.resolved.filter(Boolean).length,
        },
      }
      value.store.destroy()
    }
  } else if (scenario === "scan-find") {
    const { appLayer } = makeRipgrepRuntime(corpusDir)
    const { result, value } = await measureAsync(scenario, mode, async () => {
      return await Effect.runPromise(
        Effect.gen(function* () {
          const env = yield* Environment.Service
          const rg = yield* Ripgrep.Service
          let total = 0
          for (let i = 0; i < 10; i++) {
            const entries = yield* rg.find({ environment: env, cwd: corpusDir, pattern: "*", limit: 50_000 })
            total += entries.length
          }
          return total
        }).pipe(Effect.provide(appLayer)),
      )
    })
    out = { ...result, itemsProcessed: value, opsPerSec: (10 / result.durationMs) * 1000 }
  } else if (scenario === "scan-grep") {
    const { appLayer } = makeRipgrepRuntime(corpusDir)
    const { result, value } = await measureAsync(scenario, mode, async () => {
      return await Effect.runPromise(
        Effect.gen(function* () {
          const env = yield* Environment.Service
          const rg = yield* Ripgrep.Service
          let total = 0
          for (let i = 0; i < 10; i++) {
            const matches = yield* rg.grep({
              environment: env,
              cwd: corpusDir,
              pattern: "export (async )?function \\w+",
              limit: 2000,
            })
            total += matches.length
          }
          return total
        }).pipe(Effect.provide(appLayer)),
      )
    })
    out = { ...result, itemsProcessed: value, opsPerSec: (10 / result.durationMs) * 1000 }
  } else if (scenario === "shell-ast") {
    const commands: Array<[string, "bash" | "zsh" | "pwsh"]> = []
    for (let i = 0; i < 200; i++) {
      commands.push(
        [`FOO=bar_${i} git -C /repo status && npm run build -- --mode prod | tee out_${i}.log`, "bash"],
        [`echo "$(curl -s https://example.com/${i} | jq '.items[]')" && cd src/pkg_${i}`, "bash"],
        [`if [ -f file_${i}.txt ]; then cat <<'EOF' | grep needle\nhello ${i}\nEOF\nfi`, "bash"],
        [`print -r -- \${(q-)x_${i}} \${(ps:\\n:)text_${i}}; cd ~/work_${i}`, "zsh"],
        [`Get-ChildItem -Path C:\\work\\p${i} | Where-Object { $_.Length -gt 10 } | Set-Location`, "pwsh"],
      )
    }
    const { result, value } = measure(scenario, mode, () => {
      let count = 0
      for (const [cmd, dialect] of commands) {
        const res = dialect === "pwsh" ? ShellScan.scanPowerShell(cmd) : ShellScan.scan(cmd, dialect)
        if (res.kind === "scanned") count += res.commands.length
      }
      return count
    })
    out = {
      ...result,
      itemsProcessed: commands.length,
      opsPerSec: (commands.length / result.durationMs) * 1000,
      extra: { extractedCommands: value },
    }
  } else if (scenario === "code-ast") {
    const tsFiles = (await collectPaths(corpusDir))
      .filter((p) => p.endsWith(".ts") || p.endsWith(".tsx"))
      .slice(0, 500)
      .map((p) => ({ path: p, src: fs.readFileSync(path.join(corpusDir, p), "utf8") }))

    if (mode === "baseline") {
      const { result, value } = measure(scenario, mode, () => {
        let symbols = 0
        for (const f of tsFiles) {
          const sf = ts.createSourceFile(f.path, f.src, ts.ScriptTarget.Latest, false)
          ts.forEachChild(sf, (node) => {
            if (ts.isFunctionDeclaration(node) || ts.isInterfaceDeclaration(node) || ts.isClassDeclaration(node)) {
              symbols++
            }
          })
        }
        return symbols
      })
      out = {
        ...result,
        itemsProcessed: tsFiles.length,
        opsPerSec: (tsFiles.length / result.durationMs) * 1000,
        extra: { symbols: value, parser: "typescript-compiler-api" },
      }
    } else {
      const { result, value } = measure(scenario, mode, () => {
        let symbols = 0
        let nodes = 0
        for (const f of tsFiles) {
          const parsed = CodeAst.parse(f.path.endsWith(".tsx") ? "tsx" : "ts", f.src)
          symbols += parsed.symbols.length
          nodes += parsed.node_count
        }
        return { symbols, nodes }
      })
      out = {
        ...result,
        itemsProcessed: tsFiles.length,
        opsPerSec: (tsFiles.length / result.durationMs) * 1000,
        extra: { symbols: value.symbols, nodes: value.nodes, parser: "rust-tree-sitter" },
      }
    }
  } else if (scenario === "codebase-ast-dir") {
    if (mode === "baseline") {
      const allTs = (await collectPaths(corpusDir)).filter((p) => p.endsWith(".ts") || p.endsWith(".tsx"))
      const { result, value } = measure(scenario, mode, () => {
        let symbols = 0
        for (const rel of allTs) {
          const src = fs.readFileSync(path.join(corpusDir, rel), "utf8")
          const sf = ts.createSourceFile(rel, src, ts.ScriptTarget.Latest, false)
          ts.forEachChild(sf, (node) => {
            if (
              ts.isFunctionDeclaration(node) ||
              ts.isInterfaceDeclaration(node) ||
              ts.isClassDeclaration(node) ||
              ts.isTypeAliasDeclaration(node)
            ) {
              symbols++
            }
          })
        }
        return { files: allTs.length, symbols }
      })
      out = {
        ...result,
        itemsProcessed: value.files,
        opsPerSec: (value.files / result.durationMs) * 1000,
        extra: { symbols: value.symbols },
      }
    } else {
      const { result, value } = measure(scenario, mode, () => CodeAst.scanDirectory(corpusDir, { maxFiles: 20_000 }))
      out = {
        ...result,
        itemsProcessed: value.files_parsed,
        opsPerSec: (value.files_parsed / result.durationMs) * 1000,
        extra: { symbols: value.total_symbols, nodes: value.total_nodes, lines: value.total_lines },
      }
    }
  } else if (scenario === "diff-patch") {
    const hunk = Array.from({ length: 20_000 }, (_, i) => `+added ${i}\n-removed ${i}\n context ${i}\n`).join("")
    const patch = `--- a/big.ts\n+++ b/big.ts\n@@ -1,20000 +1,20000 @@\n${hunk}`
    const { result, value } = measure(scenario, mode, () => {
      let total = 0
      for (let i = 0; i < 20; i++) {
        const c = VcsPatch.countPatch(patch)
        total += c.additions + c.deletions
      }
      return total
    })
    out = { ...result, itemsProcessed: 20, opsPerSec: (20 / result.durationMs) * 1000, extra: { totalLines: value } }
  } else {
    throw new Error(`Unknown scenario: ${scenario}`)
  }

  console.log(`BENCH_JSON:${JSON.stringify(out)}`)
}

async function collectPaths(root: string): Promise<string[]> {
  const results: string[] = []
  async function walk(dir: string, relPrefix: string) {
    const entries = await fsp.readdir(dir, { withFileTypes: true })
    for (const e of entries) {
      if (e.name === ".git" || e.name === "node_modules" || e.name === "target") continue
      const rel = relPrefix ? `${relPrefix}/${e.name}` : e.name
      if (e.isDirectory()) {
        await walk(path.join(dir, e.name), rel)
      } else if (e.isFile()) {
        results.push(rel)
      }
    }
  }
  await walk(root, "")
  return results
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
