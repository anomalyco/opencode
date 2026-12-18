//! Rows that stress the Automations screen (`--scene automations-stress`, `-failed`, `-find`): the longest names,
//! prompts, scripts, commands and outputs it has to hold, names in other scripts, every outcome,
//! and enough rows to scroll.

use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTarget, AutomationTrigger};

use super::samples::{HARBOR, LUMEN, OWNER, Place, cron, prompt, row};

const DEEP: Place = (
    "61636d6500000000",
    "/Users/demo/code/clients/acme-corporation-international/platform/services/billing-reconciliation-worker/.worktrees/quarterly-ledger-migration-with-a-very-long-branch-name",
);
pub(super) const DIRS: [&str; 3] = [LUMEN.1, HARBOR.1, DEEP.1];
/// The row with a long script, arguments and output.
pub(super) const CODE_ID: &str = "aut_code";
/// The row paused after a failure that printed hundreds of lines.
pub(super) const FAILED_ID: &str = "aut_failbig";

const LONG_NAME: &str = "Every weekday morning check the release train, the nightly installers for all five platforms, the open regressions labelled release-blocker and the changelog draft, then post one combined status to the release thread and page whoever is on call if anything is red";
const TOKEN_NAME: &str = "nightly_regenerate_openapi_client_and_rust_bindings_then_verify_checksums_against_release_manifest_v2_final_FINAL.sh";

const LONG_PROMPT: &str = "Go through the release checklist at https://wiki.example.com/engineering/release-process/checklists/desktop-and-cli/2026/q4/release-train-47?revision=8f3a1c9e2b7d4f60a5c1e8b39d7f2a46&highlight=installers#before-the-branch-is-cut and report every item that is not done.\n\
\n\
For each of the five platforms (macOS arm64, macOS x64, Windows x64, Windows arm64, Linux x64):\n\
\n\
1. Confirm the nightly installer exists and that its checksum matches the manifest.\n\
2. Install it into a clean profile and open the fixture project.\n\
3. Run the smoke script and keep the last 40 lines of its log.\n\
\n\
The artifact names look like opencode-desktop-nightly-2026.12.18-0412+8f3a1c9e2b7d4f60a5c1e8b39d7f2a468f3a1c9e2b7d4f60a5c1e8b39d7f2a46-universal-apple-darwin-notarized.dmg, so match on the prefix rather than the whole name.\n\
\n\
Then list the open issues labelled release-blocker, oldest first, with who is assigned and when it was last updated. An issue nobody touched in two days gets a line of its own at the top.\n\
\n\
Post one message to the release thread: what is red, what is yellow, and what you could not check. Say nothing about what is green. If everything is green, post only \u{201c}Release train is clear.\u{201d}\n\
\n\
Never retry a failed installer download more than twice, never open a pull request from this automation, and never page anyone before 08:00 in their own time zone.";

const LONG_COMMAND: &str = "set -euo pipefail; for target in aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc aarch64-pc-windows-msvc x86_64-unknown-linux-gnu; do curl --fail --silent --show-error --location --retry 2 \"https://releases.example.com/nightly/$(date -u +%Y.%m.%d)/opencode-desktop-$target.tar.zst\" | zstd --decompress --stdout | tar --extract --directory \"$TMPDIR/nightly/$target\" && \"$TMPDIR/nightly/$target/bin/opencode\" --version | tee -a \"$TMPDIR/nightly/versions.txt\"; done; sort --unique \"$TMPDIR/nightly/versions.txt\" | wc -l | xargs test 1 -eq";

