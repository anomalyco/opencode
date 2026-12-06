# E16: model search keeps the list order for equal scores

**TypeScript.** `DialogModel` ranks a search with `fuzzysort.go(needle, modelOptions(), { keys: ["title",
"category"] })` (`packages/tui/src/component/dialog-model.tsx:150-157`). fuzzysort returns equal scores in the order
its heap leaves them, which is never the input order: three tied rows given as 0, 1, 2 come back as 2, 1, 0. A search
for `openai` matches every OpenAI model only through its provider name, so they all tie, and GPT-5.6 Luna can show
above GPT-6.2 Sol.

**Rust.** Results are ordered by score, highest first; equal scores keep the list order: provider group, then the
server's order, which is newest release first. Free models first and favorites at open first, as in TypeScript. The
free models list does the same for its title search. `fuzzy` itself still returns fuzzysort's order.

**Reason.** The server orders models newest first (`packages/core/src/model.ts:258-260`), and the heap makes ties
look random ("5.6 shouldn't appear before newer models"). Searches without ties rank as in TypeScript, as the
`E.16/model-filter` fixture shows.