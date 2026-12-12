import { describe, expect, test } from "bun:test"
import path from "node:path"
import { loadExamples, pagesOf, syncExamples } from "~/docs/lib/ai-examples"

// The @opencode/ai docs pages show only exact #region slices from packages/ai/examples (run offline
// against recorded cassettes in packages/ai CI) and packages/ai-rs/crates/opencode-ai/examples
// (tested with `cargo test --examples`). Run `bun run sync:ai-examples` from services/site after
// updating an example.
const examples = await loadExamples()
const pages = await Promise.all(pagesOf().map(async (page) => ({ page, source: await Bun.file(page).text() })))

describe("@opencode/ai docs examples", () => {
  test("verifies all four AI docs pages", () => {
    expect(pages.map((p) => path.basename(p.page))).toEqual(["effect.mdx", "index.mdx", "media.mdx", "rust.mdx"])
  })

  test.each(pages.map((page) => [page.page.split("/content/")[1], page] as const))(
    "%s matches its example regions",
    (_, page) => {
      expect(syncExamples(page.source, page.page, examples)).toBe(page.source)
    },
  )

  test("runs under Node without Bun globals (vite dev runs under Node)", () => {
    const result = Bun.spawnSync(
      [
        "node",
        "-e",
        'import("./src/docs/lib/ai-examples.ts").then(m => m.loadExamples()).then(e => console.log(e.ts.size, e.rust.size))',
      ],
      { cwd: path.join(import.meta.dirname, "..") },
    )
    expect(result.exitCode).toBe(0)
  })

  test("rejects a TypeScript block that isn't an example region", () => {
    expect(() => syncExamples("```ts\nconst a = 1\n```", "page.mdx", examples)).toThrow("packages/ai/examples")
  })

  test("rejects a Rust block that isn't an example region", () => {
    expect(() => syncExamples("```rust\nfn main() {}\n```", "page.mdx", examples)).toThrow(
      "packages/ai-rs/crates/opencode-ai/examples",
    )
  })
})