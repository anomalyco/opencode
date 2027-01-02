#!/usr/bin/env bash
# Runs the self-contained `blood-ai` benchmark harness and emits one `blood.app-bench/1` JSONL row.
# Stages an isolated temp workspace containing only `src/` and `bench/` (zero `pkg/*` checkout).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BLOOD="blood"
STD_STORE=""
REV=""
BLOOD_VERSION=""
BLOOD_REV=""
BLOOD_IMAGE=""
REPS=5
ITERS=""
SMOKE=0
OUT=""
APPEND=""
TRY_WASM=0

usage() {
  cat >&2 <<'EOF'
usage: bench/run.sh [options]
  --blood <path>          Blood compiler binary (default: blood)
  --std-store <path>      Optional sealed std-store (or seed store directory)
  --rev <sha>             Override app rev in output row
  --blood-version <ver>   Override blood_version in output row
  --blood-rev <sha>       Override blood_rev in output row (default: unknown)
  --blood-image <#hex>    Override blood_image in output row
  --reps <N>              Measured benchmark repetitions (default: 5; 1 in --smoke)
  --iters <N>             Override per-workload iteration count (default: 10000; 2 in --smoke)
  --smoke                 Fast single-rep smoke check (--iters 2)
  --out <file>            Write JSONL row to file (default: stdout)
  --append <file>         Append JSONL row to file
  --wasm                  Attempt wasm32-unknown-unknown build (null if unsupported)
EOF
}

need_val() {
  if [[ "$#" -lt 2 ]]; then
    echo "bench/run.sh: missing value for $1" >&2
    exit 2
  fi
}

REPS_EXPLICIT=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --blood) need_val "$@"; BLOOD="$2"; shift 2 ;;
    --std-store) need_val "$@"; STD_STORE="$2"; shift 2 ;;
    --rev) need_val "$@"; REV="$2"; shift 2 ;;
    --blood-version) need_val "$@"; BLOOD_VERSION="$2"; shift 2 ;;
    --blood-rev) need_val "$@"; BLOOD_REV="$2"; shift 2 ;;
    --blood-image) need_val "$@"; BLOOD_IMAGE="$2"; shift 2 ;;
    --reps) need_val "$@"; REPS="$2"; REPS_EXPLICIT=1; shift 2 ;;
    --iters) need_val "$@"; ITERS="$2"; shift 2 ;;
    --smoke) SMOKE=1; shift ;;
    --out) need_val "$@"; OUT="$2"; shift 2 ;;
    --append) need_val "$@"; APPEND="$2"; shift 2 ;;
    --wasm) TRY_WASM=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "bench/run.sh: unknown option: $1" >&2; usage; exit 2 ;;
  esac
done

if [[ "$SMOKE" -eq 1 && "$REPS_EXPLICIT" -eq 0 ]]; then
  REPS=1
fi
if [[ ! "$REPS" =~ ^[1-9][0-9]*$ ]]; then
  echo "bench/run.sh: --reps must be a positive integer" >&2
  exit 2
fi
if [[ -n "$ITERS" && ! "$ITERS" =~ ^[1-9][0-9]*$ ]]; then
  echo "bench/run.sh: --iters must be a positive integer" >&2
  exit 2
fi

OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
IS_WIN=0
case "$OS" in
  mingw*|msys*|cygwin*) IS_WIN=1 ;;
esac

# Prefer python3, falling back to python (skipping broken Windows Store shims).
PYTHON=""
for cand in python3 python; do
  if command -v "$cand" >/dev/null 2>&1 && "$cand" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)' >/dev/null 2>&1; then
    PYTHON="$cand"
    break
  fi
done
if [[ -z "$PYTHON" ]]; then
  echo "bench/run.sh: python 3.9+ not found (tried python3, python)" >&2
  exit 1
fi

to_native_path() {
  if [[ "$IS_WIN" -eq 1 ]] && command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s' "$1"
  fi
}

abspath() {
  local resolved
  resolved="$("$PYTHON" -c 'import os, sys; print(os.path.abspath(sys.argv[1]))' "$(to_native_path "$1")" | tr -d '\r')"
  to_native_path "$resolved"
}