const RTL_NAME: &str = "\u{62a}\u{62d}\u{642}\u{642} \u{64a}\u{648}\u{645}\u{64a} \u{645}\u{646} \u{62d}\u{627}\u{644}\u{629} \u{627}\u{644}\u{646}\u{634}\u{631} \u{648}\u{625}\u{631}\u{633}\u{627}\u{644} \u{645}\u{644}\u{62e}\u{635} \u{625}\u{644}\u{649} \u{642}\u{646}\u{627}\u{629} \u{627}\u{644}\u{641}\u{631}\u{64a}\u{642}";
const RTL_PROMPT: &str = "\u{631}\u{627}\u{62c}\u{639} \u{62d}\u{627}\u{644}\u{629} \u{627}\u{644}\u{646}\u{634}\u{631} \u{641}\u{64a} packages/desktop \u{648}\u{642}\u{627}\u{631}\u{646}\u{647}\u{627} \u{645}\u{639} \u{627}\u{644}\u{623}\u{645}\u{633}. \u{625}\u{630}\u{627} \u{641}\u{634}\u{644}\u{62a} \u{623}\u{64a} \u{645}\u{647}\u{645}\u{629} \u{641}\u{64a} CI \u{641}\u{627}\u{630}\u{643}\u{631} \u{627}\u{633}\u{645}\u{647}\u{627} \u{648}\u{633}\u{628}\u{628} \u{627}\u{644}\u{641}\u{634}\u{644}\u{60c} \u{62b}\u{645} \u{623}\u{631}\u{633}\u{644} \u{645}\u{644}\u{62e}\u{635}\u{64b}\u{627} \u{642}\u{635}\u{64a}\u{631}\u{64b}\u{627} \u{644}\u{627} \u{64a}\u{632}\u{64a}\u{62f} \u{639}\u{646} 5 \u{623}\u{633}\u{637}\u{631}.";
const CJK_NAME: &str = "\u{6bcf}\u{65e5}\u{6784}\u{5efa}\u{68c0}\u{67e5}\u{4e0e}\u{90e8}\u{7f72}\u{540e}\u{5192}\u{70df}\u{6d4b}\u{8bd5} \u{1f680} \u{30c7}\u{30d7}\u{30ed}\u{30a4}\u{5f8c}\u{306e}\u{78ba}\u{8a8d} \u{1f9ea}";
const CJK_PROMPT: &str = "\u{68c0}\u{67e5}\u{6628}\u{665a}\u{7684}\u{6784}\u{5efa}\u{662f}\u{5426}\u{5168}\u{90e8}\u{901a}\u{8fc7}\u{ff0c}\u{5e76}\u{5217}\u{51fa}\u{5931}\u{8d25}\u{7684}\u{4efb}\u{52a1}\u{3002}\u{30c7}\u{30d7}\u{30ed}\u{30a4}\u{5f8c}\u{306e}\u{30b9}\u{30e2}\u{30fc}\u{30af}\u{30c6}\u{30b9}\u{30c8}\u{304c}\u{5931}\u{6557}\u{3057}\u{305f}\u{5834}\u{5408}\u{306f}\u{3001}\u{30ed}\u{30b0}\u{306e}\u{6700}\u{5f8c}\u{306e}20\u{884c}\u{3092}\u{6dfb}\u{3048}\u{3066}\u{5831}\u{544a}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}\u{2705} \u{554f}\u{984c}\u{304c}\u{306a}\u{3051}\u{308c}\u{3070}\u{4f55}\u{3082}\u{6295}\u{7a3f}\u{3057}\u{306a}\u{3044}\u{3067}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}";

/// A script of some ninety lines, most of them wider than any column.
fn long_code() -> String {
    let mut code = String::from("// Collects every failing check across the release branches and decides whether to page.\nconst { branches, quietHours } = input.args\nconst report = []\n\n");
    for i in 0..42 {
        code.push_str(&format!(
            "const check{i} = await tools.ci.status({{ branch: branches[{i} % branches.length], job: \"platform-{i}\", includeLogs: true, retries: 3, timeoutMs: 120000, labels: [\"release-blocker\", \"needs-triage\", \"platform-{i}\"] }})\nif (!check{i}.ok) report.push(`platform-{i}: ${{check{i}.summary}}`)\n"
        ));
    }
    code.push_str("\nif (!report.length) return\nconst hour = new Date().getUTCHours()\nif (quietHours.includes(hour)) return { log: report.join(\"\\n\") }\nreturn { send: { prompt: `These checks are failing on the release branches:\\n${report.join(\"\\n\")}\\nFind what they have in common.` } }");
    code
}

/// What a failed run printed: a stack some hundred and fifty lines deep around one line with no
/// break in it.
fn long_failure() -> String {
    let mut out = String::from("Exit code: 134\nerror: release check aborted\nthread 'main' panicked at crates/release-check/src/manifest.rs:412:17:\nchecksum mismatch for opencode-desktop-x86_64-pc-windows-msvc.zip\nexpected sha256:");
    for _ in 0..22 {
        out.push_str("8f3a1c9e2b7d4f60a5c1e8b39d7f2a46");
    }
    out.push_str("\nstack backtrace:\n");
    for i in 0..150 {
        out.push_str(&format!("  {i:>3}: release_check::manifest::verify::{{{{closure}}}}::h{i:016x}\n             at ./crates/release-check/src/manifest.rs:{}:{}\n", 400 + i, 9 + i % 30));
    }
    out.push_str("note: run with `RUST_BACKTRACE=full` for a verbose backtrace");
    out
}

