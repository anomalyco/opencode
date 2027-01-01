# Code Mode agents

Inside `execute`, `agent` and `tools.generate.text` let one script run many model calls:

| Call                          | What it does                                                                                   | Cost                |
| ----------------------------- | ---------------------------------------------------------------------------------------------- | ------------------- |
| `agent(prompt, options?)`     | Starts a subagent in its own child session, with tools, waits for its result, and closes it    | A full subagent run |
| `agent.start(options?)`       | Starts a reusable worker handle for multi-turn `ask()` calls in one script, with clean closure | A full subagent run |
| `tools.generate.text(input)`  | One model call: no tools, no conversation history                                              | One request         |

Use `agent()` when a step needs tools or its own child session, `agent.start()` when one child should keep its history across turns, and `tools.generate.text()` when the script already has the text (for fast, calibrated yes/no, choice, or score checks that don't need reasoning, prefer `tools.classify` when available).

## agent()

```js
const text = await agent("Summarize how auth works in src/auth. Cite files.")
const review = await agent(`Review ${file} for bugs`, { schema: Findings, label: `review ${file}` })
```

Options (anything else is an error):

- `schema`: return a value checked against this schema instead of text. See Schemas.
- `agent`: the subagent role, default `"general"`. Use `"explore"` for read-only research.
- `model`: `"providerID/modelID"`, or `"providerID/modelID#variant"` to pick a variant (for example `#low` for fast mechanical workers). Look ids and variants up with `tools.opencode.models`. Omit it to use the agent's or the session's model.
- `label`: a short title for the child session and the progress row, not part of the prompt.
- `retries`: 0 to 3 extra attempts after a failure that is not a usage or rate limit. Default 0.

The child starts with no context: put everything it needs in the prompt (paths, what to look for, what to return). It gets the project's instructions files itself. Its result goes to your script, not to a person, so ask for data, not prose.

Each child stays readable in history and the UI once closed, but cannot be prompted after it closes. `agent()` rejects when the child fails, and stopping or finishing the script stops its children and any background jobs they left running.

## agent.start()

Use `agent.start()` when one worker should keep its conversation history across several turns in the same script (for example implement, run tests in the script, and ask the same worker to fix failures):

```js
const worker = await agent.start({ agent: "general", label: "fix auth" })
try {
  await worker.ask("Implement the fix in src/auth.ts")
  const check = await tools.shell({ command: "bun test test/auth.test.ts" })
  if (check.exitCode !== 0) {
    const verdict = await worker.ask(`Tests failed:\n${check.output}\nFix them.`, {
      schema: {
        type: "object",
        properties: { fixed: { type: "boolean" }, summary: { type: "string" } },
        required: ["fixed", "summary"],
        additionalProperties: false,
      },
    })
    return verdict
  }
  return { fixed: true, summary: "Tests passed on first try" }
} finally {
  await worker.close()
}
```

Start options (anything else is an error): `agent`, `model`, `label`.

Handle properties and methods:

- `worker.id`: the child session ID.
- `await worker.ask(message, { schema?, retries? })`: runs a turn on the worker's transcript and returns its reply (or a value checked against `schema`, scoped to that turn only). Multiple `ask()` calls on the same handle run one at a time in FIFO order.
- `await worker.jobs()`: returns currently running background `shell` and `codemode` jobs owned by the worker (`{ id, kind, title, command?, status: "running", startedAt }`).
- `await worker.stop()`: cancels the worker's active `ask()` turn and any queued `ask()` calls without closing the handle, so you can call `worker.ask()` again afterwards.
- `await worker.close()`: idempotently closes the worker, cancels any background jobs and child sessions it started, and leaves its transcript readable in history and the UI, not promptable.

Handles close automatically when the script that started them ends, including on a throw or interruption. A script that moves to the background keeps running with its workers until it finishes. Put multi-turn `worker.ask()` calls in that script; a closed worker stays readable in history and the UI, but it cannot be prompted.

## tools.generate.text()

```js
const summary = await tools.generate.text({
  prompt: `Summarize the root cause and affected files.\n\n${issue.body}`,
  schema: {
    type: "object",
    properties: {
      cause: { type: "string" },
      files: { type: "array", items: { type: "string" } },
    },
    required: ["cause", "files"],
    additionalProperties: false,
  },
})
```

Fields: `prompt`, `system?`, `schema?`, `model?`. Without a `#variant` it prefers the model's `low` variant (then `minimal`, then `none`); pass `model: "providerID/modelID#high"` for harder steps. It sees only `system` and `prompt`, so include the text it should work on. Use it to extract, summarize, rewrite, deduplicate, or judge text that needs reasoning. For fast, calibrated yes/no, choice, or score checks that don't need reasoning, prefer `tools.classify` when available. If the step needs to read files or run commands, use `agent()` or `agent.start()`.

## Schemas

With `schema`, the model must return a value that matches; `agent()`, `worker.ask()`, and `tools.generate.text()` check it and give the model the exact problems to fix, so the script gets a value it can use without parsing. Repair is bounded: `agent()` and `worker.ask()` allow one reminder per attempt, and `retries` (0–3) adds another attempt; `tools.generate.text()` makes up to three schema attempts each time it runs.

```js
const Findings = {
  type: "object",
  properties: {
    findings: {
      type: "array",
      items: {
        type: "object",
        properties: {
          file: { type: "string" },
          line: { type: "integer", minimum: 1 },
          severity: { enum: ["low", "medium", "high"] },
          summary: { type: "string", description: "One sentence" },
        },
        required: ["file", "severity", "summary"],
        additionalProperties: false,
      },
    },
  },
  required: ["findings"],
  additionalProperties: false,
}
```

- Pass standard JSON Schema (Draft 2020-12).
- `pattern` is shown to the model as guidance but is not enforced during validation; check regexes in the script if they matter.
- A root that is not an object works: `{ type: "array", items: { type: "string" } }` returns an array directly.

Describe fields whose meaning is not obvious from the name: the model reads the descriptions.

## Running calls together

Calls run concurrently when you start them before awaiting:

```js
const results = await Promise.all(files.map((file) => agent(`Review ${file}`, { schema: Findings })))
```

- `Promise.all` rejects on the first failure. Use `Promise.allSettled` when some may fail and the rest are still useful, and map results back by index so each failure stays tied to its item. Skip that item's dependent work and return the requested failure value or propagate it; never substitute an earlier answer for a required later step that failed.
- After any call hits a usage or rate limit, no more calls start: they would fail the same way.

Chain each item's steps inside one async function, so an item moves on as soon as its own step finishes instead of waiting for the slowest item:

```js
const verified = await Promise.all(
  files.map(async (file) => {
    const review = await agent(`Review ${file} for bugs`, { schema: Findings })
    return Promise.all(
      review.findings.map(async (finding) => ({
        ...finding,
        verdict: await agent(
          `Try to disprove this finding. Default to real: false if unsure.\n${JSON.stringify(finding)}`,
          {
            schema: Verdict,
          },
        ),
      })),
    )
  }),
)
```

Wait for every result first only when the next step needs all of them, such as deduplicating across all findings or stopping early when there are none.

## Patterns

- **Fan out, then verify.** Finders return candidates; independent agents try to disprove each one; keep what survives. Verifiers that try to refute catch more than ones that confirm.
- **Different lenses.** For one claim, ask a few agents to check it from different angles (correctness, security, does it reproduce) and take the majority.
- **Several attempts, then judge.** Have a few agents solve the same problem different ways, then score them with `tools.generate.text()` or an agent and keep the best.
- **Iterative worker loop.** Start a worker with `agent.start()`, have it make a change, run tests in the script, and `ask()` the same worker to fix any failures before `close()`.
- **Loop until nothing new.** Repeat a finding round until two rounds in a row find nothing you haven't seen. Deduplicate against everything seen, including rejected items, or the loop never ends.
- **Cheap steps with tools.generate.text().** Use `tools.generate.text()` to deduplicate or merge agent results instead of another agent (and `tools.classify` for fast yes/no, choice, or score triage when available).

## Rules of thumb

- A script can scout, pipeline per-item work, run multi-turn `worker.ask()` loops, and write final files in one run; intermediate results need not go back to the main session between turns.
- Keep each agent's task small and specific, with a clear result. One agent per file or per finding beats one agent for everything.
- Agents that edit files at the same time can overwrite each other. Give them separate files, or have them return changes and apply them yourself.
- Return the summary the user needs from the script, not every raw result: the script's return value is what you read next.
- Scripts are JavaScript, not TypeScript, and have no timers. `console.log` lines come back with the result.
