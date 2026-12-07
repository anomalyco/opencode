import { Badge } from "@opencode/ui/badge"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { SegmentedControl, SegmentedControlItem } from "@opencode/ui/segmented-control"
import { checksum } from "@opencode/util/encode"
import { formatExecuteOutput } from "@opencode/util/execute-output"
import { For, Index, Match, Show, Switch, createMemo, createSignal, type JSX } from "solid-js"
import { File } from "../components/file"
import { CurrentSessionProviders } from "../lab/current-session-lab"
import { labDocument, labTool } from "../lab/current-session-scenarios"
import { SessionTimeline } from "../timeline/session-timeline"
import { ConsoleOutput } from "./tool-renderer"
import "./execute-details-variants.css"

/* oxlint-disable anti-slop/no-unknown-parameters, anti-slop/no-runtime-typeof -- the sketches lay out whatever JSON a script returned, so they walk values of any shape */

export default {
  title: "OpenCode/Work/Execute details variants",
  id: "current-execute-details-variants",
  parameters: {
    layout: "fullscreen",
    docs: {
      description: {
        component:
          "Design alternatives for inspecting a Code Mode script and what it returned. Production is the first frame (open it with the code button); the others are static lab-only sketches built from the same code, output and call metadata.",
      },
    },
  },
}

type Call = { tool: string; status: "running" | "completed" | "error"; input: Record<string, string> }

type Run = { code: string; output: string; error?: string; calls: Call[] }

type Scenario = "text" | "logs-only" | "array" | "object-logs" | "error"

const wd = "/Users/dev/.local/share/opencode/worktree/012780/connected-location"

const file = wd + "/packages/tui/src/component/use-connected.tsx"

// The script's own template literals, written out so the fixture reads like the source.
const tpl = (rest: string) => "\u0060$" + "{wd}" + rest + "\u0060"

const grep = "grep -E '^\\(fail\\)|pass$|fail$| pass| fail'"

const tail =
  "git diff --stat; bun test --timeout 30000 test/component/dialog-model.test.tsx test/util/connected-provider.test.ts 2>&1 | tail -5; bun typecheck 2>&1 | tail -5"

const code = [
  "const wd = " + JSON.stringify(wd),
  "const f = " + tpl("/packages/tui/src/component/use-connected.tsx"),
  "const fixed = await Bun.file(f).text()",
  'const old = await tools.shell({ command: "git show HEAD:packages/tui/src/component/use-connected.tsx", workdir: wd })',
  "await Bun.write(f, old.output)",
  "const r = await tools.shell({ command: " +
    JSON.stringify("bun test --timeout 30000 test/component/dialog-model.test.tsx 2>&1 | " + grep) +
    ", workdir: " +
    tpl("/packages/tui") +
    " })",
  "await Bun.write(f, fixed)",
  "const r2 = await tools.shell({ command: " + JSON.stringify(tail) + ", workdir: " + tpl("/packages/tui") + " })",
  "return [r.output, r2.output]",
].join("\n")

const calls: Call[] = [
  { tool: "Bun", status: "completed", input: { method: "file", path: file } },
  {
    tool: "shell",
    status: "completed",
    input: { command: "git show HEAD:packages/tui/src/component/use-connected.tsx", workdir: wd },
  },
  { tool: "Bun", status: "completed", input: { method: "write", path: file } },
  {
    tool: "shell",
    status: "completed",
    input: {
      command: "bun test --timeout 30000 test/component/dialog-model.test.tsx 2>&1 | " + grep,
      workdir: wd + "/packages/tui",
    },
  },
  { tool: "Bun", status: "completed", input: { method: "write", path: file } },
  { tool: "shell", status: "completed", input: { command: tail, workdir: wd + "/packages/tui" } },
]

const firstRun =
  "(fail) checks the connection in the session location instead of the launch directory [19.74ms]\n 3 pass\n 1 fail\n"

const secondRun = [
  " packages/tui/src/component/use-connected.tsx      |  8 ++--",
  " packages/tui/test/component/dialog-model.test.tsx | 50 +++++++++++++++++++++++",
  " 2 files changed, 55 insertions(+), 3 deletions(-)",
  "",
  " 43 pass",
  " 0 fail",
  " 135 expect() calls",
  "Ran 43 tests across 8 files. [1.84s]",
  "$ bun check --no-script -b",
  "✓ No type errors in 1,050 files",
].join("\n")