if [[ "$BLOOD" == */* || "$BLOOD" == *\\* ]]; then
  BLOOD="$(abspath "$BLOOD")"
fi
if ! command -v "$BLOOD" >/dev/null 2>&1; then
  echo "bench/run.sh: blood compiler not found" >&2
  exit 1
fi

SEED_DB=""
if [[ -n "$STD_STORE" ]]; then
  STD_STORE="$(abspath "$STD_STORE")"
  if [[ -f "$STD_STORE/sysroot.k2" ]]; then
    export BLOOD_STD_STORE="$STD_STORE"
  elif [[ -d "$STD_STORE" ]]; then
    SEED_DB="$STD_STORE"
  else
    echo "bench/run.sh: --std-store directory not found" >&2
    exit 2
  fi
fi

if [[ -n "$OUT" ]]; then
  OUT="$(abspath "$OUT")"
fi
if [[ -n "$APPEND" ]]; then
  APPEND="$(abspath "$APPEND")"
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/blood-ai-bench.XXXXXX")"
WORK="$(to_native_path "$WORK")"
trap 'rm -rf "$WORK"' EXIT

WS="$WORK/ws"
mkdir -p "$WS/bench"
cp -R "$ROOT/src" "$WS/src"
cp -R "$ROOT/bench/src" "$WS/bench/src"
cp "$ROOT/bench/package.blood" "$WS/bench/package.blood"

cat > "$WS/package.blood" <<'EOF'
Package {
    name: "ai"
    src: "src"
    deps: []
}
EOF

cat > "$WS/workspace.blood" <<'EOF'
Workspace {
    members: [
        ".",
        "bench",
    ]
}
EOF

prepare_db() {
  local db="$1"
  rm -rf "$db"
  if [[ -n "$SEED_DB" ]]; then
    cp -R "$SEED_DB" "$db"
    chmod -R u+w "$db" 2>/dev/null || true
  fi
}

# Isolate HOME, XDG_CACHE_HOME, BLOOD_CACHE_DIR, and the compiler object cache so cold
# compile/build timings cannot reuse $HOME/.cache/blood/objs or prior steps' per-user caches.
COLD_HOME="$WORK/home"
COLD_CACHE="$WORK/cache"
COLD_ENV=(env "HOME=$COLD_HOME" "XDG_CACHE_HOME=$COLD_CACHE" "BLOOD_CACHE_DIR=$COLD_CACHE" "BLOOD_OBJ_CACHE=0")

reset_isolated_home() {
  rm -rf "$COLD_HOME" "$COLD_CACHE"
  mkdir -p "$COLD_HOME" "$COLD_CACHE"
  chmod 700 "$COLD_CACHE" 2>/dev/null || true
}

time_cmd_ms() {
  local err_file="$1"
  shift
  "$PYTHON" - "$err_file" "$@" <<'PY' | tr -d '\r'
import subprocess, sys, time
err_path = sys.argv[1]
cmd = sys.argv[2:]
t0 = time.perf_counter()
with open(err_path, "wb") as ef:
    r = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=ef)
dt_ms = (time.perf_counter() - t0) * 1000.0
if r.returncode != 0:
    sys.stderr.buffer.write(open(err_path, "rb").read())
    sys.exit(r.returncode)
print(f"{dt_ms:.3f}")
PY
}
BVER_RAW="$("$BLOOD" --version 2>/dev/null | head -n 1 | tr -d '\r' || true)"
if [[ -z "$REV" ]]; then
  if REV="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null)"; then
    if [[ -n "$(git -C "$ROOT" status --porcelain 2>/dev/null)" ]]; then
      REV="${REV}-dirty"
    fi
  else
    REV="$(printf '%s' "${GITHUB_SHA:-unknown}" | cut -c1-12)"
  fi
fi

cd "$WS"

# 1. Cold check on the staged workspace (`ai` + `ai_bench`) on a fresh DB.
# Bare `check` (no path argument) writes the K2 `BranchGreen` workspace seal and accepted
# catalog; scoped `check src/` skips workspace acceptance and forces cold re-checks.
DB_CHK="$WORK/db-chk"
prepare_db "$DB_CHK"
reset_isolated_home
CHECK_COLD_MS="$(time_cmd_ms "$WORK/chk-cold.err" "${COLD_ENV[@]}" "$BLOOD" --db "$DB_CHK" --no-color --all-errors check)"

# 2. Warm 1-line incremental check after appending one harmless comment to src/schema.blood.
# `blood edit` is retired with the V1 store in Blood v0.0.9+; bare `check` declaratively syncs
# the on-disk edit and reuses the sealed store from step 1 (times sync + incremental check).
cp "$WS/src/schema.blood" "$WORK/schema.blood.orig"
printf '\n// bench-warm-1line-touch\n' >> "$WS/src/schema.blood"
CHECK_WARM_MS="$(time_cmd_ms "$WORK/chk-warm.err" "${COLD_ENV[@]}" "$BLOOD" --db "$DB_CHK" --no-color --all-errors check)"
cp "$WORK/schema.blood.orig" "$WS/src/schema.blood"
rm -rf "$DB_CHK"

# 3. Cold lint scoped strictly to src/
DB_LNT="$WORK/db-lnt"
prepare_db "$DB_LNT"
reset_isolated_home
LINT_COLD_MS="$(time_cmd_ms "$WORK/lint.err" "${COLD_ENV[@]}" "$BLOOD" --db "$DB_LNT" --no-color lint src/)"
rm -rf "$DB_LNT"

# 4. Cold release build of ai_bench.main + peak RSS measurement
DB_BLD="$WORK/db-bld"
prepare_db "$DB_BLD"
reset_isolated_home
BIN_PATH="$WORK/ai-bench"
if [[ "$IS_WIN" -eq 1 ]]; then
  BIN_PATH="${BIN_PATH}.exe"
fi
BUILD_ERR="$WORK/build.err"
TIME_MODE="none"
if [[ -x /usr/bin/time ]]; then
  if [[ "$OS" == "darwin" ]] && /usr/bin/time -l true >/dev/null 2>&1; then
    TIME_MODE="bsd"
  elif [[ "$OS" != "darwin" ]] && /usr/bin/time -v true >/dev/null 2>&1; then
    TIME_MODE="gnu"
  fi
fi

BUILD_FLAGS=("--release")
BUILD_CMD=("$BLOOD" --db "$DB_BLD" --no-color build "${BUILD_FLAGS[@]}" ai_bench.main -o "$BIN_PATH")
case "$TIME_MODE" in
  gnu) BUILD_RELEASE_MS="$(time_cmd_ms "$BUILD_ERR" "${COLD_ENV[@]}" /usr/bin/time -v "${BUILD_CMD[@]}")" ;;
  bsd) BUILD_RELEASE_MS="$(time_cmd_ms "$BUILD_ERR" "${COLD_ENV[@]}" /usr/bin/time -l "${BUILD_CMD[@]}")" ;;
  *)   BUILD_RELEASE_MS="$(time_cmd_ms "$BUILD_ERR" "${COLD_ENV[@]}" "${BUILD_CMD[@]}")" ;;
esac
rm -rf "$DB_BLD"

PEAK_RSS_BYTES="$("$PYTHON" - "$TIME_MODE" "$BUILD_ERR" <<'PY' | tr -d '\r'
import re, sys
mode, path = sys.argv[1], sys.argv[2]
if mode == "none":
    print("null")
    sys.exit(0)
text = open(path, encoding="utf-8", errors="replace").read()
val = None
if mode == "gnu":
    ms = re.findall(r"Maximum resident set size \(kbytes\):\s*(\d+)", text)
    if ms:
        val = int(ms[-1]) * 1024
elif mode == "bsd":
    ms = re.findall(r"(\d+)\s+maximum resident set size", text)
    if ms:
        val = int(ms[-1])
print("null" if val is None else str(val))
PY
)"

# 5. Stripped binary size (record binary_stripped=false rather than masking strip failures)
BINARY_STRIPPED="false"
cp "$BIN_PATH" "$WORK/ai-bench.copy"
if command -v strip >/dev/null 2>&1; then
  if strip -o "$WORK/ai-bench.stripped" "$WORK/ai-bench.copy" 2>/dev/null; then
    BINARY_BYTES="$(wc -c < "$WORK/ai-bench.stripped" | tr -d '[:space:]')"
    BINARY_STRIPPED="true"
  elif strip "$WORK/ai-bench.copy" 2>/dev/null; then
    BINARY_BYTES="$(wc -c < "$WORK/ai-bench.copy" | tr -d '[:space:]')"
    BINARY_STRIPPED="true"
  else
    BINARY_BYTES="$(wc -c < "$BIN_PATH" | tr -d '[:space:]')"
  fi
else
  BINARY_BYTES="$(wc -c < "$BIN_PATH" | tr -d '[:space:]')"
fi

# 6. Optional wasm32 size probe
WASM_BYTES="null"
if [[ "$TRY_WASM" -eq 1 ]] && { command -v wasm-ld >/dev/null 2>&1 || [[ -n "${BLOOD_WASM_LD:-}" ]]; }; then
  DB_WASM="$WORK/db-wasm"
  prepare_db "$DB_WASM"
  reset_isolated_home
  if "${COLD_ENV[@]}" "$BLOOD" --db "$DB_WASM" --no-color build --release --target wasm32-unknown-unknown --cdylib ai_bench.main -o "$WORK/ai-bench.wasm" >/dev/null 2>&1; then
    WASM_BYTES="$(wc -c < "$WORK/ai-bench.wasm" | tr -d '[:space:]')"
  fi
  rm -rf "$DB_WASM"
fi

# 7. Run release benchmark binary --reps times and assemble blood.app-bench/1 JSONL row
EXPECTED_ITERS=10000
BENCH_ARGS=()
if [[ -n "$ITERS" ]]; then
  BENCH_ARGS+=(--iters "$ITERS")
  EXPECTED_ITERS="$ITERS"
elif [[ "$SMOKE" -eq 1 ]]; then
  BENCH_ARGS+=(--smoke)
  EXPECTED_ITERS=2
fi

BUILD_FLAGS_JOINED="$(printf '%s\n' "${BUILD_FLAGS[@]}")"

ROOT_NATIVE="$(to_native_path "$ROOT")"
ROW="$(ROOT_DIR="$ROOT_NATIVE"   BVER_RAW="$BVER_RAW"   BLOOD_VERSION="$BLOOD_VERSION"   BLOOD_REV="$BLOOD_REV"   BLOOD_IMAGE="$BLOOD_IMAGE"   REV="$REV"   REPS="$REPS"   EXPECTED_ITERS="$EXPECTED_ITERS"   CHECK_COLD_MS="$CHECK_COLD_MS"   CHECK_WARM_MS="$CHECK_WARM_MS"   LINT_COLD_MS="$LINT_COLD_MS"   BUILD_RELEASE_MS="$BUILD_RELEASE_MS"   BUILD_FLAGS_JOINED="$BUILD_FLAGS_JOINED"   PEAK_RSS_BYTES="$PEAK_RSS_BYTES"   BINARY_BYTES="$BINARY_BYTES"   BINARY_STRIPPED="$BINARY_STRIPPED"   WASM_BYTES="$WASM_BYTES"   "$PYTHON" - "$BIN_PATH" ${BENCH_ARGS[@]+"${BENCH_ARGS[@]}"} <<'PY'
import datetime
import hashlib
import json
import os
import platform
import re
import stat
import statistics
import subprocess
import sys

bin_path = sys.argv[1]
bench_args = sys.argv[2:]
root_dir = os.environ["ROOT_DIR"]
reps = int(os.environ["REPS"])
expected_iters = int(os.environ["EXPECTED_ITERS"])

HEX64_RE = re.compile(r"^[0-9a-f]{16}$")

WORKLOADS = [
    ("openai_chat_payload_decode", "openai_chat"),
    ("openai_responses_payload_decode", "openai_responses"),
    ("anthropic_payload_decode", "anthropic"),
    ("google_payload_decode", "google"),
]

# Fixed expected per-iteration counters and single-iteration FNV-1a 64-bit checksums
# (16-char lowercase hex) for the pre-stripped synthetic SSE JSON payloads in bench/src/main.blood.
EXPECTED = {
    "openai_chat_payload_decode": {
        "events_per_iter": 21,
        "input_bytes_per_iter": 3307,
        "checksum_fnv1a64": "b0995015da995c10",
    },
    "openai_responses_payload_decode": {
        "events_per_iter": 21,
        "input_bytes_per_iter": 4686,
        "checksum_fnv1a64": "c036823035a58e04",
    },
    "anthropic_payload_decode": {
        "events_per_iter": 21,
        "input_bytes_per_iter": 2221,
        "checksum_fnv1a64": "e9db2cc4a84a9665",
    },
    "google_payload_decode": {
        "events_per_iter": 16,
        "input_bytes_per_iter": 1482,
        "checksum_fnv1a64": "3d3f5ddf0357817d",
    },
}

def run_once(args, label):
    r = subprocess.run([bin_path] + args, capture_output=True, text=True, encoding="utf-8")
    if r.returncode != 0:
        if r.stderr:
            sys.stderr.write(r.stderr)
        sys.exit(f"bench/run.sh: ai-bench exited {r.returncode} on {label}")
    line = r.stdout.strip().splitlines()[-1] if r.stdout.strip() else ""
    try:
        data = json.loads(line)
    except json.JSONDecodeError as exc:
        sys.exit(f"bench/run.sh: invalid JSON from ai-bench on {label}: {exc}")
    if not isinstance(data, dict):
        sys.exit(f"bench/run.sh: expected JSON object from ai-bench on {label}")
    return data

def validate_sample(sample, want_iters, label):
    got_iters = sample.get("iters")
    if isinstance(got_iters, bool) or not isinstance(got_iters, int) or got_iters != want_iters:
        sys.exit(f"bench/run.sh: iters mismatch on {label}: got {got_iters!r}, expected {want_iters}")
    for key, _ in WORKLOADS:
        sw = sample.get(key)
        if not isinstance(sw, dict):
            sys.exit(f"bench/run.sh: missing workload {key} on {label}")
        exp = EXPECTED[key]
        want_ev = exp["events_per_iter"] * want_iters
        want_nb = exp["input_bytes_per_iter"] * want_iters
        got_ev = sw.get("events_count")
        got_nb = sw.get("input_bytes")
        got_ns = sw.get("elapsed_ns")
        got_ck = sw.get("checksum_fnv1a64")
        if isinstance(got_ev, bool) or not isinstance(got_ev, int) or got_ev != want_ev:
            sys.exit(f"bench/run.sh: {key} events_count mismatch on {label}: got {got_ev!r}, expected {want_ev}")
        if isinstance(got_nb, bool) or not isinstance(got_nb, int) or got_nb != want_nb:
            sys.exit(f"bench/run.sh: {key} input_bytes mismatch on {label}: got {got_nb!r}, expected {want_nb}")
        if isinstance(got_ns, bool) or not isinstance(got_ns, int) or got_ns < 0:
            sys.exit(f"bench/run.sh: {key} invalid elapsed_ns on {label}: {got_ns!r}")
        if not isinstance(got_ck, str) or not HEX64_RE.match(got_ck):
            sys.exit(f"bench/run.sh: {key} invalid checksum_fnv1a64 on {label}: {got_ck!r}")
        if got_ck != exp["checksum_fnv1a64"]:
            sys.exit(
                f"bench/run.sh: {key} checksum mismatch on {label}: "
                f"got {got_ck}, expected {exp['checksum_fnv1a64']}"
            )

samples = [run_once(bench_args, f"rep {rep + 1}") for rep in range(reps)]
for idx, s in enumerate(samples, start=1):
    validate_sample(s, expected_iters, f"rep {idx}")

base = samples[0]
iters = base["iters"]
for idx, s in enumerate(samples[1:], start=2):
    for key, _ in WORKLOADS:
        if s[key]["checksum_fnv1a64"] != base[key]["checksum_fnv1a64"]:
            sys.exit(f"bench/run.sh: {key} checksum mismatch on rep {idx}")

def mib_per_sec(nbytes, ns):
    if ns <= 0:
        return 0.0
    return (nbytes / 1_048_576.0) / (ns / 1_000_000_000.0)

metrics = {}
checksums = {}
total_events = 0
total_bytes = 0
for key, short in WORKLOADS:
    ns_list = [s[key]["elapsed_ns"] for s in samples]
    med_ns = statistics.median(ns_list)
    med_ms = med_ns / 1_000_000.0
    ev = base[key]["events_count"]
    nb = base[key]["input_bytes"]
    ck = base[key]["checksum_fnv1a64"]
    if ev <= 0 or nb <= 0:
        sys.exit(f"bench/run.sh: {key} reported empty count/bytes")
    total_events += ev
    total_bytes += nb
    checksums[short] = ck
    metrics[f"{short}_payload_decode_ms"] = {"value": round(med_ms, 3), "unit": "ms", "lower_is_better": True}
    metrics[f"{short}_payload_decode_mib_s"] = {"value": round(mib_per_sec(nb, med_ns), 2), "unit": "MiB/s", "lower_is_better": False}
    metrics[f"{short}_events_count"] = {"value": ev, "unit": "count"}
    metrics[f"{short}_input_bytes"] = {"value": nb, "unit": "bytes"}

total_ns_list = [sum(s[key]["elapsed_ns"] for key, _ in WORKLOADS) for s in samples]
med_total_ns = statistics.median(total_ns_list)
metrics["total_payload_decode_ms"] = {"value": round(med_total_ns / 1_000_000.0, 3), "unit": "ms", "lower_is_better": True}
metrics["total_payload_decode_mib_s"] = {"value": round(mib_per_sec(total_bytes, med_total_ns), 2), "unit": "MiB/s", "lower_is_better": False}
metrics["total_events_count"] = {"value": total_events, "unit": "count"}
metrics["total_input_bytes"] = {"value": total_bytes, "unit": "bytes"}
metrics["iters_count"] = {"value": iters, "unit": "count"}

ver_raw = os.environ.get("BVER_RAW", "")
m_img = re.search(r"#[0-9a-fA-F]{6,16}", ver_raw)
m_ver = re.search(r"\bblood\s+v?([0-9][^\s)]*)", ver_raw)
blood_image = os.environ.get("BLOOD_IMAGE", "").strip() or (m_img.group(0) if m_img else "unknown")
blood_version = os.environ.get("BLOOD_VERSION", "").strip() or (f"v{m_ver.group(1)}" if m_ver else "unknown")
blood_rev = os.environ.get("BLOOD_REV", "").strip() or "unknown"

sys_name = platform.system().lower()
mach = platform.machine().lower()
arch_triple = "x86_64" if mach in ("x86_64", "amd64") else ("aarch64" if mach in ("arm64", "aarch64") else mach)
if sys_name == "linux":
    target = f"{arch_triple}-unknown-linux-gnu"
elif sys_name == "darwin":
    target = f"{arch_triple}-apple-darwin"
elif sys_name == "windows" or sys_name.startswith(("mingw", "msys", "cygwin")):
    target = f"{arch_triple}-pc-windows-msvc"
else:
    target = f"{arch_triple}-unknown-{sys_name}"

cores = os.cpu_count() or 0
host_profile = f"{sys_name}-{mach}-{cores}c"

host_load_1m = None
if sys_name == "linux" and os.path.isfile("/proc/loadavg"):
    try:
        host_load_1m = round(float(open("/proc/loadavg", encoding="utf-8").read().split()[0]), 2)
    except (OSError, ValueError, IndexError):
        host_load_1m = None
elif hasattr(os, "getloadavg"):
    try:
        host_load_1m = round(float(os.getloadavg()[0]), 2)
    except OSError:
        host_load_1m = None

def env_knob(suffix):
    for prefix in ("BLOOD_",):
        name = prefix + suffix
        val = os.environ.get(name)
        if val is not None and val.strip() != "":
            return name, val.strip()
    return None, ""

def switch_on(raw):
    return raw.strip().lower() in ("1", "true", "on", "yes")

def cc_is_clang(cc_path):
    # Mirror blood.drive_core.link_cc_is_clang in pinned Blood.
    base = os.path.basename(cc_path.replace("\\", "/")).lower()
    if base.endswith(".exe"):
        base = base[:-4]
    return (
        base == "clang"
        or base.startswith("clang-")
        or base.startswith("clang++")
        or base.endswith("-clang")
        or base.endswith("-clang++")
        or "-clang-" in base
    )

def is_exec_file(path):
    try:
        st = os.stat(path)
    except OSError:
        return False
    return stat.S_ISREG(st.st_mode) and bool(st.st_mode & 0o111)

def has_elf_lld():
    # Mirror blood.drive_core.link_elf_lld in pinned Blood.
    path_dirs = [d for d in os.environ.get("PATH", "").split(os.pathsep) if d]
    std_dirs = ["/usr/bin", "/bin"]
    keg23_dirs = ["/usr/lib/llvm-23/bin", "/opt/homebrew/opt/lld@23/bin"]
    fallback_vers = (22, 21, 20, 19, 18, 17, 16)
    keg_dirs = []
    for ver in fallback_vers:
        keg_dirs.append(f"/usr/lib/llvm-{ver}/bin")
        keg_dirs.append(f"/opt/homebrew/opt/lld@{ver}/bin")
    keg_dirs.append("/opt/homebrew/opt/lld/bin")
    def any_in(dirs, name):
        return any(is_exec_file(os.path.join(d, name)) for d in dirs)
    if any_in(std_dirs, "ld.lld-23") or any_in(path_dirs, "ld.lld-23"):
        return True
    if any_in(keg23_dirs, "ld.lld-23") or any_in(keg23_dirs, "ld.lld"):
        return True
    for ver in fallback_vers:
        name = f"ld.lld-{ver}"
        if any_in(std_dirs, name) or any_in(path_dirs, name):
            return True
    if any_in(std_dirs, "ld.lld") or any_in(path_dirs, "ld.lld"):
        return True
    return any_in(keg_dirs, "ld.lld")

# Mirror blood.drive_core.lto_mode_from (v0.0.9+): --release => -O3; NO_LTO beats LTO;
# 1/true/on/yes/thin -> thin, full -> full; LTO requires Release, Clang, and ld.lld on ELF.
build_flags = [f for f in os.environ.get("BUILD_FLAGS_JOINED", "").splitlines() if f]
opt_level = 0 if "--dev" in build_flags else 3
for f in build_flags:
    if f.startswith("--opt="):
        opt_level = int(f.split("=", 1)[1])

no_lto_name, no_lto_val = env_knob("NO_LTO")
lto_name, lto_val = env_knob("LTO")
if switch_on(no_lto_val):
    requested_lto = "off"
elif lto_val.lower() == "full":
    requested_lto = "full"
elif lto_val.lower() == "thin" or switch_on(lto_val):
    requested_lto = "thin"
else:
    requested_lto = "off"

_, cc_driver_val = env_knob("CC")
cc_driver = cc_driver_val or "clang"
if "--dev" in build_flags or requested_lto == "off" or not cc_is_clang(cc_driver):
    lto_mode = "off"
elif sys_name == "darwin" or sys_name == "windows" or sys_name.startswith(("mingw", "msys", "cygwin")):
    lto_mode = requested_lto
elif sys_name in ("linux", "freebsd", "netbsd", "openbsd", "dragonfly"):
    lto_mode = requested_lto if has_elf_lld() else "off"
else:
    lto_mode = "off"

flags = list(build_flags)
if lto_name:
    flags.append(f"{lto_name}={lto_val}")
if no_lto_name:
    flags.append(f"{no_lto_name}={no_lto_val}")
cpu_name, cpu_val = env_knob("CPU")
if cpu_name:
    safe_cpu = os.path.basename(cpu_val.replace("\\", "/")) if ("/" in cpu_val or "\\" in cpu_val) else cpu_val
    flags.append(f"{cpu_name}={safe_cpu}")
for cc_suffix in ("RELEASE_CC", "CC"):
    cc_name, cc_val = env_knob(cc_suffix)
    if cc_name:
        flags.append(f"{cc_name}={os.path.basename(cc_val.replace(chr(92), '/'))}")
for pgo_suffix in ("PGO_USE", "PGO_GENERATE"):
    pgo_name, _ = env_knob(pgo_suffix)
    if pgo_name:
        flags.append(f"{pgo_name}=set")
relocs_name, relocs_val = env_knob("EMIT_RELOCS")
if relocs_name and switch_on(relocs_val):
    flags.append(f"{relocs_name}=1")

h = hashlib.sha256()
for rel in ("bench/src/main.blood", "bench/run.sh"):
    h.update(rel.encode("utf-8") + b"\0")
    with open(os.path.join(root_dir, rel), "rb") as hf:
        h.update(hf.read())
    h.update(b"\0")
harness_sha256 = h.hexdigest()

def opt_int(raw):
    return None if raw == "null" or raw == "" else int(raw)

row = {
    "schema_version": 1,
    "v": "blood.app-bench/1",
    "repo": "blood-ai",
    "rev": os.environ.get("REV", "").strip() or "unknown",
    "at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "harness_sha256": harness_sha256,
    "blood_version": blood_version,
    "blood_rev": blood_rev,
    "blood_image": blood_image,
    "target": target,
    "host_profile": host_profile,
    "opt": opt_level,
    "lto": lto_mode,
    "flags": flags,
    "binary_bytes": int(os.environ["BINARY_BYTES"]),
    "binary_stripped": os.environ["BINARY_STRIPPED"] == "true",
    "wasm_bytes": opt_int(os.environ["WASM_BYTES"]),
    "compile": {
        "check_cold_ms": round(float(os.environ["CHECK_COLD_MS"]), 1),
        "check_warm_1line_ms": round(float(os.environ["CHECK_WARM_MS"]), 1),
        "lint_cold_ms": round(float(os.environ["LINT_COLD_MS"]), 1),
        "build_release_ms": round(float(os.environ["BUILD_RELEASE_MS"]), 1),
        "peak_rss_bytes": opt_int(os.environ["PEAK_RSS_BYTES"]),
        "peak_rss_floor_bytes": None,
    },
    "checksums": checksums,
    "metrics": metrics,
}
if host_load_1m is not None:
    row["host_load_1m"] = host_load_1m

# Validate emitted row against blood.app-bench/1 integrity invariants.
if row["schema_version"] != 1 or row["v"] != "blood.app-bench/1":
    sys.exit("bench/run.sh: schema version invariant failed")
if not re.match(r"^[0-9a-f]{64}$", row["harness_sha256"]):
    sys.exit("bench/run.sh: invalid harness_sha256")
if row["lto"] not in ("off", "thin", "full"):
    sys.exit(f"bench/run.sh: invalid lto mode: {row['lto']!r}")
for _, short in WORKLOADS:
    ck = row["checksums"].get(short)
    if not isinstance(ck, str) or not HEX64_RE.match(ck):
        sys.exit(f"bench/run.sh: invalid top-level checksum for {short}")
for mname, mobj in row["metrics"].items():
    val = mobj.get("value")
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        sys.exit(f"bench/run.sh: non-numeric metric {mname}: {val!r}")
    if "checksum" in mname:
        sys.exit(f"bench/run.sh: checksum leaked into metrics: {mname}")
    if mname.endswith(("_count", "_bytes")) and "lower_is_better" in mobj:
        sys.exit(f"bench/run.sh: unexpected lower_is_better on invariant metric {mname}")

print(json.dumps(row, separators=(",", ":")))
PY
)"
ROW="${ROW%$'\r'}"

if [[ -n "$OUT" ]]; then
  mkdir -p "$(dirname "$OUT")"
  printf '%s\n' "$ROW" > "$OUT"
fi
if [[ -n "$APPEND" ]]; then
  mkdir -p "$(dirname "$APPEND")"
  printf '%s\n' "$ROW" >> "$APPEND"
fi
if [[ -z "$OUT" && -z "$APPEND" ]]; then
  printf '%s\n' "$ROW"
fi
