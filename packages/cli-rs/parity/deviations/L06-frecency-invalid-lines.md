# L06: frecency lines with invalid values

**TypeScript.** `parseFrecency` (`packages/tui/src/prompt/frecency.tsx`) drops every line that is not an object with a
string `path` and finite numeric `frequency` and `lastOpen`, such as `null`, `5` or `{}`. The rest are keyed by path in
a `Map`, so paths keep insertion order when `lastOpen` ties, and sorted by subtracting `lastOpen` values, so `-0`
equals `0`.

**Rust.** `jsonl::parse_frecency` checks only for a string `path`, so it also keeps lines whose `frequency` or
`lastOpen` is missing or not a number. A later invalid line for a path therefore replaces an earlier valid one, where
TypeScript keeps the valid one. Lines are keyed in insertion order and sorted by numeric `lastOpen` with
`f64::total_cmp`, so a missing or non-numeric `lastOpen` sorts first and `-0` after `0`. Valid lines parse as in
TypeScript (`jsonl_parsers_match_typescript`).

**Reason.** Such lines are corruption that no client writes: `frequency` is a count and `lastOpen` is a timestamp.
Checking only the `path` affects nothing but corrupt files, and a total order keeps Rust's sort from panicking on the
lines it keeps.