// The common case: one shell call whose output the script returns as is.
const testRun = [
  "bun test v1.4.4 (2a1d1c3e)",
  "",
  "test/session/inbox.test.ts:",
  "(pass) Session inbox > admits a prompt once per item ID [4.12ms]",
  "(pass) Session inbox > keeps the first payload when an item ID is reused [2.87ms]",
  "(pass) Session inbox > rejects reuse across Sessions [1.04ms]",
  "(pass) Session inbox > steers before queued items at a safe boundary [6.33ms]",
  "(fail) Session inbox > delivers exactly one queued item at an idle boundary [12.91ms]",
  "",
  "  error: expect(received).toEqual(expected)",
  "",
  "    [",
  '      "msg_queued_1",',
  '  +   "msg_queued_2",',
  "    ]",
  "",
  "  - Expected  - 0",
  "  + Received  + 1",
  "",
  "      at <anonymous> (packages/core/test/session/inbox.test.ts:188:31)",
  "",
  "(pass) Session inbox > cancels an item between queue and steer [3.40ms]",
  "(pass) Session inbox > resets the step allowance once per batch of steers [5.02ms]",
  "",
  " 6 pass",
  " 1 fail",
  " 31 expect() calls",
  "Ran 7 tests across 1 file. [184.00ms]",
].join("\n")

const files = [
  "session.ts",
  "inbox.ts",
  "execution.ts",
  "runner.ts",
  "coordinator.ts",
  "store.ts",
  "projection.ts",
  "step.ts",
]

const runs: Record<Scenario, Run> = {
  text: {
    code: 'const r = await tools.shell({ command: "bun test test/session/inbox.test.ts 2>&1 | tail -40", workdir: "packages/core" })\nreturn r.output',
    calls: [
      {
        tool: "shell",
        status: "completed",
        input: { command: "bun test test/session/inbox.test.ts 2>&1 | tail -40", workdir: "packages/core" },
      },
    ],
    output: testRun,
  },
  "logs-only": {
    code: [
      "for (const name of " + JSON.stringify(files) + ") {",
      '  const text = await Bun.file("packages/core/src/session/" + name).text()',
      '  console.log(name.padEnd(16), String(text.split("\\n").length).padStart(5), "lines", text.includes("Effect.fn") ? "uses Effect.fn" : "")',
      "}",
    ].join("\n"),
    calls: files.map((name) => ({
      tool: "Bun",
      status: "completed" as const,
      input: { method: "file", path: "packages/core/src/session/" + name },
    })),
    output:
      "Logs:\n" +
      files
        .map(
          (name, index) =>
            name.padEnd(16) +
            " " +
            String(120 + index * 97).padStart(5) +
            " lines " +
            (index % 3 ? "uses Effect.fn" : ""),
        )
        .join("\n"),
  },
  array: { code, calls, output: JSON.stringify([firstRun, secondRun]) },
  "object-logs": {
    code,
    calls,
    output: [
      JSON.stringify({
        before: {
          pass: 3,
          fail: 1,
          failing: ["checks the connection in the session location instead of the launch directory"],
        },
        after: { pass: 43, fail: 0, expects: 135, files: 8, typecheck: "✓ No type errors in 1,050 files" },
        diff: secondRun.split("\n").slice(0, 3).join("\n"),
      }),
      "Logs:\nrestored HEAD copy of use-connected.tsx\nreapplied the fix\n[warn] bun typecheck printed 0 errors",
    ].join("\n\n"),
  },
  error: {
    code,
    calls: [...calls.slice(0, 5), { ...calls[5], status: "error" }],
    output: "",
    error:
      "ShellError: command exited with code 2\n  bun typecheck: src/component/use-connected.tsx(14,9): error TS2345: Argument of type 'string | undefined' is not assignable to parameter of type 'string'.\n    at tools.shell (execute.js:8:18)",
  },
}

