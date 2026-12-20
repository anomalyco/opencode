# perf: the launch bench

`launch.bench.ts` measures the app's launch with [strobe](https://github.com/anomalyco/strobe) from the process's spawn. The app profile it launches is `opencode-rune` in `packages/desktop/strobe.json` (the `packages/desktop` workspace root).

## Run it

```sh
# Is build B's launch faster than build A's? One series: a case and a target.
strobe bench perf/launch.bench.ts --base exe:<A>/opencode-desktop.exe --head exe:<B>/opencode-desktop.exe --filter warm --target small

# Every case once on one build, no verdict (does it start, do the milestones arrive).
strobe bench perf/launch.bench.ts --head exe:<B>/opencode-desktop.exe --check

# Where the time goes: a recording with stacks, then its hotspots and threads.
strobe record --bench perf/launch.bench.ts#warm --head exe:<B>/opencode-desktop.exe --target small
strobe query <rec> hotspots --thread main
strobe query <rec> threads --timeline
strobe open <rec>
```

`--why always` on a `bench` adds an attribution block (stacks) to each series.

| Case | The launch |
|---|---|
| `first` | A fresh profile, never run before (target `none`). |
| `first-desktop` | A fresh profile on a machine where OpenCode Desktop (the official app) left its database (target `none`): the first launch takes Desktop's windows, tabs and drafts. `desktop-profile.ts` makes the database (`OPENCODE_LAUNCH_DESKTOP_MB`, 64 by default). |
| `first-desktop-running` | The same while Desktop runs: its database has a WAL with frames, so the database and the WAL are read into memory (the WAL's committed frames applied) instead of the few pages a closed Desktop's file gives. |
| `first-new-build` | A profile an earlier run made, the exe a new file, none of the exe's own caches: the launch after an update. `OPENCODE_LAUNCH_PROFILE_BY=<older exe>` makes the profile with another build. |
| `cold` | The exe's pages not in memory, GPU shader cache cold. |
| `warm` | A later launch, everything cached. |

| Target | The profile and its server |
|---|---|
| `none` | No profile. |
| `small` | 5 projects, 12 sessions, a 10-message session open. |
| `big` | 40 projects, 4,800 sessions, a 10,000-message session open. |

The primary is `launch.first_frame` (the app's `frame.first.presented`). The other milestones are the app's own launch marks, printed by `--launch-marks` with each mark's time to the microsecond: `launch.main`, `launch.window`, `launch.input_ready`, `launch.server`, `launch.content_live`. A launch ends at `content_live`. A build from before 24 Nov 2026 prints no `main.entered` or `window.created`: set `OPENCODE_LAUNCH_EARLY=0` for it.

## What it needs

- **An exe per variant.** The bench never builds. Use CI's artifact (`build-opencode-rune-pr-windows-x64` of a pull request's run, the signed zip of a release) or a profiling build.
- **A packaged Windows build is two files:** `opencode-desktop.exe` (thin) loads the app from `opencode-desktop.dll` beside it. Keep them together: copy the folder, not the exe. `exe:<folder>/opencode-desktop.exe` is still the target; the bench makes both files cold or warm. The PDB with the app's names is `opencode_desktop_app.pdb` (beside the library).
- **A build with symbols for stacks.** CI's artifacts carry no PDB or dSYM, so their stacks do not resolve. A profiling build is `cargo build --profile perf -p opencode-desktop` (the `perf` profile in `Cargo.toml`: optimised as `release-quick`, 16 codegen units and no cross-crate LTO, with `line-tables-only` debuginfo kept for workspace crates and 9 hot Rune crates — `rune-runtime`, `rune-runtime-paint`, `rune-layout`, `rune-paint`, `rune-text`, `rune-render-core`, `rune-gpu`, `rune-host`, `rune-el` — while other external dependencies omit debuginfo via `package."*".debug = false`), which leaves `opencode-desktop.pdb` beside the exe on Windows. Read strobe's `! Coverage` line and its two resolved shares before trusting a hotspot table, and say which build a recording used.
- **A fixture server.** The app is started with `--server`; the bench does not start OpenCode's own. Either servers already running (`OPENCODE_LAUNCH_SERVER_SMALL`, `OPENCODE_LAUNCH_SERVER_BIG`: their URLs) or `OPENCODE_LAUNCH_FIXTURE=<script>`, started as `bun <script> --port <p> --projects <n> --sessions <n> --messages <n>` once per size (ports `OPENCODE_LAUNCH_PORT_SMALL` 5871 and `OPENCODE_LAUNCH_PORT_BIG` 5872). The fixture is not in this repository yet.
- **`cold` and `first-new-build` replace the variant's exe file** with a new file of the same bytes at the same path before each launch (an unbuffered copy): point them at a copy of a build, not at the only one.
- **A scanner's check of a new exe, paid before the timed launch.** A file named `staged` beside a variant's exe makes `cold` and `first-new-build` create a suspended process from the new file and end it before the timed launch, as the updater does to an exe it has staged and the setup to the one it installed. Two copies of one build, one with the file, compare the launch after an update with and without that step; in a folder a virus scanner reads it is most of the launch (dev-478 on Windows, where Defender scans: first frame 497 ms without, 45.7 ms with, `exp_b9fa23`).
- **`warm` and `first` start with the exe's pages in memory.** Before each of their launches the bench touches every page of the exe's image (Windows), as a launch a moment earlier leaves them. Without it a machine short of memory drops the pages between launches and a "warm" launch reads them again before `main` (`main` at 85-1,873 ms instead of 20 in 5 of 24 launches; with it 2 of 24). `OPENCODE_LAUNCH_WARM_EXE=0` turns it off.
- **A window nobody can see gives no `launch.painted`.** On a hidden desktop strobe reads no frame of the window (`NoPresentSource`); the first-frame clock is the app's own `frame.first.presented` mark either way.
- Profiles are made once per exe and size by two untimed launches of that exe and kept in `OPENCODE_LAUNCH_SCRATCH` (the system's temporary folder by default).

## content.bench.ts: from the window to content

A later launch that restores the session the window had open, against **OpenCode's own server** holding a real-size history (not the fixture): the app is given no `--server` and finds the server from `<state>/opencode/service.json`, as an installed copy does.

```sh
OPENCODE_BENCH_SERVER=http://127.0.0.1:<port> OPENCODE_BENCH_PASSWORD=<password> OPENCODE_BENCH_SESSION=<session id> \
  strobe bench perf/content.bench.ts --base exe:<A>/opencode-desktop.exe --head exe:<B>/opencode-desktop.exe --filter live
```

| Case | Ends at |
|---|---|
| `live` | `content.live`: the server answered and the open session's rows show. |
| `session` | `session.read.received`: the open session's newest page came from the server. |
| `settled` | The window's last change (its pixels: needs a desktop a person could see). |

Milestones: `launch.first_frame`, `launch.input_ready`, `launch.rows` (the first frame with the session's messages: the saved copy's), `launch.server`, `launch.content_live`, `launch.session_read`. No case ends at a row of the timeline: the saved copy puts the session's last turns in the first frame, so strobe finds them in its first read of the window and refuses to time them.

- The server is yours to start: any `opencode serve` whose port is not 4096 (the app's default address, which a launch falls back to when the registered server is away: the bench refuses to run while something listens there).
- `OPENCODE_BENCH_ENGINE=<folder>`: an installed browser engine (`<state>/co.anomaly.opencode/browser-engine/<version>` of a profile that has one), linked into each launch's home. Without it every launch starts the engine's download once its content is up.
- Layout shifts: start the app with `--launch-trace <file> --launch-trace-shifts` and read `shifts` in its line (frames in which an element on screen moved, how many moved, and the first of them by name). It walks every frame's elements, so it is off in a timed launch.
## The pinned strobe, beside another install

`perf/package.json` pins strobe (`@hona/strobe` 0.44.1). `bun install` in `perf/`, then `bunx strobe …` there runs that version whatever the machine has installed.

On a machine whose installed strobe is older and must stay as it is (its daemon and deep helper belong to other work), give the pinned one a state folder of its own: it keeps its recordings and experiments under `%LOCALAPPDATA%\strobe`, so start it with `LOCALAPPDATA` pointing at a scratch folder. It then leaves the installed state folder, daemon and helper alone (`strobe status` names them as another build; only `strobe up` would replace them, and that asks for admin rights).

```powershell
cd perf; bun install
$env:LOCALAPPDATA = 'C:\tmp\strobe-0441'    # this shell only
bunx strobe bench launch.bench.ts --base exe:<A>\opencode-desktop.exe --head exe:<B>\opencode-desktop.exe --filter warm --target small
```

What 0.44.1 does with this bench on Windows (24 Nov 2026, `exp_e20f7c`, `rec_7ecb5f`, the installed strobe 0.28.0):

- **A comparison runs about twice the pairs in the same time:** 31 pairs of the warm case in 124 s (a block is one launch, about 1.4 s), with looks at 8, 12, 18, 26 and 40 pairs. The verdict needs as many pairs as before: a 4 % change on a machine with other work was still `unclear` at 31.
- **Milestones are still timed from the spawn call.** There is no clock from `main` or from the process's creation, so a late `CreateProcess` is inside every `launch.*` value. Stages counted from `main` come from the app's own marks: `strobe run --base "bun <tail-loop.ts> <A> --n 1 --metric-lines" --head "… <B> …" --primary metric.frame_from_main_us` (the tool is not in this repository yet).
- **`strobe record --bench launch.bench.ts#warm` keeps no native samples** while the installed deep helper is another build's (`0 samples`: strobe's own sampler takes one sample per 2 ms of a thread's CPU and a launch's threads end first). Stacks of a launch still come from a process created suspended with `strobe record pid:<n> --probes deep` attached before it is resumed.
- Values print in µs (`--unit`), and `strobe run --plan` estimates the pairs and time of a command comparison without running it.

## launch-spans.ts: the steps after the first frame

A run with `--launch-trace <file>` records Rune's startup spans: the first frame's `on_ready` (`startup.ready`), the OS hooks (`startup.hooks`, each `startup.hook.*` inside it), the GPU's start (`startup.gpu.start`, holding `startup.gpu.warm_copy`, `startup.gpu.spawn` and maybe `startup.dxgi_probe`), the GPU-ready wakes (`startup.gpu.ready.<n>`) and the first input (`startup.input.first`). `--launch-marks` alone and an untraced run record none (`RUNE_STARTUP_SPANS=1` turns them on for any run). `launch.bench.ts` records none either: its measured launches print `--launch-marks`, and the trace of its profile launches is deleted.

```powershell
# One file per condition: the cold launches in one, the warm in another.
foreach ($i in 1..10) { & $exe --server $url --launch-trace "$work\warm.jsonl" --launch-trace-quit 4000 | Out-Null }
bun perf/launch-spans.ts "$work\cold.jsonl" "$work\warm.jsonl"          # --each: every launch; --json: for a script
```

- **Pairs.** A span is one step's `.begin` and `.end`. A step with one of them, or only an outcome (`skipped_cpu_only`), is unavailable in that launch, not zero; the table counts both.
- **No totals.** Spans nest and some end on another thread, so their times are never added up: each row names the tightest span it falls in.
- **Skipped lines.** A launch handed to a running copy (`windows: 0`), a run with no first frame (headless, failed), a build without spans and a cut-off line are counted and left out. Of two lines with one pid, the last counts.
- **A fair comparison.** At least 10 cold and 10 warm Windows launches of one exe, renderer, window size and session, with the same cache state and the same input (or none) at the same time. Compare one with an untraced or `--launch-marks` launch to see what recording costs.
## Not covered yet

The browser pane restored, an update pending. A window restored with its side panel open, two saved windows and a launch from a folder a virus scanner reads are measured by hand (the app's own launch trace under `strobe run`), not by a case here.

## macOS, started as the Dock starts it

strobe spawns its target as a child process. The Dock and Finder start an app through Launch Services, which costs about 20,000 to 55,000 µs more on an M4 MacBook Air (launchd starts the process, and AppKit waits for the open-application Apple event). `perf/macos-open.ts` is one such launch (`open -n -W -a <.app>`) for `strobe run`: it prints the app's own launch marks as `strobe:metric` lines, in µs from the kernel's start time of the process.

```sh
strobe run --base "bun perf/macos-open.ts /path/Old.app" --head "bun perf/macos-open.ts /path/New.app" \
  --primary metric.first_frame --metrics metric.input_ready,metric.content_live,metric.main,metric.resumed,metric.window
```

- Profiles `small` (the default), `first` and `cold` (a copy of the bundle at a new path); a fourth argument `child` starts the bundle's exe directly.
- The fixture server must already answer at `OPENCODE_LAUNCH_SERVER_SMALL`: a run that started one and left it behind is refused by strobe.
- The bundle must be signed (ad hoc is enough). A file added inside a signed bundle makes every later start from that path hang before `main`.
- For stacks, record the child launch (`strobe record --bench perf/launch.bench.ts#warm --head exe:<.app>/Contents/MacOS/opencode-desktop`) with the dSYM beside the bundle. macOS samples are untimed snapshots: rows are counts, not ms, and the sampler inflates `dlopen`.
## Linux, on a desktop session

`perf/linux-launch.ts` is the launch on a Linux desktop in one command, for a machine that has no strobe set up. It starts the app on the session it is run from (the real compositor and GPU), in a home of its own under the temporary folder, and prints each stage in µs from the spawn call: the app's own marks (`main.entered`, `window.create`, `window.native`, `gpu.adapter`, `gpu.device`, `renderer.ready`, `window.created`, `frame.first.presented`, `input.ready`).

```sh
bun perf/linux-launch.ts /usr/bin/opencode-rune        # or the path of an unpacked build; a second argument is the launches per case (5)
```

| Case | The launch |
|---|---|
| `first` | A fresh home: the first launch ever (that home's GPU shader cache and font cache cold). |
| `cold` | A later launch with the exe's pages dropped from the page cache first (`posix_fadvise`, no root): the first launch after a boot or an update. |
| `warm` | A later launch, everything in memory. |

- With no OpenCode server at `OPENCODE_LAUNCH_SERVER_SMALL` the app has nothing to list: `content.live` is left out and each launch ends by the app's own fallback, about 12 s after it starts (the whole run takes about 4 minutes).
- A published build's first launch of the home downloads the browser engine in the background (350 MB) and keeps it for the later ones; a build made without the release's engine pin fetches none. `OPENCODE_LAUNCH_SCRATCH` moves the home.
- A launch that goes wrong is listed under the table: how long the process ran, how it ended, and the app's last word on stderr. The app writes its trace as the last step of its quit, so a launch whose window came up and whose quit then stalled is counted by the marks it printed and listed as "the quit wrote no trace"; one that printed no mark drew nothing and is not counted.
- The app's clock on Linux starts at `/proc/self/stat`'s start time, which has 10 ms steps; the script counts from its own spawn call and `main.entered`'s wall-clock time instead.
- `launch.bench.ts` on Linux: `cold` and `first-new-build` drop the new file's pages (`linux-pages.ts`), `warm` and `first` read the exe into the page cache. Not run under strobe on Linux yet (24 Nov 2026): no Linux machine with a display; the published build starts under headless weston, headless sway and Xvfb, where the GPU is llvmpipe and nothing after `gpu.begin` says anything about a real GPU.

## PGO A/B & held-out verification (Windows x64 & macOS)

Before refreshing any checked-in profile under `apps/desktop/pgo/`, compare **three builds of one unchanged commit** (`PGO-off`, current shipping `old-PGO`, and staged candidate `new-PGO`) with the same toolchain, flags, and artifact layout. Never overwrite `apps/desktop/pgo/*.profdata` until held-out launch and frame metrics confirm a win over both `PGO-off` and current shipping.

### 1. Windows x64 shipped-DLL A/B (`opencode-desktop.exe` + `opencode-desktop.dll`)

Build all three variants through `apps/installer/scripts/package.ps1` using `-StageOnly` (or full archives) on one clean checkout:

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$src = (Resolve-Path .).Path
$triple = 'x86_64-pc-windows-msvc'
$work = Join-Path $env:TEMP ("opencode\pgo-ab-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null

$env:CARGO_TARGET_DIR = "$work\target"
$env:OPENCODE_RUNE_VERSION = '0.0.0-dev-1'
$env:OPENCODE_RUNE_BUILD_CHANNEL = 'dev'
$env:OPENCODE_RUNE_BUNDLE_CLI = '0'

# 1) PGO-off control (exact same thin loader + DLL layout, PGO disabled via -NoPgo / OPENCODE_NO_PGO=1 / OPENCODE_RUNE_PGO_USE=0)
pwsh -NoProfile -File apps/installer/scripts/package.ps1 -Out "$work\off" -Arch x64 -NoPgo -StageOnly

# 2) Current checked-in profile (baseline; -StaleProfileOk explicitly bypasses the Rune pin-mismatch
#    orphan guard so old-vs-off-vs-new A/B still applies the checked-in profile)
pwsh -NoProfile -File apps/installer/scripts/package.ps1 -Out "$work\old" -Arch x64 -StaleProfileOk -StageOnly

# 3) Train a candidate profile on the actual shipped DLL layout without touching apps/desktop/pgo/
#    Replace `<train-cmd>` with your training driver accepting `--exe <staged exe> --raw <dir>`.
pwsh -NoProfile -File apps/desktop/scripts/pgo.ps1 -Layout dll -Train "<train-cmd>" `
    -OutProfile "$work\candidate.profdata" -CoverageReport "$work\candidate-coverage.json"

# 4) Build the candidate package on the same unchanged tree
pwsh -NoProfile -File apps/installer/scripts/package.ps1 -Out "$work\new" -Arch x64 `
    -PgoProfile "$work\candidate.profdata" -StageOnly

# Verify identical thin loader across all variants and record DLL hashes/sizes
$offExe = "$work\off\stage\opencode-desktop.exe"
$oldExe = "$work\old\stage\opencode-desktop.exe"
$newExe = "$work\new\stage\opencode-desktop.exe"
if ((Get-FileHash $offExe).Hash -ne (Get-FileHash $oldExe).Hash -or (Get-FileHash $offExe).Hash -ne (Get-FileHash $newExe).Hash) {
    throw 'Thin loader mismatch across A/B variants.'
}
foreach ($v in 'off', 'old', 'new') {
    $dll = Get-Item "$work\$v\stage\opencode-desktop.dll"
    [pscustomobject]@{ variant = $v; dllBytes = $dll.Length; sha256 = (Get-FileHash $dll).Hash.ToLowerInvariant() }
}
```

### 2. Exact PE DLL coverage diagnostic

To measure how many functions in the current `opencode-desktop-library` PE DLL match an existing profile (without guessing from commit age):

```powershell
pwsh -NoProfile -File apps/desktop/scripts/release.ps1 -Target x86_64-pc-windows-msvc -Package opencode-desktop-library -Instrument
$dll = "$env:CARGO_TARGET_DIR\x86_64-pc-windows-msvc\release\opencode_desktop_app.dll"
bun scripts/pgo-rekey.mjs --counts apps/desktop/pgo/x86_64-pc-windows-msvc.profdata --names $dll `
    --out "$work\diag.profdata" --report "$work\coverage.json" --min-kept 0
Get-Content "$work\coverage.json"
```

`--min-kept 0` is diagnostic only; never ship its output without validating held-out performance (and use `--min-kept 90` when evaluating re-keying).

### 3. Held-out launch and fixture frame timing

1. **Cold & warm launch (with loopback fixture server):**
   ```powershell
   Push-Location perf
   try {
       $env:LOCALAPPDATA = "$work\strobe-state"
       $env:OPENCODE_LAUNCH_SCRATCH = "$work\launch"
       foreach ($case in 'cold', 'warm') {
           bunx --no-install strobe bench launch.bench.ts --base "exe:$offExe" --head "exe:$newExe" --filter $case --target small --pairs 12
           bunx --no-install strobe bench launch.bench.ts --base "exe:$oldExe" --head "exe:$newExe" --filter $case --target small --pairs 12
       }
   } finally { Pop-Location }
   ```
2. **Offline first-frame smoke check (no fixture server required; fresh app state, uncontrolled OS page cache):**
   ```powershell
   $fixture = Join-Path $src 'apps\desktop\assets\fixture.json'
   $env:OPENCODE_RUNE_OTEL = '0'
   $env:OPENCODE_RUNE_HOLD_UPDATER_DORMANT = '1'
   $rows = foreach ($pair in 1..12) {
       $order = if ($pair % 2) { 'off', 'new' } else { 'new', 'off' }
       foreach ($v in $order) {
           $dir = "$work\offline-$pair-$v"
           New-Item -ItemType Directory -Force "$dir\home", "$dir\tmp" | Out-Null
           $env:RUNE_DIRS_ROOT = $dir
           $env:OPENCODE_RUNE_HOME = $dir
           $trace = "$dir\launch.jsonl"
           $p = Start-Process -FilePath "$work\$v\stage\opencode-desktop.exe" -PassThru `
               -ArgumentList @('--fixture', "`"$fixture`"", '--scene', 'session', '--launch-trace', "`"$trace`"", '--launch-trace-quit', '2000')
           if (-not $p.WaitForExit(60000) -or $p.ExitCode -ne 0) { throw "Trial $pair/$v failed." }
           $r = Get-Content -Raw -LiteralPath $trace | ConvertFrom-Json
           [pscustomobject]@{ pair = $pair; variant = $v; firstFrameMs = $r.marks_ns.'frame.first.presented' / 1e6; firstFrameHostCpuMs = $r.io_first_frame.cpu_ns / 1e6 }
       }
   }
   $rows | Export-Csv "$work\offline-first-frame.csv" -NoTypeInformation
   $rows | Format-Table
   ```
3. **Held-out representative fixture frame timing:** replay fixed interactive scripts excluded from the training driver (for example, `--fixture apps/desktop/assets/fixture.json --scene demo --window-script apps/desktop/scripts/send.json` and `apps/desktop/scripts/scroll.json` are held-out only when not run by your training command; note `pgo-train-macos.sh` already runs both in headless macOS training, so macOS evaluations should use separate held-out scripts) against the same packaged loader (`opencode-desktop.exe` + `opencode-desktop.dll`), holding window size, display, and power plan constant. Normalize host UI thread CPU by actual presented frames and record per-frame p50/p95 elapsed work separately from sidecar CPU (Office/CEF).
4. **Path resolution:** PowerShell script parameters (`-PgoProfile`, `-PgoStamp`, `-OutProfile`, `-CoverageReport`, `-RawDir`) resolve relative paths against the current working directory, whereas `build-app.sh` resolves relative `OPENCODE_RUNE_PGO_PROFILE` / `OPENCODE_RUNE_PGO_STAMP` against the repository root. Pass absolute paths when invoking from outside the repo root.

### 4. macOS `release-thin` thin-vs-thin A/B

`build-app.sh` and `pgo-train-macos.sh` key profiles by `<triple>-<profile>.{profdata,txt}` (so `release-thin` never consumes fat `release` counts, and missing thin counts keep the unprofiled thin build):

```sh
# 1) Unprofiled thin control (order unchanged)
OPENCODE_RUNE_VERSION=0.0.0-dev-1 OPENCODE_RUNE_BUILD_CHANNEL=dev OPENCODE_RUNE_BUNDLE_CLI=0 \
  OPENCODE_RUNE_TARGET=aarch64-apple-darwin OPENCODE_RUNE_PROFILE=release-thin OPENCODE_RUNE_PGO_USE=0 \
  apps/desktop/scripts/build-app.sh "$WORK/off"

# 2) Instrumented thin training build + staged candidate profile (leaves startup-order.txt untouched)
OPENCODE_RUNE_VERSION=0.0.0-dev-1 OPENCODE_RUNE_BUILD_CHANNEL=dev OPENCODE_RUNE_BUNDLE_CLI=0 \
  OPENCODE_RUNE_TARGET=aarch64-apple-darwin OPENCODE_RUNE_PROFILE=release-thin OPENCODE_RUNE_PGO_TRAIN=1 \
  apps/desktop/scripts/build-app.sh "$WORK/train"
OPENCODE_RUNE_PROFILE=release-thin OPENCODE_RUNE_PGO_OUT="$WORK/aarch64-apple-darwin-release-thin" \
  apps/desktop/scripts/pgo-train-macos.sh "$WORK/train/OpenCode (Rune).app"

# 3) Profiled thin candidate build on the same unchanged tree
OPENCODE_RUNE_VERSION=0.0.0-dev-1 OPENCODE_RUNE_BUILD_CHANNEL=dev OPENCODE_RUNE_BUNDLE_CLI=0 \
  OPENCODE_RUNE_TARGET=aarch64-apple-darwin OPENCODE_RUNE_PROFILE=release-thin \
  OPENCODE_RUNE_PGO_PROFILE="$WORK/aarch64-apple-darwin-release-thin.profdata" \
  apps/desktop/scripts/build-app.sh "$WORK/new"
```

## Pre-release regression check

`perf/pre-release.ts` runs the Strobe regression suite across two built binaries or release tags, locally or across dedicated bare-metal macOS and Windows machines in parallel. It never invokes `cargo` or `rustc`, waits if a build compiler (`cargo`, `rustc`, `lld-link`) is active, writes unified `report.md` / `report.html` / `report.json` outputs, and scrubs personal home paths and tailnet hostnames from captured hotspots and reports.

> **Local bare-metal only — never run on CI.** Shared CI runners refuse or invalidate Strobe timing. Run this script only on dedicated local bare-metal macOS and Windows hardware; there is no CI Strobe workflow.

```sh
# Single machine (compare two local builds):
bun run packages/desktop/perf/pre-release.ts --base <old>/opencode-desktop.exe --head <new>/opencode-desktop.exe

# Single machine (compare two release tags):
bun run packages/desktop/perf/pre-release.ts --base-tag v2.6.4 --head-tag v2.6.5 --thorough

# Dual Windows + macOS in parallel (with per-host checkout paths and shell quoting):
bun run packages/desktop/perf/pre-release.ts --base-tag v2.6.4 --head-tag v2.6.5 \
  --machines win-box,mac-box --remote-cmd "ssh {host} --" \
  --remote-repo 'win-box=C:\work\opencode' --remote-shell win-box=pwsh \
  --remote-repo 'mac-box=~/opencode' --remote-shell mac-box=posix --thorough

# Quick dev-release check (8 pairs, --noworse 5%, skips memory probe & --why):
bun run packages/desktop/perf/pre-release.ts --base-tag v0.0.0-dev-1498 --head-tag v0.0.0-dev-1500 \
  --machines win-box,mac-box --remote-cmd "ssh {host} --" --quick

# Fast sanity check on cli() benches only (safe on locked sessions):
bun run packages/desktop/perf/pre-release.ts --base-tag v2.6.4 --head-tag v2.6.5 --headless-only --check-only
```

- **Presets:** `--quick` (8 pairs, `--noworse 5%`), `--standard` (default: 12 pairs, `--noworse 3%`, `--why always` on `native()` regressions), `--thorough` (16 pairs, `--noworse 2%`, adds `--probes memory --repeat 10` on `scroll-busy` and `streaming` plus `--why always` on `native()` regressions). On `update-restart.bench.ts`, the runner always adds `metric.update.full_dll_hashes=0%` and blocks whenever `update.full_dll_hashes > 0`.
- **Target kinds:** `cli()` suites (`binary-size`, `update-restart`, `interactions-headless`) receive folder variants (parent directory of the executable, or parent directory of `*.app` on macOS) plus `OPENCODE_PERF_BASE_EXE` / `OPENCODE_PERF_HEAD_EXE`, and skip `--why always` attribution. `native()` suites (`launch`, `interactions`, `streaming`) receive `exe:<path>`.
- **Release tags:** downloads the matching `opencode-desktop-{mac,win}-<arch>` archive via `gh release download` first, falling back to `https://opencode.ai/files/bin/<version>/` for `anomalyco/opencode` (used for the portable signed Windows `.zip` / `.tar.zst`, since GitHub Releases only attach the setup `.exe`). `--files-base` requires `https://`. Extracted builds are cached under `<tmpdir>/opencode-pre-release-cache`.
- **Remote-worker prerequisites & templating:** remote hosts need a matching repository checkout, `bun`, `strobe` (or `bun install` run inside `packages/desktop/perf/`), and the selected `.bench.ts` files checked out. Because `ssh` and remote exec wrappers start in the remote user's home directory, pass `--remote-repo [host=]<dir>` (and optionally `--remote-script [host=]<path>`) when hosts have different checkout paths. `--remote-cmd` performs a single-pass substitution of `{host}` and optional `{cmd}`; `--remote-shell [host=]auto|posix|pwsh|cmd|argv` controls quoting (auto-detecting `pwsh` for `-Command`/`-EncodedCommand`, `cmd` for `/c`, `posix` for `ssh` and `-c`, and raw `argv` otherwise). Workers return a bounded JSON envelope (`PRE_RELEASE_REPORT_BEGIN` … `PRE_RELEASE_REPORT_END`) over stdout, so no separate file-copy tool is required.
- **Exit codes:** `0` = `SHIP` (all executed series `better` / `same` / `no_worse`, and no unallowed skipped suites), `1` = `BLOCK` (at least one regression, leak, `update.full_dll_hashes > 0`, or execution failure), `2` = `INCONCLUSIVE` (zero regressions, but at least one series was `unclear`, `underpowered`, or `refused`, or a default suite was skipped without `--allow-missing`).
- `--save-html` writes per-experiment Strobe HTML reports in local single-machine mode only (ignored in `--machines` mode). Run `bun run packages/desktop/perf/pre-release.ts --help` for all flags.
