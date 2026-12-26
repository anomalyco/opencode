import { scriptPath } from "../../script/path.ts"
// P-ORACLE for the autocomplete's ranking (`rank` in crates/tui/src/prompt/autocomplete/mod.rs): runs fuzzysort.go
// exactly as the `options` memo calls it (packages/tui/src/component/prompt/autocomplete.tsx:569-590), with its keys,
// scoreFn, threshold, and limit, over a corpus of the 244 keybind definitions as `/` commands and `@` mentions.
// Descriptions repeat in the corpus, so ties are covered, and every third command has an alias. Writes
// parity/fixtures/E.3/fuzzy.json; the Rust test expects the same order and the same alias shown on each row.
import fuzzysort from "../../../tui/node_modules/fuzzysort"
import { Definitions } from "../../../tui/src/config/keybind"
import { stripFileLineRange } from "../../../tui/src/prompt/parse"
import { records } from "../lib/records"

type Option = { display: string; description?: string; aliases?: string[] }
// The memo's own helper, the last function of the file.
const source = await Bun.file(new URL("../../../tui/src/component/prompt/autocomplete.tsx", import.meta.url)).text()
const helper = new Bun.Transpiler({ loader: "ts" }).transformSync(source.slice(source.indexOf("function matchedAlias(")))
const matchedAlias: (option: Option, search: string) => string | undefined = new Function(`${helper}; return matchedAlias`)()
const names = Object.entries(Definitions)
const corpus = {
  command: names.map(
    ([name, definition], index): Option => ({
      display: `/${name}`,
      description: definition.description,
      ...(index % 3 === 0 ? { aliases: [name.split(".").toReversed().join("."), "quit"] } : {}),
    }),
  ),
  reference: names.map(([name, definition]): Option => ({ display: `@${name}`, description: definition.description })),
}
const queries = ["s", "se", "ses", "session", "model", "mod fav", "prompt", "pr", "app", "x", "undo", "tab", "q", "zzz", "quit", "list."]

function go(mode: "command" | "reference", search: string) {
  const options = corpus[mode]
  return fuzzysort
    .go(stripFileLineRange(search), options, {
      keys: [
        (obj) => stripFileLineRange(obj.display.trimEnd()),
        ...(mode === "command" ? ["description" as const] : []),
        (obj) => obj.aliases?.join(" ") ?? "",
      ],
      threshold: mode === "reference" ? 0.5 : 0,
      limit: 10,
      scoreFn: (objResults) => {
        const displayResult = objResults[0]
        let score = objResults.score
        const prefix = mode === "reference" ? "@" : "/"
        if (
          (displayResult && displayResult.target.startsWith(prefix + search)) ||
          matchedAlias(objResults.obj, search)
        )
          score *= 2
        return score
      },
    })
    .map((result) => [options.indexOf(result.obj), matchedAlias(result.obj, search) ?? null])
}

const cases = (["command", "reference"] as const).flatMap((mode) =>
  queries.map((query) => ({ mode, query, results: go(mode, query) })),
)
const path = scriptPath(import.meta.url, "../fixtures/E.3/fuzzy.json")
await Bun.write(path, records({ corpus, cases }, ["corpus.*[]", "cases[]"]))
console.log(`oracle: E.3/fuzzy ${cases.length} cases`)