export const Variants = {
  args: { scenario: "text" },
  argTypes: {
    scenario: { options: ["text", "logs-only", "array", "object-logs", "error"], control: { type: "radio" } },
  },
  render: (args: { scenario: Scenario }) => {
    const run = () => runs[args.scenario]

    return (
      <div data-component="ev-page">
        <Frame
          width="720px"
          title="A. Production"
          description="The timeline row as it ships. Its code button opens today's dialog: code, then output as text."
        >
          <Production run={run()} />
        </Frame>
        <Frame
          width="720px"
          title="G. Result-focused"
          description="Built for the common case: the result fills the dialog as console output, a single call sits in the header, and code and calls are folded below."
        >
          <Focused run={run()} />
        </Frame>
        <Frame
          width="720px"
          title="B. Result first, with tabs"
          description="Opens on what came back. Strings keep their line breaks, each array item is its own cell, and Raw is one click away. Calls, Code and Logs are tabs."
        >
          <Tabbed run={run()} />
        </Frame>
        <Frame
          width="1040px"
          title="C. Side by side"
          description="Code and result in two columns so neither pushes the other out of view. Lines that made a call carry its status; click one to see its input."
        >
          <Split run={run()} />
        </Frame>
        <Frame
          width="760px"
          title="D. Annotated trace"
          description="One column read top to bottom like a notebook: each line that called a tool shows a chip per call, and the return value (or the throw) is the last step."
        >
          <Trace run={run()} />
        </Frame>
        <Frame
          width="720px"
          title="E. Result explorer"
          description="A collapsible tree for structured results with sizes at a glance, multi-line strings opened in place, per-value copy and a filter."
        >
          <Explorer run={run()} />
        </Frame>
        <Frame
          width="1040px"
          title="F. Docked inspector"
          description="No modal: the details dock beside the timeline and follow whichever execute row is selected, with a summary strip and folding sections."
        >
          <Docked run={run()} />
        </Frame>
      </div>
    )
  },
}

function Frame(props: { width: string; title: string; description: string; children: JSX.Element }) {
  return (
    <section data-component="ev-frame" style={{ "max-width": props.width }}>
      <header>
        <h2>{props.title}</h2>
        <p>{props.description}</p>
      </header>
      {props.children}
    </section>
  )
}

function Production(props: { run: Run }) {
  const document = createMemo(() =>
    labDocument([
      labTool(
        "variant_execute",
        "execute",
        props.run.error ? "error" : "completed",
        { code: props.run.code },
        {
          output: props.run.output,
          error: props.run.error,
          metadata: props.run.error ? { toolCalls: props.run.calls, error: true } : { toolCalls: props.run.calls },
        },
      ),
    ]),
  )

  return (
    <CurrentSessionProviders document={document()}>
      <SessionTimeline document={document()} />
    </CurrentSessionProviders>
  )
}

function Focused(props: { run: Run }) {
  const parsed = createMemo(() => parse(props.run))
  // The header names the one call worth naming: the one that failed, or the only one.

  const headCall = () =>
    props.run.calls.find((call) => call.status === "error") ??
    (props.run.calls.length === 1 ? props.run.calls[0] : undefined)

  const logs = () => parsed().sections.flatMap((section) => section.lines)
  const logsOnly = () => !parsed().result.trim() && logs().length > 0
  // JSON hides multi-line text behind escapes, so those results are laid out by shape; other JSON reads fine indented.
  const laidOut = () => parsed().value !== undefined && hasMultiline(parsed().value)

  return (
    <div data-component="ev-surface" data-variant="focused">
      <div data-slot="ev-head">
        <span data-slot="ev-title">Execute</span>
        <Show when={headCall()}>
          {(call) => (
            <span data-slot="ev-head-call" data-status={call().status} title={callHeadline(call())}>
              <span>{callName(call())}</span> {callHeadline(call())}
            </span>
          )}
        </Show>
        <span data-slot="ev-spacer" />
        <CopyButton label="Copy result" />
        <IconButton icon={<Icon name="close" />} size="normal" variant="ghost" aria-label="Close" />
      </div>
      <div data-slot="ev-body">
        <Show
          when={props.run.error}
          fallback={
            <>
              <Switch fallback={<ConsoleOutput output={logsOnly() ? logs().join("\n") : parsed().result} />}>
                <Match when={laidOut()}>
                  <div data-slot="ev-box">
                    <Value value={parsed().value} />
                  </div>
                </Match>
                <Match when={parsed().json}>
                  {(json) => (
                    <div data-slot="ev-box">
                      <SourceFile name="output.json" contents={json()} />
                    </div>
                  )}
                </Match>
              </Switch>
              <Show when={!logsOnly() && logs().length > 0}>
                <Fold label="Logs">
                  <ConsoleOutput output={logs().join("\n")} />
                </Fold>
              </Show>
            </>
          }
        >
          {(error) => (
            <div data-slot="ev-box">
              <pre data-slot="ev-error">{error()}</pre>
            </div>
          )}
        </Show>
        <div data-slot="ev-folds">
          <Fold label="Code">
            <div data-slot="ev-box">
              <SourceFile name="execute.js" contents={props.run.code} />
            </div>
          </Fold>
          <Show when={props.run.calls.length > 1}>
            <Fold label="Calls">
              <div data-slot="ev-box">
                <CallList calls={props.run.calls} />
              </div>
            </Fold>
          </Show>
        </div>
      </div>
    </div>
  )
}

