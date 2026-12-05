# Built-in Unit Test Generator

Agent ID: `unit-test`  
Display name: **Unit Test Generator**  
Mode: primary (select it as the main agent, like Build or Plan).

## Use

For an isolated development server using this checkout, run from the repository root:

```text
bun run dev --standalone
```

This deliberately starts a private server instead of connecting to the installed
shared service. Select **Unit Test Generator** in the agent selector.
Send only a public GitHub repository-root URL:

```text
https://github.com/OWNER/REPO
```

Replace the example URL with a real repository. The agent derives and checks the
destination, detects the repository's language and test framework,
reads its instructions and implementation, creates tests, and executes the relevant
test commands. It reports changed files, commands, actual outcomes, and blockers.
It automatically selects a manageable initial scope for large repositories.
The URL also authorizes minimal test-only configuration and project-local test
dependencies. If no test framework exists, the agent creates an appropriate setup
without asking whether to proceed (for example, Python's standard-library
`unittest` when suitable). It must create tests, not stop after proposing them.

Clones go into `<session starting directory>/Unit-test-creator/<OWNER>/<REPO>`.
For example, starting OpenCode in `C:\projects\opencode` and supplying
`https://github.com/acme/parser.git` gives:

```text
C:\projects\opencode\Unit-test-creator\acme\parser
```

The agent creates parent directories as needed. If a destination is non-empty, it
uses `parser-2`, `parser-3`, and so on rather than overwriting or reusing it.
`Unit-test-creator/.gitignore` keeps cloned repositories out of this checkout's Git
changes. The agent uses the session's selected model. Build remains the default.
You do not need to provide a destination, test scope, or conversational confirmation
for test setup. Tool permission approvals and invalid URLs can still require
interaction. Missing dependencies, credentials, or runtime capabilities are reported
as blockers; the agent should still create tests for independently testable behavior
where possible, without changing production code.

Optionally merge this into your existing `opencode.jsonc` to select it by default
for sessions without an explicitly selected agent:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "default_agent": "unit-test"
}
```

## Tools and approvals

- Allowed actions: `read`, `glob`, `grep`, `edit`, `question`, and `skill`.
- `edit` covers the edit, write, and patch tools; actual availability also depends on the model.
- Shell commands and access outside the session's directory require approval.
- Sensitive `.env` reads require approval; `.env.example` remains readable.
- Other actions, including subagents, Code Mode execution, and arbitrary plugin tools,
  are denied by the agent's built-in rules.
- Global configuration, agent overrides, session rules, and saved approvals can affect
  the effective permission policy.

Cloning is performed with Git through the existing shell tool. Installs and test
commands run third-party code: review approvals and prefer a disposable environment
for an unfamiliar repository. This agent is not an OS sandbox. Restricting edits to
the chosen checkout and avoiding production changes are model instructions, not a
dynamic filesystem permission boundary.

The agent keeps the session in its original Location, uses absolute file paths and
explicit shell working directories, and reads the checkout's instructions without
moving the session just to activate repository plugins.

## Source changes

| File | Change |
| --- | --- |
| `packages/core/src/plugin/agent.ts` | Registers the built-in profile, workflow instructions, and permission allowlist. |
| `packages/core/test/agent.test.ts` | Updates the built-in inventory and tests selection, defaults, and effective permissions. |
| `UNIT_TEST_GENERATOR.md` | Usage, scope, permissions, and limitations. |
| `Unit-test-creator/.gitignore` | Reserves the local clone folder and ignores generated contents. |

No new tool, dependency, API endpoint, generated client, or separate execution loop
is needed. The agent uses the same session runner as the existing built-ins.

This is a model-driven workflow, not a deterministic clone-and-test pipeline.
Unit tests verify registration and permissions; a real repository run is needed
to evaluate the quality and correctness of generated tests.

## Development verification

From `packages/core`:

```text
bun run script/test.ts test/agent.test.ts
bun run typecheck
```

From the repository root:

```text
bun run check
```

Source changes require running or building this modified checkout; `/reload` in an
unmodified installed OpenCode binary cannot add the new built-in. For a development
TUI against a running service, `bun run dev:live` changes the client only: the server
must also be running the modified Core code for this agent to appear.

## Verification results for this change

- Agent registration/permission tests: 110 passed across 10 repeated runs.
- Final agent and agent-configuration suites: 47 passed, 0 failed.
- Root `bun run check`: passed lint and all 37 typecheck tasks. Lint reported
  warnings in unchanged files.
- `git diff --check` for the changed TypeScript files: passed.
- No live model-driven clone/generate/test run was performed against a public
  repository. No target URL was supplied.
- The existing modification to `bun.lock` was left untouched. No dependencies were
  added, and no commit was created.