pub(super) fn rows(now_ms: i64) -> Vec<AutomationInfo> {
    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    let every = |every: &str| AutomationTrigger::Every { every: every.into(), tz: None };
    let shell = |command: &str| AutomationAction::Shell { command: command.into() };
    let args = serde_json::json!({
        "branches": ["dev", "release/2026.12", "release/2026.11-hotfix-for-the-windows-installer-signing-regression", "beta"],
        "quietHours": [22, 23, 0, 1, 2, 3, 4, 5, 6],
        "page": { "channel": "#release-train-on-call-and-escalations", "after": "2 consecutive failures", "people": ["on-call-primary", "on-call-secondary", "release-captain"] },
        "note": "Only page during working hours unless the failure is on the release branch itself, in which case page at once and say which installer is affected."
    });
    let mut rows = vec![
        AutomationInfo {
            next_due_at: Some(now_ms + 47 * MIN),
            run_count: 3_412,
            last_run_at: Some(now_ms - 23 * HOUR),
            last_outcome: Some(AutomationOutcome::Fired),
            last_output: Some(["Prompted ", OWNER].concat()),
            ..row("aut_longname", LONG_NAME, LUMEN, cron("7,23,41 6-9,14-17 1-7,15-21 1,4,7,10 1-5"), prompt(LONG_PROMPT, OWNER), now_ms, 400)
        },
        AutomationInfo {
            next_due_at: Some(now_ms + 3 * HOUR),
            run_count: 88,
            last_run_at: Some(now_ms - 21 * HOUR),
            last_outcome: Some(AutomationOutcome::Fired),
            last_output: Some("Exit code: 0\n1".into()),
            tz: "America/Argentina/ComodRivadavia".into(),
            ..row("aut_token", TOKEN_NAME, DEEP, cron("15 3 * * *"), shell(LONG_COMMAND), now_ms, 120)
        },
        AutomationInfo {
            next_due_at: Some(now_ms + 12 * MIN),
            run_count: 640,
            last_run_at: Some(now_ms - 18 * MIN),
            last_outcome: Some(AutomationOutcome::Fired),
            last_output: Some((0..220).map(|i| format!("platform-{i}: passed in {}.{}s", 3 + i % 40, i % 10)).collect::<Vec<_>>().join("\n")),
            ..row("aut_code", "Release branch check matrix", HARBOR, every("30 minutes"), AutomationAction::Code { code: long_code(), args: Some(args) }, now_ms, 60)
        },
        AutomationInfo {
            running: true,
            run_count: 51,
            last_run_at: Some(now_ms - 2 * HOUR),
            last_outcome: Some(AutomationOutcome::Fired),
            last_output: Some("Deployment status: promoted with 2 warnings".into()),
            ..row(
                "aut_event",
                "Promotion watch",
                DEEP,
                AutomationTrigger::Event {
                    server: "internal-deployments-and-release-orchestration".into(),
                    event: "deployment.environment.promotion.finished.with.warnings".into(),
                    args: Some(
                        [("environment", "production-eu-central-and-us-east"), ("service", "billing-reconciliation-worker"), ("minimumSeverity", "warning")]
                            .into_iter()
                            .map(|(k, v)| (k.to_owned(), serde_json::Value::String(v.into())))
                            .collect(),
                    ),
                },
                AutomationAction::Code { code: "if (event.data.warnings.length) return { send: { prompt: `Promotion finished with warnings: ${event.data.warnings.join(\"; \")}` } }".into(), args: None },
                now_ms,
                9,
            )
        },
        AutomationInfo {
            next_due_at: Some(now_ms + 5 * HOUR),
            run_count: 12,
            last_run_at: Some(now_ms - 19 * HOUR),
            last_outcome: Some(AutomationOutcome::Late),
            last_output: Some("Started subagent ses_fx0002aaaaaaaaaaaaaaaaaa".into()),
            ..row(
                "aut_sub",
                "Security advisory sweep across every workspace dependency",
                LUMEN,
                cron("0 6 * * 1"),
                AutomationAction::Prompt {
                    prompt: "List the dependencies with an open security advisory and say which have a fixed release.".into(),
                    to: AutomationTarget::Subagent { agent: "dependency-security-reviewer-with-network-access".into(), model: Some("anthropic/claude-opus-4-5-20251101-extended-thinking".into()) },
                },
                now_ms,
                33,
            )
        },
        AutomationInfo { next_due_at: Some(now_ms + 9 * DAY), ..row("aut_rtl", RTL_NAME, HARBOR, cron("0 8 * * 0-4"), prompt(RTL_PROMPT, OWNER), now_ms, 5) },
        AutomationInfo {
            next_due_at: Some(now_ms + 40 * MIN),
            run_count: 7,
            last_run_at: Some(now_ms - 6 * HOUR),
            last_outcome: Some(AutomationOutcome::Skipped),
            ..row("aut_cjk", CJK_NAME, LUMEN, every("6 hours"), prompt(CJK_PROMPT, "ses_fx9999zzzzzzzzzzzzzzzzzz"), now_ms, 4)
        },
        AutomationInfo { next_due_at: Some(now_ms + 30_000), expires: Some(now_ms + 3 * DAY), ..row("aut_one", "x", HARBOR, every("90 seconds"), shell("true"), now_ms, 1) },
        AutomationInfo { next_due_at: Some(now_ms + 2 * DAY), ..row("aut_blank", "", LUMEN, cron("0 0 1 1 *"), prompt("", OWNER), now_ms, 2) },
        AutomationInfo {
            next_due_at: Some(now_ms + DAY),
            session_id: None,
            ..row("aut_space", "  Weekly\treport \n (tabs and a line break)  ", HARBOR, cron("0 17 * * 5"), prompt("Line one.\n\n\n\nLine two after three blank lines.\n\tIndented with a tab.", OWNER), now_ms, 2)
        },
        AutomationInfo {
            status: AutomationStatus::Paused,
            run_count: 240,
            last_run_at: Some(now_ms - 3 * HOUR),
            last_outcome: Some(AutomationOutcome::Failed),
            last_output: Some(long_failure()),
            ..row("aut_failbig", "Verify installer checksums against the release manifest", DEEP, cron("0 */3 * * *"), shell(LONG_COMMAND), now_ms, 70)
        },
        AutomationInfo {
            next_due_at: Some(now_ms + 20 * MIN),
            run_count: 19,
            last_run_at: Some(now_ms - 40 * MIN),
            last_outcome: Some(AutomationOutcome::Failed),
            last_output: Some("TypeError: undefined is not an object (evaluating 'event.data.warnings.length')".into()),
            ..row("aut_failactive", "Flaky upload retry report", LUMEN, every("1 hour"), AutomationAction::Code { code: long_code(), args: None }, now_ms, 15)
        },
        AutomationInfo {
            status: AutomationStatus::Paused,
            run_count: 2,
            last_run_at: Some(now_ms - 12 * DAY),
            last_outcome: Some(AutomationOutcome::Disabled),
            ..row("aut_disabled", "Mirror the docs site", HARBOR, every("1 day"), shell("bun scripts/mirror-docs.ts"), now_ms, 44)
        },
        row("aut_never", "Quarterly licence audit", LUMEN, cron("0 9 1 1,4,7,10 *"), prompt("Audit the licences of every dependency.", OWNER), now_ms, 3),
    ];
    for i in 0..18_i64 {
        rows.push(AutomationInfo {
            next_due_at: Some(now_ms + (i + 1) * 37 * MIN),
            run_count: 4 + i as u64,
            last_run_at: Some(now_ms - (i + 1) * HOUR),
            last_outcome: Some(AutomationOutcome::Fired),
            ..row(&format!("aut_mirror{i}"), &format!("Sync mirror {:02}", i + 1), if i % 2 == 0 { LUMEN } else { HARBOR }, every(&format!("{} hours", i + 2)), shell(&format!("bun scripts/mirror.ts --shard {i}")), now_ms, 10 + i)
        });
    }
    for i in 0..34_i64 {
        let ran = now_ms - (i + 1) * DAY;
        rows.push(AutomationInfo {
            status: AutomationStatus::Done,
            run_count: 1,
            last_run_at: Some(ran),
            last_outcome: Some(if i % 5 == 4 { AutomationOutcome::Expired } else { AutomationOutcome::Fired }),
            expires: (i % 5 == 4).then_some(ran),
            ..row(
                &format!("aut_once{i}"),
                &format!("One-off follow-up {:02} on the {} review", i + 1, ["schema", "installer", "changelog", "billing export", "keyboard shortcut"][i as usize % 5]),
                [LUMEN, HARBOR, DEEP][i as usize % 3],
                AutomationTrigger::At { at: super::format::instant_input(ran), tz: None },
                prompt("Check whether the review has new comments and list the ones that still need an answer.", OWNER),
                now_ms,
                i + 2,
            )
        });
    }
    rows
}