function hasMultiline(value: unknown): boolean {
  if (typeof value === "string") return value.includes("\n")

  return entries(value).some(([, item]) => hasMultiline(item))
}

function Tabbed(props: { run: Run }) {
  const parsed = createMemo(() => parse(props.run))
  const [tab, setTab] = createSignal("result")
  const [raw, setRaw] = createSignal(false)

  return (
    <div data-component="ev-surface">
      <Head run={props.run}>
        <SegmentedControl value={tab()} onChange={(value) => value && setTab(value)} aria-label="Execute details">
          <SegmentedControlItem value="result">{props.run.error ? "Error" : "Result"}</SegmentedControlItem>
          <SegmentedControlItem value="calls">Calls {props.run.calls.length}</SegmentedControlItem>
          <SegmentedControlItem value="code">Code</SegmentedControlItem>
          <Show when={parsed().sections.length > 0}>
            <SegmentedControlItem value="logs">Logs</SegmentedControlItem>
          </Show>
        </SegmentedControl>
      </Head>
      <div data-slot="ev-body">
        <Switch>
          <Match when={tab() === "result"}>
            <div data-slot="ev-label">
              <span>{props.run.error ? "Thrown" : describe(parsed().value, parsed().result)}</span>
              <Show when={!props.run.error && parsed().value !== undefined}>
                <span>
                  <button type="button" data-slot="ev-toggle" aria-pressed={!raw()} onClick={() => setRaw(false)}>
                    Formatted
                  </button>
                  <button type="button" data-slot="ev-toggle" aria-pressed={raw()} onClick={() => setRaw(true)}>
                    Raw
                  </button>
                </span>
              </Show>
            </div>
            <div data-slot="ev-box">
              <Show when={!props.run.error} fallback={<pre data-slot="ev-error">{props.run.error}</pre>}>
                <Show
                  when={!raw() && parsed().value !== undefined}
                  fallback={<SourceFile name="output.json" contents={parsed().json ?? parsed().result} />}
                >
                  <Value value={parsed().value} />
                </Show>
              </Show>
            </div>
          </Match>
          <Match when={tab() === "calls"}>
            <div data-slot="ev-box">
              <CallList calls={props.run.calls} />
            </div>
          </Match>
          <Match when={tab() === "code"}>
            <div data-slot="ev-box">
              <SourceFile name="execute.js" contents={props.run.code} />
            </div>
          </Match>
          <Match when={tab() === "logs"}>
            <Sections sections={parsed().sections} />
          </Match>
        </Switch>
      </div>
    </div>
  )
}

function Split(props: { run: Run }) {
  const parsed = createMemo(() => parse(props.run))
  const [selected, setSelected] = createSignal<number>()

  return (
    <div data-component="ev-surface">
      <Head run={props.run} />
      <div data-slot="ev-body">
        <div data-slot="ev-split">
          <section>
            <div data-slot="ev-label">
              Code <span data-slot="ev-label-hint">{lines(props.run.code)} lines</span>
              <CopyButton label="Copy code" />
            </div>
            <div data-slot="ev-box">
              <AnnotatedCode run={props.run} selected={selected()} onSelect={setSelected} variant="gutter" />
            </div>
          </section>
          <section>
            <div data-slot="ev-label">
              {props.run.error ? "Error" : "Result"}
              <Show when={!props.run.error}>
                <span data-slot="ev-label-hint">{describe(parsed().value, parsed().result)}</span>
              </Show>
              <CopyButton label="Copy result" />
            </div>
            <div data-slot="ev-box">
              <Show when={!props.run.error} fallback={<pre data-slot="ev-error">{props.run.error}</pre>}>
                <Value value={parsed().value ?? parsed().result} />
              </Show>
            </div>
            <Sections sections={parsed().sections} />
          </section>
        </div>
      </div>
    </div>
  )
}

