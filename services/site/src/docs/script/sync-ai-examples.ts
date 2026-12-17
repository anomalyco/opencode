// Copies exact #region slices from packages/ai/examples and packages/ai-rs/crates/opencode-ai/examples
// into the docs pages under content/build/ai (lib/ai-examples.ts). Run from services/site after changing an example.
import { loadExamples, pagesOf, syncExamples } from "../lib/ai-examples"

const examples = await loadExamples()
for (const page of pagesOf()) {
  const source = await Bun.file(page).text()
  const synced = syncExamples(source, page, examples)
  if (synced !== source) {
    await Bun.write(page, synced)
    console.log(`updated ${page}`)
  }
}