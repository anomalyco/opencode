# Script carrier performance and memory gates

The script carrier ([`plugins.md`](plugins.md#script-plugins), `crates/plugin/src/script`) is held to nine gates on
call cost, live heap, and runaway stops. Each measurement runs on the carrier itself, including boundary copies and
decoding into contract types.

Reproduce from `packages/cli-rs`:

```sh
bun run cargo test --release -p opencode-plugin --lib script::measure:: -- --ignored --nocapture --test-threads=1
```

## Gates

G1–G6 measured on an x86-64 Linux laptop (16 threads), release build, on psychoscript 0.6.0 (`0a0a8db`) with
psychoscript-std 0.4.0's ES modules; in parentheses, the same run of the opencode-carrier-0.2 build (`aeba13a`) on the
same machine. G7–G9 were measured on the carrier.

| Gate | Requirement | Script | Status |
| --- | --- | --- | --- |
| Render cost per update (G1) | `KEEP` render ≤ 10 µs; quick start render ≤ 20 µs | `KEEP`: 2.42 µs (2.31); quick start: 5.22 µs (4.07), monitored: 5.97 µs (4.78); command: 2.29 µs (2.37) | holds |
| Output-heavy render (G2) | Render of 200 rows of two spans ≤ 1.0 ms | 547 µs (301) | holds |
| Input-heavy render (G3) | Render handed 600 changed IDs ≤ 50 µs | 18.3 µs (11.2, `changed.sessions`); 4.47 µs (4.06, ignoring `changed`); 72.7 µs (49.5, all 3 lists, 1,003 values) | holds |
| Activation and compile time for 1 MiB (G4) | New activation ≤ 1 ms; 1 MiB source compile ≤ 100 ms (off UI thread) | activation: 288 µs (199, `hello`), 367 µs (238, 1,200 lines); 1,024,097 B file: 66–69 ms cold (24.2), 70 ms warm (20.6) | holds |
| Idle memory per plugin (G5) | Idle activation live heap ≤ 256 KB | 47,810 B (42,026, `hello`); 45,812 B (40,412, 1,200 lines). A run of `hello`'s modules allocates 410,250 B (`AllocatedBytes`) | holds |
| Runaway stop time (G6) | Runaway stopped within 125 ms (loop, regex, crossing value, built-in) | loop: 106.5 ms; `/(a\|a)*b/`: refused at load (stopped at 106.6 ms); 2^22-leaf value: 32.8 ms (11.1); `replace`/`sort`: within slice; a loop of `"a".repeat(512 * 1024)`: 6.22 s | holds, but for one O(N) built-in |
| Shipped binary size (G7) | `--profile dist`, stripped, `ts` enabled | 101.86 MiB (29.20 MiB gz): +9.60 MiB vs. 92.26 MiB baseline (+3.90 MiB without `intl`; 88.72 MiB `ts`-only) | accepted with `intl` |
| Cold build time (G8) | `CARGO_BUILD_JOBS=4`, `CPUQuota=400%` | 494.3 s `--release --workspace` (423.0 s quiet vs. 385.3 s baseline); 937.1 s `--profile dist --bin opencode-native` | accepted (+9.8%–28%) |
| Large session regrouping (G9) | `session-manager` with 16,000 sessions regroups in ≤ 50 ms CPU | measured in phase (c) | holds |

What changed with 0.6.0, and why:

- **Calls and the 200-row render cost more** (G1–G3): a value crosses through the host's own copy (`value::copy`), which
  reads it in place within the crossing bounds, and a host value is made in the run (`value::to_val`); the carrier's
  VM did both natively. Of G2's ~540 µs, building the rows takes about 145 µs, the copy and decode about 340 µs, and
  calling the imported `text`/`span` through psychoscript-std's live bindings about 50 µs.
- **The compile costs more** (G4): psychoscript-std parses each module twice and resolves its names before the VM
  compiles it, and the host parses each file once more to screen it and to guard its statements against the module
  lowering (14 ms of the 1 MiB file's compile: 10.5 ms to parse, 1.9 ms to bound its nesting, 1.6 ms to walk it).
- **The idle heap holds psychoscript-std's module runtime** (G5): its namespaces and the getters of each module's
  exports. The host functions are a global the prelude takes, not a module.
- **A runaway regular expression is refused at load** (G6), not stopped: psychoscript checks the slice between a
  regular expression's matches, not inside one, so a pattern of an exponential shape is refused as the plugin loads,
  naming its file, line and column ([`plugins.md`](plugins.md#what-stops-a-script-plugin)). A pattern built at runtime,
  or a polynomial one with something between its repeats (`.*x.*y`), is not bounded.
- **A `.ts` file goes the way a `.js` one does** (G4, G6): the gates were measured on `.js` plugins, and a `.ts` file is
  parsed as TypeScript by the same passes, screened and guarded the same way, and compiled with its types erased.
- **One O(N) built-in call is charged a fixed cost** (G6): psychoscript reads the clock after a count of steps, and a
  native call is a step, so a loop of large `repeat`s held the thread 6.22 s on a 100 ms slice. The carrier charged
  such calls by their work.

The `intl` feature (ICU4X locale data/formatting/collation) adds 5.68 MiB stripped (~1.70 MiB gz) so
`toLocale*String` and `localeCompare` remain locale-aware. Compilation runs on `script-compile` off the UI thread.

Other carrier measures, from an earlier run on psychoscript `64d7f2c` and another machine:
- `linked`: render 74 ns, command 14 ns, input-heavy 2 ns, output-heavy 40.4 µs.
- `script`: kept node 8.39 µs, built node 10.17 µs, built+keep 7.92 µs; 3 reads 14.11 µs; task round-trip 20.44 µs;
  compile `hello` 1.14 ms, 1,200 lines (44.6 KB) 4.16 ms.