function Trace(props: { run: Run }) {
  const parsed = createMemo(() => parse(props.run))
  const [selected, setSelected] = createSignal<number>()

  return (
    <div data-component="ev-surface">
      <Head run={props.run} />
      <div data-slot="ev-body">
        <div data-slot="ev-box">
          <AnnotatedCode run={props.run} selected={selected()} onSelect={setSelected} variant="chips" />
          <div data-slot="ev-return">
            <Show
              when={!props.run.error}
              fallback={
                <>
                  <div data-slot="ev-label">
                    <Icon name="outline-hexagonal-warning" size="small" /> Threw on line {failedLine(props.run) + 1}
                  </div>
                  <pre data-slot="ev-error">{props.run.error}</pre>
                </>
              }
            >
              <div data-slot="ev-label">
                <Icon name="arrow-right" size="small" /> Returned
                <span data-slot="ev-label-hint">{describe(parsed().value, parsed().result)}</span>
              </div>
              <Value value={parsed().value ?? parsed().result} />
            </Show>
            <For each={parsed().sections}>
              {(section) => (
                <>
                  <div data-slot="ev-label">
                    {section.label}
                    <span data-slot="ev-label-hint">{section.lines.length}</span>
                  </div>
                  <pre data-slot="ev-logs">{section.lines.join("\n")}</pre>
                </>
              )}
            </For>
          </div>
        </div>
      </div>
    </div>
  )
}

function Explorer(props: { run: Run }) {
  const parsed = createMemo(() => parse(props.run))
  const [query, setQuery] = createSignal("")

  return (
    <div data-component="ev-surface">
      <Head run={props.run}>
        <button type="button" data-slot="ev-toggle">
          <Icon name="code" size="small" /> Code
        </button>
      </Head>
      <div data-slot="ev-body">
        <Show
          when={!props.run.error}
          fallback={
            <div data-slot="ev-box">
              <pre data-slot="ev-error">{props.run.error}</pre>
            </div>
          }
        >
          <div data-slot="ev-label">
            <input
              data-slot="ev-search"
              placeholder="Filter result"
              value={query()}
              onInput={(event) => setQuery(event.currentTarget.value)}
            />
          </div>
          <div data-slot="ev-box">
            <div data-component="ev-tree">
              <TreeNode name="result" value={parsed().value ?? parsed().result} depth={0} query={query()} />
            </div>
          </div>
          <Sections sections={parsed().sections} />
        </Show>
      </div>
    </div>
  )
}

function TreeNode(props: { name: string; value: unknown; depth: number; query: string }) {
  const children = () => entries(props.value)
  const multiline = () => typeof props.value === "string" && props.value.includes("\n")
  const expandable = () => children().length > 0 || multiline()
  const [open, setOpen] = createSignal(props.depth < 2)

  const matches = () =>
    !props.query ||
    props.name.toLowerCase().includes(props.query.toLowerCase()) ||
    JSON.stringify(props.value).toLowerCase().includes(props.query.toLowerCase())

  const toggle = () => expandable() && setOpen((value) => !value)

  return (
    <Show when={matches()}>
      <div data-slot="ev-node" style={{ "--ev-depth": props.depth }}>
        <div
          data-slot="ev-node-row"
          role={expandable() ? "button" : undefined}
          tabIndex={expandable() ? 0 : undefined}
          aria-expanded={expandable() ? open() : undefined}
          onClick={toggle}
          onKeyDown={(event) => {
            if (event.key !== "Enter" && event.key !== " ") return
            event.preventDefault()
            toggle()
          }}
        >
          <span data-slot="ev-node-arrow" data-open={(expandable() && open()) || undefined}>
            {expandable() ? "›" : ""}
          </span>
          <span data-slot="ev-node-key">{props.name}</span>
          <Show
            when={expandable()}
            fallback={<span data-slot="ev-node-scalar">{highlight(scalar(props.value), props.query)}</span>}
          >
            <span data-slot="ev-node-hint">{hint(props.value, open())}</span>
          </Show>
          <span data-slot="ev-node-copy">Copy</span>
        </div>
        <Show when={expandable() && open()}>
          <Show
            when={multiline()}
            fallback={
              <For each={children()}>
                {([key, value]) => <TreeNode name={key} value={value} depth={props.depth + 1} query={props.query} />}
              </For>
            }
          >
            <pre data-slot="ev-node-text">{highlight(String(props.value), props.query)}</pre>
          </Show>
        </Show>
      </div>
    </Show>
  )
}

