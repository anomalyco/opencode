#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "::group::Verify Python tooling"
python3 -m py_compile tools/*.py
python3 -m unittest discover -s tools -p 'test_*.py'
echo "::endgroup::"

# shellcheck disable=SC1091
source scripts/pins.env
BREF="${BLOOD_REF:-}"
if [[ ! "$BREF" =~ ^[0-9a-f]{40}$ ]]; then
  echo "::error::BLOOD_REF must be a full 40-char lowercase commit SHA in scripts/pins.env (got '${BREF}')." >&2
  exit 1
fi

PKG_ROOT="$PWD"
AI_DIR="$(cd ../ai && pwd)"
CAT_DIR="$AI_DIR/src/providers/catalog"
REC_DIR="$AI_DIR/test/fixtures/recordings"
TMP_BASE="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
WORK="$(mktemp -d "${TMP_BASE%/}/ai-blood-verify.XXXXXX")"
HAD_PKG=0; [[ -e "$PKG_ROOT/pkg" ]] && HAD_PKG=1
HAD_BLOOD=0; [[ -e "$PKG_ROOT/.blood" ]] && HAD_BLOOD=1
cleanup() {
  rm -rf "$WORK"
  if [[ -n "${CI:-}" || "$HAD_PKG" -eq 0 ]]; then rm -rf "$PKG_ROOT/pkg"; fi
  if [[ -n "${CI:-}" || "$HAD_BLOOD" -eq 0 ]]; then rm -rf "$PKG_ROOT/.blood"; fi
}
trap cleanup EXIT

run_blood_lint() {
  local label="$1"
  local out="$2"
  shift 2
  local lint_rc=0
  "$@" > "$out" || lint_rc=$?
  python3 - "$label" "$out" "$lint_rc" <<'PY'
import json, sys

label, path, rc = sys.argv[1], sys.argv[2], int(sys.argv[3])
with open(path, encoding="utf-8", errors="replace") as fh:
    raw = fh.read()
try:
    data = json.loads(raw)
except json.JSONDecodeError as exc:
    print(f"::error::lint ({label}) exited {rc} with invalid JSON ({exc}):", file=sys.stderr)
    print(raw, file=sys.stderr)
    raise SystemExit(1)
if not isinstance(data, dict):
    print(f"::error::lint ({label}) exited {rc} with non-object JSON:", file=sys.stderr)
    print(raw, file=sys.stderr)
    raise SystemExit(1)
w = data.get("warnings")
a = data.get("advice")
c = data.get("count")
if not all(type(v) is int for v in (w, a, c)):
    print(f"::error::lint ({label}) exited {rc} without integer warnings/advice/count:", file=sys.stderr)
    print(raw, file=sys.stderr)
    raise SystemExit(1)
print(f"lint ({label}): rc={rc} count={c} warnings={w} advice={a}")
findings = data.get("findings")
if isinstance(findings, list):
    for f in findings:
        if not isinstance(f, dict):
            continue
        sp = f.get("span") if isinstance(f.get("span"), dict) else {}
        loc = f"{sp.get('file')}:{sp.get('line')}" if sp.get("file") else str(f.get("def_name", "<unknown>"))
        print(f"  [{f.get('severity')}] {f.get('rule')} {loc} {f.get('message')}")
if rc != 0 or w != 0 or a != 0 or c != 0:
    raise SystemExit(1)
PY
}

run_blood_test() {
  local target="$1"
  shift
  local log
  log="$WORK/test-$(printf '%s' "$target" | tr '/ ' '__').log"
  "$@" "$target" 2>&1 | tee "$log"
  local summary
  summary="$(grep -E '^(ok )?listed=[0-9]+ picked=[0-9]+ executed=[0-9]+ passed=[0-9]+ failed=[0-9]+ skipped=[0-9]+ refused=[0-9]+([[:space:]]|$)' "$log" | tail -n 1 || true)"
  if [[ -z "$summary" ]]; then
    echo "::error::Missing blood test summary line in output for ${target}." >&2
    exit 1
  fi
  if [[ ! "$summary" =~ ^ok[[:space:]] ]] || [[ ! "$summary" =~ failed=0([[:space:]]|$) ]] || [[ ! "$summary" =~ refused=0([[:space:]]|$) ]] || [[ ! "$summary" =~ passed=[1-9][0-9]*([[:space:]]|$) ]]; then
    echo "::error::blood test did not pass cleanly with zero failures/refusals for ${target}: ${summary}" >&2
    exit 1
  fi
}

echo "::group::Pure ai and bench (isolated zero-dependency workspace)"
(
  WS="$WORK/ws"
  mkdir -p "$WS/bench"
  cp package.blood "$WS/package.blood"
  cp blood-lint.json "$WS/blood-lint.json"
  cp -R src "$WS/src"
  cp bench/package.blood "$WS/bench/package.blood"
  cp -R bench/src "$WS/bench/src"
  cat > "$WS/workspace.blood" <<'EOF'
Workspace {
    members: [".", "bench"]
}
EOF
  cd "$WS"
  blood load --stage-only .
  blood --frozen --no-color check src/
  blood --frozen --no-color check bench/src/
  run_blood_lint "src, bench" "$WORK/lint-core.json" blood --frozen --no-color lint --json src/ bench/src/
  run_blood_test "src/" env BLOOD_RT_SCRUB=1 blood --frozen --no-color test --all-reaching
  run_blood_test "bench/src/" env BLOOD_RT_SCRUB=1 blood --frozen --no-color test --all-reaching
)
echo "::endgroup::"

echo "::group::http_adapter and replay (staged upstream pkg/*)"
BLOOD_GIT="$WORK/blood"
git init -q "$BLOOD_GIT"
git -C "$BLOOD_GIT" remote add origin "https://github.com/anomalyco/blood.git"
git -C "$BLOOD_GIT" fetch -q --depth 1 --filter=blob:none origin "$BREF"
BLOOD_REPO="$BLOOD_GIT" BLOOD_REF_OVERRIDE="$BREF" bash scripts/bootstrap.sh
DB="$WORK/store"
blood --db "$DB" load --stage-only .
blood --db "$DB" --frozen --no-color check --all-errors http_adapter/src/ replay/src/
run_blood_lint "http_adapter, replay" "$WORK/lint-ws.json" blood --db "$DB" --frozen --no-color lint --json http_adapter/src/ replay/src/
run_blood_test "http_adapter/src/" env BLOOD_RT_SCRUB=1 BLOOD_RT_NOCACHE=1 blood --db "$DB" --frozen --no-color test --all-reaching
run_blood_test "replay/src/oracle_main_tests.blood" env BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching
run_blood_test "replay/src/cassette_tests.blood" env BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching
run_blood_test "replay/src/protocols_tests.blood" env BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching
run_blood_test "replay/src/ws_cassette_tests.blood" env BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching
blood --db "$DB" --frozen --no-color build ai_replay.main --dev -o "$WORK/ai_replay"
"$WORK/ai_replay" --self-check
shopt -s nullglob
cats=("$CAT_DIR"/*.json)
shopt -u nullglob
if (( ${#cats[@]} == 0 )); then
  echo "::error::No catalog JSON files found in '${CAT_DIR}'." >&2
  exit 1
fi
for f in "${cats[@]}"; do
  prov="$(basename "$f" .json)"
  "$WORK/ai_replay" --check-catalog "$prov" "$f"
done
echo "::endgroup::"

echo "::group::Recording parity (conformance, provider, non-core)"
"$WORK/ai_replay" --check-errors "$AI_DIR/test/fixtures/conformance/error-classification.json"
python3 tools/index_recordings.py --recordings-dir "$REC_DIR" --out oracle/index.jsonl --manifest oracle/recordings.sha256 --check
python3 tools/check_provider_parity.py --recordings-dir "$REC_DIR"
"$WORK/ai_replay" --recordings-dir "$REC_DIR" --index oracle/index.jsonl > "$WORK/oracle-out.jsonl"
python3 tools/check_noncore_parity.py --oracle-bin "$WORK/ai_replay" --recordings-dir "$REC_DIR" --index oracle/index.jsonl
echo "::endgroup::"

echo "::group::Differential TS<->Blood cassette parity (@opencode/ai)"
bun tools/diff_cassettes.ts \
  --ai-dir "$AI_DIR" \
  --oracle "$WORK/oracle-out.jsonl" \
  --index oracle/index.jsonl \
  --max-diffs 20
echo "::endgroup::"