function Docked(props: { run: Run }) {
  const parsed = createMemo(() => parse(props.run))
  const failed = () => props.run.calls.filter((call) => call.status === "error").length

  return (
    <div data-slot="ev-dock">
      <div data-slot="ev-dock-timeline">
        <div data-slot="ev-ghost" style={{ width: "62%" }} />
        <div data-slot="ev-ghost" style={{ width: "48%" }} />
        <div data-slot="ev-dock-row">
          <Icon name="terminal" size="small" />
          <span style={{ "font-weight": 530 }}>Execute</span>
          <span style={{ color: "var(--v2-text-text-muted)" }}>shell [command=git diff --stat; bun test…]</span>
        </div>
        <div data-slot="ev-ghost" style={{ width: "70%" }} />
        <div data-slot="ev-ghost" style={{ width: "55%" }} />
        <div data-slot="ev-ghost" style={{ width: "30%" }} />
      </div>
      <aside data-slot="ev-dock-panel">
        <Head run={props.run} compact />
        <div data-slot="ev-body">
          <div data-slot="ev-summary">
            <div>
              <span>Status</span>
              <span>{props.run.error ? "Failed" : "Completed"}</span>
            </div>
            <div>
              <span>Calls</span>
              <span>{props.run.calls.length + (failed() ? ", " + failed() + " failed" : "")}</span>
            </div>
            <div>
              <span>{props.run.error ? "Error" : "Result"}</span>
              <span>{props.run.error ? "ShellError" : describe(parsed().value, parsed().result)}</span>
            </div>
          </div>
          <Fold label={props.run.error ? "Error" : "Result"} defaultOpen>
            <div data-slot="ev-box">
              <Show when={!props.run.error} fallback={<pre data-slot="ev-error">{props.run.error}</pre>}>
                <Value value={parsed().value ?? parsed().result} />
              </Show>
            </div>
          </Fold>
          <Fold label="Calls" hint={String(props.run.calls.length)}>
            <div data-slot="ev-box">
              <CallList calls={props.run.calls} />
            </div>
          </Fold>
          <Fold label="Code" hint={lines(props.run.code) + " lines"}>
            <div data-slot="ev-box">
              <SourceFile name="execute.js" contents={props.run.code} />
            </div>
          </Fold>
          <For each={parsed().sections}>
            {(section) => (
              <Fold label={section.label} hint={String(section.lines.length)} defaultOpen>
                <div data-slot="ev-box">
                  <pre data-slot="ev-logs">{section.lines.join("\n")}</pre>
                </div>
              </Fold>
            )}
          </For>
        </div>
      </aside>
    </div>
  )
}

function Fold(props: { label: string; hint?: string; defaultOpen?: boolean; children: JSX.Element }) {
  const [open, setOpen] = createSignal(props.defaultOpen ?? false)

  return (
    <section data-slot="ev-fold">
      <button type="button" data-slot="ev-fold-head" aria-expanded={open()} onClick={() => setOpen((value) => !value)}>
        <Icon name={open() ? "chevron-down" : "chevron-right"} size="small" />
        {props.label}
        <Show when={props.hint}>{(hint) => <span data-slot="ev-label-hint">{hint()}</span>}</Show>
      </button>
      <Show when={open()}>{props.children}</Show>
    </section>
  )
}

function Head(props: { run: Run; compact?: boolean; children?: JSX.Element }) {
  return (
    <div data-slot="ev-head">
      <span data-slot="ev-title">Execute</span>
      <Badge variant={props.run.error ? "danger" : "neutral"}>{props.run.error ? "Failed" : "Completed"}</Badge>
      <Show when={!props.compact}>
        <span data-slot="ev-meta">{props.run.calls.length} calls</span>
      </Show>
      <span data-slot="ev-spacer" />
      {props.children}
      <IconButton icon={<Icon name="close" />} size="normal" variant="ghost" aria-label="Close" />
    </div>
  )
}

function CopyButton(props: { label: string }) {
  return <IconButton icon={<Icon name="copy" />} size="normal" variant="ghost-muted" aria-label={props.label} />
}

function SourceFile(props: { name: string; contents: string }) {
  return (
    <File
      mode="text"
      file={{ name: props.name, contents: props.contents, cacheKey: checksum(props.contents) }}
      overflow="wrap"
      lineHoverHighlight="disabled"
    />
  )
}

// A returned value laid out by shape, so strings keep their line breaks instead of showing escaped newlines.
function Value(props: { value: unknown }): JSX.Element {
  return (
    <div data-component="ev-value">
      <Switch fallback={<div data-slot="ev-scalar">{scalar(props.value)}</div>}>
        <Match when={typeof props.value === "string"}>
          <pre data-slot="ev-string">{String(props.value)}</pre>
        </Match>
        <Match when={entries(props.value).length > 0}>
          <div data-slot="ev-items">
            <For each={entries(props.value)}>
              {([key, value]) => (
                <div data-slot="ev-item">
                  <span data-slot="ev-key">{key}</span>
                  <Value value={value} />
                </div>
              )}
            </For>
          </div>
        </Match>
      </Switch>
    </div>
  )
}

function CallList(props: { calls: Call[] }) {
  const [open, setOpen] = createSignal<number>()

  return (
    <div data-component="ev-calls">
      <Index each={props.calls}>
        {(call, index) => (
          <>
            <button
              type="button"
              data-slot="ev-call"
              aria-expanded={open() === index}
              onClick={() => setOpen((value) => (value === index ? undefined : index))}
            >
              <span data-slot="ev-call-index">{index + 1}</span>
              <StatusIcon status={call().status} />
              <span>{callName(call())}</span>
              <span data-slot="ev-call-args">{callSummary(call())}</span>
            </button>
            <Show when={open() === index}>
              <CallDetail call={call()} />
            </Show>
          </>
        )}
      </Index>
    </div>
  )
}

function CallDetail(props: { call: Call }) {
  return (
    <div data-slot="ev-call-detail">
      <For each={Object.entries(props.call.input)}>
        {([key, value]) => (
          <div>
            <b>{key}:</b> {value}
          </div>
        )}
      </For>
    </div>
  )
}

function StatusIcon(props: { status: Call["status"] }) {
  return (
    <span data-slot="ev-status" data-status={props.status}>
      <Switch fallback={<Icon name="check" size="small" />}>
        <Match when={props.status === "error"}>
          <Icon name="outline-hexagonal-warning" size="small" />
        </Match>
        <Match when={props.status === "running"}>…</Match>
      </Switch>
    </span>
  )
}

function AnnotatedCode(props: {
  run: Run
  selected?: number
  onSelect: (line: number | undefined) => void
  variant: "gutter" | "chips"
}) {
  const source = createMemo(() => props.run.code.split("\n"))
  const attached = createMemo(() => attach(source(), props.run.calls))

  return (
    <div data-component="ev-code">
      <Index each={source()}>
        {(text, line) => {
          const lineCalls = () => attached().get(line) ?? []

          const status = () =>
            lineCalls().some((call) => call.status === "error")
              ? "error"
              : lineCalls().some((call) => call.status === "running")
                ? "running"
                : "completed"

          const select = () => {
            if (lineCalls().length === 0) return
            props.onSelect(props.selected === line ? undefined : line)
          }

          return (
            <>
              <div
                data-slot="ev-line"
                data-call={lineCalls().length ? "" : undefined}
                data-selected={props.selected === line ? "" : undefined}
                onClick={select}
              >
                <span data-slot="ev-gutter">{line + 1}</span>
                <Show when={props.variant === "gutter"}>
                  <span data-slot="ev-marker">
                    <Show when={lineCalls().length}>
                      <StatusIcon status={status()} />
                    </Show>
                  </span>
                </Show>
                <span data-slot="ev-source">
                  {text()}
                  <Show when={props.variant === "chips"}>
                    <For each={lineCalls()}>
                      {(call) => (
                        <span data-slot="ev-chip" data-status={call.status}>
                          <StatusIcon status={call.status} />
                          {callName(call)}
                        </span>
                      )}
                    </For>
                  </Show>
                </span>
              </div>
              <Show when={props.selected === line}>
                <div data-slot="ev-line">
                  <span data-slot="ev-gutter" />
                  <Show when={props.variant === "gutter"}>
                    <span data-slot="ev-marker" />
                  </Show>
                  <span>
                    <For each={lineCalls()}>{(call) => <CallDetail call={call} />}</For>
                  </span>
                </div>
              </Show>
            </>
          )
        }}
      </Index>
    </div>
  )
}

function Sections(props: { sections: { label: string; lines: string[] }[] }) {
  return (
    <For each={props.sections}>
      {(section) => (
        <>
          <div data-slot="ev-label">
            {section.label}
            <span data-slot="ev-label-hint">{section.lines.length}</span>
          </div>
          <div data-slot="ev-box">
            <pre data-slot="ev-logs">{section.lines.join("\n")}</pre>
          </div>
        </>
      )}
    </For>
  )
}

// Reads the same output string production gets: the result (compact JSON when structured), then Warnings and Logs.
// A script that only logs has no result, so its output starts with the section.
function parse(run: Run) {
  const end = run.output.search(/(^|\n\n)(Warnings|Logs):\n/)
  const result = end === -1 ? run.output : run.output.slice(0, end)
  const json = formatExecuteOutput(result).json

  return {
    json,
    result,
    // SAFETY: formatExecuteOutput only returns json for a result it already parsed as JSON.
    value: json === undefined ? undefined : (JSON.parse(json) as unknown),
    sections: (end === -1 ? "" : run.output.slice(end).trim())
      .split(/\n\n(?=(?:Warnings|Logs):\n)/)
      .filter(Boolean)
      .map((section) => {
        const [head = "", ...rest] = section.split("\n")

        return { label: head.replace(/:$/, ""), lines: rest }
      }),
  }
}

// Calls carry no source position, so each is matched to the next line that names its tool, wrapping round for loops.
function attach(source: string[], list: Call[]) {
  const result = new Map<number, Call[]>()
  const indexes = [...source.keys()]

  list.reduce((cursor, call) => {
    const needle = call.tool === "Bun" ? "Bun." + call.input.method : "tools." + call.tool
    const line = [...indexes.slice(cursor), ...indexes.slice(0, cursor)].find((index) => source[index].includes(needle))

    if (line === undefined) return cursor
    result.set(line, [...(result.get(line) ?? []), call])

    return line + 1
  }, 0)

  return result
}

function failedLine(run: Run) {
  const attached = attach(run.code.split("\n"), run.calls)

  return [...attached.entries()].find(([, list]) => list.some((call) => call.status === "error"))?.[0] ?? 0
}

function entries(value: unknown): [string, unknown][] {
  if (Array.isArray(value)) return value.map((item, index) => [String(index), item])

  if (value && typeof value === "object") return Object.entries(value)

  return []
}

function describe(value: unknown, fallback: string) {
  if (Array.isArray(value)) return "Array of " + value.length

  if (value && typeof value === "object") return "Object, " + Object.keys(value).length + " keys"

  return lines(fallback) + " lines"
}

function hint(value: unknown, open: boolean) {
  if (typeof value === "string") return open ? lines(value) + " lines" : JSON.stringify(value.split("\n")[0]) + " …"

  if (Array.isArray(value)) return "[" + value.length + "]"
  const keys = Object.keys(value ?? {})

  return open ? "{" + keys.length + "}" : "{ " + keys.join(", ") + " }"
}

function scalar(value: unknown) {
  return typeof value === "string" ? JSON.stringify(value) : String(value)
}

function highlight(text: string, query: string): JSX.Element {
  const index = query ? text.toLowerCase().indexOf(query.toLowerCase()) : -1

  if (index === -1) return text

  return (
    <>
      {text.slice(0, index)}
      <mark data-slot="ev-match">{text.slice(index, index + query.length)}</mark>
      {highlight(text.slice(index + query.length), query)}
    </>
  )
}

function lines(text: string) {
  return text.split("\n").length
}

function callName(call: Call) {
  return call.tool === "Bun" ? "Bun." + call.input.method : call.tool
}

// The one argument that says what a call did, for the header.
function callHeadline(call: Call) {
  return call.input.command ?? call.input.path ?? call.input.url ?? callSummary(call)
}

function callSummary(call: Call) {
  return Object.entries(call.input)
    .filter(([key]) => !(call.tool === "Bun" && key === "method"))
    .map(([key, value]) => key + "=" + value.replace(/\s+/g, " "))
    .join(", ")
}
