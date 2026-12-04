# Mira Branding Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the TUI home logo with the user's 9x65 Braille art and rename the visible TUI branding from OpenCode to Mira, without renaming the `opencode` command, config directory, packages, or OpenCode Console/Go services.

**Architecture:** `packages/tui/src/logo.ts` owns the art and the compact `mark` used by the mini splash. `component/logo.tsx` chooses between the full art, a one-line `mira` fallback, and no logo based on terminal dimensions. `util/presentation.ts` prints the same art in the exit epilogue. `mini/splash.ts` uses the compact mark and `mira mini` labels. The remaining visible strings are replaced in place; theme tokens, not hardcoded colors, color the logo.

**Tech Stack:** TypeScript, SolidJS, OpenTUI (`@opentui/solid`), Bun test, Effect-based TUI app.

**Spec:** `docs/superpowers/specs/2026-12-04-mira-branding-design.md`

## Global Constraints

- Keep the binary and command name `opencode`, the `opencode` config directory, package names, service names (`OpenCode Console`, `OpenCode Go`), provider label `OpenCode`, URLs, and `opencode ...` command examples unchanged.
- Keep the `go` export in `src/logo.ts` unchanged; the Go upsell animation still uses it.
- Never hardcode logo colors. The home and epilogue logo use `theme.text.base` / ANSI dim.
- The full art is exactly 9 rows x 65 Braille cells (U+2800-U+28FF). Do not add, remove, or reorder rows.
- `logo.mark` is 4 rows x 5 columns, with a blank first row so `mark.slice(1)` matches the existing 3-row mini-splash shape.
- Keep the existing test style: renderer tests use `testRender`, wrapped in `TestTuiContexts` + `ConfigProvider` + `ThemeProvider`.
- Run tests from `packages/tui`, never from the repository root.
- Use conventional commits: `feat(tui): ...`.
- The branch is already `mira-branding`.

## Review Focus

- Terminal exactly 68 columns wide: the 65-cell art plus 2 cells of home padding on each side no longer fits, so the screen must show `mira` and must not clip Braille rows (Task 1 test).
- Terminal 19 rows high: the 9-row art plus the 3-row home footer, 6-row prompt, and 1-row gap would overflow, so it must show `mira`; at 20 rows the art fits, and at 11 rows the logo must disappear entirely (Task 1 test).
- Art drift: the data must remain exactly 9 rows of 65 Braille cells, and the epilogue must print every row in order (Task 1 and Task 2 tests).
- Epilogue escape codes: every art row must be wrapped in `\x1b[90m...\x1b[0m` while the existing Session/Continue rows stay unchanged (Task 2 test).
- Mini splash at narrow widths and in mono mode: `mira mini` / `[M]` must fit without losing the complete resume command, and mono output must stay ASCII-only (Task 3 tests).

## File Structure

- `packages/tui/src/logo.ts` - Braille art, compact M mark, unchanged `go` art.
- `packages/tui/src/component/logo.tsx` - home rendering and dimension fallbacks.
- `packages/tui/src/util/presentation.ts` - exit epilogue wordmark.
- `packages/tui/src/mini/splash.ts` - entry/exit mini splash labels and mark.
- `packages/tui/src/app.tsx`, `attention.ts`, `config/index.tsx`, `component/dialog-update.tsx`, `component/error-component.tsx`, `component/terminal-pane.tsx`, `mini/footer.prompt.tsx`, `mini/footer.permission.tsx`, `mini/runtime.lifecycle.ts`, `routes/session/permission.tsx`, `feature-plugins/sidebar/footer.tsx`, `feature-plugins/system/stats.tsx`, `feature-plugins/system/storybook/highlights.tsx` - visible branding strings.
- `packages/tui/test/component/logo.test.tsx` (new), `test/util/presentation.test.ts`, `test/mini/splash.test.ts`, `test/mini/footer.test.ts`, `test/component/dialog-update.test.tsx`, `test/feature-plugins/sidebar-footer.test.tsx`, `test/mini/blocker.responsive.test.tsx`, `test/stats.view.test.tsx`, `test/app-lifecycle.test.tsx` - proof.

---

### Task 1: Replace the home logo with the Mira Braille art

**Files:**
- Modify: `packages/tui/src/logo.ts`
- Modify: `packages/tui/src/component/logo.tsx`
- Test: `packages/tui/test/component/logo.test.tsx` (create)

**Interfaces:**
- Consumes: `theme.text.base` from `useTheme()`.
- Produces: `logo.art: string[]` (9 rows, 65 cells each), `logo.mark: string[]` (4 rows, 5 cells each), and the unchanged `Logo` component. Keep `logo.left`/`logo.right` temporarily so the epilogue still compiles until Task 2 removes them.
- Later tasks consume `logo.art` (Task 2) and `logo.mark` (Task 3).

- [ ] **Step 1: Prepare the workspace**

The clone is sparse and has no `node_modules`, so workspace resolution will fail. From the repository root:

```bash
git sparse-checkout disable
bun install
git add docs/superpowers/specs/2026-12-04-mira-branding-design.md docs/superpowers/plans/2026-12-04-mira-branding.md
git commit -m "docs: add mira branding design and plan"
```

Expected: every command exits 0 and `node_modules` exists at the repository root. If the installed Bun rejects the lockfile as newer, run `bun upgrade` to the repo's pinned 1.4.4 and retry.

- [ ] **Step 2: Write the failing test**

Create `packages/tui/test/component/logo.test.tsx`:

```tsx
/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { testRender } from "@opentui/solid"
import { Logo } from "../../src/component/logo"
import { ConfigProvider } from "../../src/config"
import { ThemeProvider } from "../../src/context/theme"
import { logo } from "../../src/logo"
import { emptyThemeSource } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

async function render(width: number, height: number, mode: "dark" | "light" = "dark") {
  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <ThemeProvider mode={mode} source={emptyThemeSource}>
            <Logo />
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width, height },
  )
  try {
    await app.renderOnce()
    return app.captureCharFrame()
  } finally {
    app.renderer.destroy()
  }
}

test("logo art is nine rows of 65 braille cells", () => {
  expect(logo.art).toHaveLength(9)
  for (const line of logo.art) {
    expect([...line]).toHaveLength(65)
    expect(line).toMatch(/^[\u2800-\u28ff]{65}$/)
  }
})

test.each(["dark", "light"] as const)("wide home renders the braille art (%s)", async (mode) => {
  const frame = await render(100, 30, mode)
  for (const line of logo.art) expect(frame).toContain(line)
})

test("the art needs 69 columns because home pads two cells on each side", async () => {
  expect(await render(69, 30)).toContain(logo.art[0])

  const narrow = await render(68, 30)
  expect(narrow).toContain("mira")
  expect(narrow).not.toContain(logo.art[0])
})

test("short terminals use the mira wordmark and hide it below 12 rows", async () => {
  const short = await render(100, 19)
  expect(short).toContain("mira")
  expect(short).not.toContain(logo.art[0])

  expect(await render(100, 20)).toContain(logo.art[0])
  expect(await render(100, 11)).not.toContain("mira")
})
```

- [ ] **Step 3: Run the test to verify it fails**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/component/logo.test.tsx
```

Expected: FAIL because `logo.art` is undefined and the old component renders `open`/`code`.

- [ ] **Step 4: Replace the logo data**

Replace the `logo` export at the top of `packages/tui/src/logo.ts` with this object (keep the existing `go` export below it unchanged):

```ts
export const logo = {
  art: [
    "⣿⣿⣿⣿⣿⣷⣿⣿⣿⡅⡹⢿⠆⠙⠋⠉⠻⠿⣿⣿⣿⣿⣿⣿⣮⠻⣦⡙⢷⡑⠘⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣷⣌⠡⠌⠂⣙⠻⣛⠻⠷⠐⠈⠛⢱⣮⣷⣽⣿",
    "⣿⣿⣿⣿⡇⢿⢹⣿⣶⠐⠁⠀⣀⣠⣤⠄⠀⠀⠈⠙⠻⣿⣿⣿⣦⣵⣌⠻⣷⢝⠦⠚⢿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⢟⣻⣿⣊⡃⠀⣙⠿⣿⣿⣿⣎⢮⡀⢮⣽⣿⣿",
    "⢿⣿⣿⣿⣧⡸⡎⡛⡩⠖⠀⣴⣿⣿⣿⠀⠀⠀⠀⠸⠇⠀⠙⢿⣿⣿⣿⣷⣌⢷⣑⢷⣄⠻⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⡿⣫⠶⠛⠉⠀⠁⠀⠈⠈⠀⠠⠜⠻⣿⣆⢿⣼⣿⣿⣿",
    "⢐⣿⣿⣿⣿⣧⢧⣧⢻⣦⢀⣹⣿⣿⣿⣇⠀⠄⠀⠀⠀⡀⠀⠈⢻⣿⣿⣿⣿⣷⣝⢦⡹⠷⡙⢿⣿⣿⣿⣿⣿⣿⣿⣿⠈⠁⠀⠀⠀⠁⠀⠀⠀⠱⣶⣄⡀⠀⠈⠛⠜⣿⣿⣿⣿",
    "⠀⠊⢫⣿⣏⣿⡌⣼⣄⢫⡌⣿⣿⣿⣿⣿⣦⡈⠲⣄⣤⣤⡡⢀⣠⣿⣿⣿⣿⣿⣿⣷⣼⣍⢬⣦⡙⣿⣿⣿⣿⣿⣯⢁⡄⠀⡀⡀⠀⠄⢈⣠⢪⠀⣿⣿⣿⣦⠀⢉⢂⠹⡿⣿⣿",
    "⠀⠀⠄⢹⢃⢻⣟⠙⣿⣦⠱⢻⣿⣿⣿⣿⣿⣿⣷⣬⣍⣭⣥⣾⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣶⡙⢿⣼⡿⣿⣿⣿⣿⣿⣷⣄⠘⣱⢦⣤⡴⡿⢈⣼⣿⣿⣿⣇⣴⣶⣮⣅⢻⣿⡏",
    "⠀⠀⠈⠹⣇⢡⢿⡆⠻⣿⣷⠀⢻⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣷⣍⡻⣿⣟⣻⣿⣿⣿⣿⣷⣦⣥⣬⣤⣴⣾⣿⣿⣿⣿⣷⣿⣿⣿⣿⣷⡜⠃",
    "⠀⠀⠀⢀⣘⠈⢂⠃⣧⡹⣿⣷⡄⠙⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣮⣅⡙⢿⣟⠿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⠋⡕⠂",
    "⠀⠀⠀⠀⠀⠀⠛⢷⣜⢷⡌⠻⣿⣿⣦⣝⣻⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣯⣹⣷⣦⣹⢿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⠿⠉⠃⠀",
  ],
  mark: ["     ", "█▄ ▄█", "█ █ █", "█   █"],
  // Temporary: the exit epilogue still consumes these until Task 2.
  left: ["                   ", "█▀▀█ █▀▀█ █▀▀█ █▀▀▄", "█__█ █__█ █^^^ █__█", "▀▀▀▀ █▀▀▀ ▀▀▀▀ ▀~~▀"],
  right: ["             ▄     ", "█▀▀▀ █▀▀█ █▀▀█ █▀▀█", "█___ █__█ █__█ █^^^", "▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀"],
}

export const go = {
  left: ["    ", "█▀▀▀", "█_^█", "▀▀▀▀"],
  right: ["    ", "█▀▀█", "█__█", "▀▀▀▀"],
}
```

- [ ] **Step 5: Replace the home renderer**

Replace `packages/tui/src/component/logo.tsx` with:

```tsx
import { TextAttributes } from "@opentui/core"
import { For } from "solid-js"
import { useTerminalDimensions } from "@opentui/solid"
import { useTheme } from "../context/theme"
import { logo } from "../logo"

export function Logo() {
  const theme = useTheme()
  const dimensions = useTerminalDimensions()

  return (
    <box>
      {dimensions().height < 12 ? null : dimensions().width < 69 || dimensions().height < 20 ? (
        <text fg={theme.text.base} attributes={TextAttributes.BOLD} wrapMode="none" selectable={false}>
          mira
        </text>
      ) : (
        <For each={logo.art}>
          {(line) => (
            <text fg={theme.text.base} wrapMode="none" selectable={false}>
              {line}
            </text>
          )}
        </For>
      )}
    </box>
  )
}
```

The 69-column threshold is deliberate: `routes/home.tsx` adds 2 cells of horizontal padding at widths above 44, so 68 columns leave only 64 usable cells for a 65-cell row.

- [ ] **Step 6: Run the test to verify it passes**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/component/logo.test.tsx
```

Expected: PASS, 5 tests.

- [ ] **Step 7: Commit**

```bash
git add packages/tui/src/logo.ts packages/tui/src/component/logo.tsx packages/tui/test/component/logo.test.tsx
git commit -m "feat(tui): replace home logo with mira art"
```

---

### Task 2: Print the Mira art in the exit epilogue

**Files:**
- Modify: `packages/tui/src/logo.ts`
- Modify: `packages/tui/src/util/presentation.ts`
- Test: `packages/tui/test/util/presentation.test.ts`

**Interfaces:**
- Consumes: `logo.art` from Task 1.
- Produces: `epilogue(input)` keeps its existing signature and returns the 9 art rows first, then the existing summary rows. `logo` no longer has `left`/`right`.

- [ ] **Step 1: Update the failing test**

In `packages/tui/test/util/presentation.test.ts`:

1. Add `import { logo } from "../../src/logo"`.
2. Extend the `rows` filter so Braille rows are excluded from the summary comparison:

```ts
const rows = (text: string | undefined) =>
  Bun.stripANSI(text ?? "")
    .split("\n")
    .filter((line) => line.trim() && !/[▀▄█\u2800-\u28ff]/.test(line))
```

3. Add this test after the "prints nothing" test:

```ts
test("prints the braille wordmark before the summary", () => {
  const text = epilogue({ session: { title: "A session", sessionID: "ses_123" } })!
  const lines = Bun.stripANSI(text).split("\n")

  expect(lines.slice(0, logo.art.length)).toEqual(logo.art.map((line) => `  ${line}`))
  expect(lines[logo.art.length]).toBe("")
  for (const line of logo.art) expect(text).toContain(`  \x1b[90m${line}\x1b[0m`)
})
```

- [ ] **Step 2: Run the test to verify it fails**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/util/presentation.test.ts
```

Expected: FAIL because `epilogue()` still prints `logo.left`/`logo.right`.

- [ ] **Step 3: Implement the wordmark**

In `packages/tui/src/util/presentation.ts`, replace the whole `wordmark` function with:

```ts
function wordmark(pad = "") {
  return logo.art.map((line) => `${pad}${dim}${line}${reset}`)
}
```

Keep `reset`, `bold`, `dim`, `SessionEpilogue`, and the `epilogue` body unchanged. In `packages/tui/src/logo.ts`, remove the temporary `left` and `right` fields (and their comment) from the `logo` export; nothing else consumes them now.

- [ ] **Step 4: Run the test to verify it passes**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/util/presentation.test.ts
```

Expected: PASS, 5 tests.

- [ ] **Step 5: Commit**

```bash
git add packages/tui/src/logo.ts packages/tui/src/util/presentation.ts packages/tui/test/util/presentation.test.ts
git commit -m "feat(tui): print mira art in the exit epilogue"
```

---

### Task 3: Rebrand the mini splash

**Files:**
- Modify: `packages/tui/src/mini/splash.ts`
- Test: `packages/tui/test/mini/splash.test.ts`
- Test: `packages/tui/test/mini/footer.test.ts`

**Interfaces:**
- Consumes: `logo.mark` from Task 1.
- Produces: `entrySplashLayout(...).label` starts with `▪ mira mini` (or `[M] mira mini` in mono); `exitSplash` draws the 3 visible rows of `logo.mark` (or `[M]` in mono). The resume command remains `opencode mini -s <id>`.

- [ ] **Step 1: Update the failing tests**

In `packages/tui/test/mini/splash.test.ts`:

1. Add `import { logo } from "../../src/logo"`.
2. Replace every `"oc mini"` label with `"mira mini"` and every `"[O]"` with `"[M]"`.
3. Replace the progressive-admission table with:

```ts
test.each([
  { width: 20, mono: false, version: "local", expected: `${marker} mira mini` },
  { width: 24, mono: false, version: "local", expected: `${marker} mira mini · oc-mini-v2` },
  { width: 31, mono: false, version: "local", expected: `${marker} mira mini vlocal · oc-mini-v2` },
  { width: 33, mono: false, version: "local", expected: `${marker} mira mini vlocal · …/oc-mini-v2` },
  { width: 20, mono: false, version: preview, expected: `${marker} mira mini` },
  { width: 24, mono: false, version: preview, expected: `${marker} mira mini · oc-mini-v2` },
  { width: 24, mono: true, version: preview, expected: "[M] mira mini" },
  { width: 26, mono: true, version: preview, expected: "[M] mira mini - oc-mini-v2" },
  { width: 32, mono: false, version: preview, expected: `${marker} mira mini · oc-mini-v2` },
])("entry progressively admits the basename, whole version, and parent directories (%o)", (input) => {
  const layout = entrySplashLayout({ ...input, detail: "~/src/wt/oc-mini-v2" })
  expect(layout.label + layout.metadata).toBe(input.expected)
})
```

4. In the "preserves admitted information" test, build the expected label from `"mira mini"` and `[M]`:

```ts
const marked = `${mono ? "[M]" : marker} mira mini`
expect(layout.label).toBe(stringWidth(marked) <= width ? marked : "mira mini".slice(0, width))
```

5. In the "skips abbreviated paths" test, use `const label = `${mono ? "[M]" : marker} mira mini``.
6. In the exit test, assert the mark with `logo.mark[1]` and change the mono-only check to `[M]`:

```ts
expect(result.rows[1].startsWith(input.mono ? "[M]" : logo.mark[1])).toBe(true)
...
expect(result.rows.join("\n")).not.toMatch(/Session|Continue|Review mini layout|█|\[M\]/)
```

In `packages/tui/test/mini/footer.test.ts`, change both `"oc mini"` expectations to `"mira mini"` (lines 217 and 220), including the exact row:

```ts
expect(rows.filter((row) => row.includes("mira mini"))).toEqual(["▪ mira mini vtest · /project"])
```

- [ ] **Step 2: Run the tests to verify they fail**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/mini/splash.test.ts test/mini/footer.test.ts
```

Expected: FAIL because the splash still renders `oc mini`, `[O]`, and the Go mark.

- [ ] **Step 3: Implement the mini splash changes**

In `packages/tui/src/mini/splash.ts`:

1. Replace `import { go } from "../logo"` with `import { logo } from "../logo"`.
2. In `buildExit`, replace the mark line with:

```ts
const mark = input.mono ? ["[M]"] : logo.mark.slice(1)
```

3. In `entrySplashLayout`, replace the fallback label and stage label:

```ts
let layout = { label: Locale.takeWidth("mira mini", input.width), version: "", path: "", metadata: "" }
const stages = [
  { label: `${input.mono ? "[M]" : "▪"} mira mini` },
  ...
]
```

Leave the resume command `` `opencode mini -s ${meta.session_id}` `` unchanged.

- [ ] **Step 4: Run the tests to verify they pass**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/mini/splash.test.ts test/mini/footer.test.ts
```

Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add packages/tui/src/mini/splash.ts packages/tui/test/mini/splash.test.ts packages/tui/test/mini/footer.test.ts
git commit -m "feat(tui): rebrand the mini splash"
```

---

### Task 4: Rename the remaining visible branding

**Files:**
- Modify: `packages/tui/src/app.tsx`
- Modify: `packages/tui/src/attention.ts`
- Modify: `packages/tui/src/config/index.tsx`
- Modify: `packages/tui/src/component/dialog-update.tsx`
- Modify: `packages/tui/src/component/error-component.tsx`
- Modify: `packages/tui/src/component/terminal-pane.tsx`
- Modify: `packages/tui/src/routes/session/permission.tsx`
- Modify: `packages/tui/src/mini/footer.prompt.tsx`
- Modify: `packages/tui/src/mini/footer.permission.tsx`
- Modify: `packages/tui/src/mini/runtime.lifecycle.ts`
- Modify: `packages/tui/src/feature-plugins/sidebar/footer.tsx`
- Modify: `packages/tui/src/feature-plugins/system/stats.tsx`
- Modify: `packages/tui/src/feature-plugins/system/storybook/highlights.tsx`
- Test: `packages/tui/test/app-lifecycle.test.tsx`
- Test: `packages/tui/test/component/dialog-update.test.tsx`
- Test: `packages/tui/test/feature-plugins/sidebar-footer.test.tsx`
- Test: `packages/tui/test/mini/blocker.responsive.test.tsx`
- Test: `packages/tui/test/stats.view.test.tsx`

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces: every user-visible TUI label that names the product says `Mira`; terminal titles use `Mira` and `Mira | <title>`; commands and service names stay unchanged.

- [ ] **Step 1: Update the failing test expectations**

Apply these exact test changes:

```ts
// test/app-lifecycle.test.tsx
if (title === "Mira") started()
if (title === "Mira | Demo session") initialTitle()
if (title === "Mira | Renamed session") renamedTitle()
if (title === "Mira | Generated title") generatedTitle.resolve()
const generated = titles.lastIndexOf("Mira | Generated title")
expect(titles.slice(generated + 1)).not.toContain("Mira")

// test/component/dialog-update.test.tsx
frame.includes("Updating Mira") &&
frame.includes("Installing Mira 2.0.0") &&

// test/feature-plugins/sidebar-footer.test.tsx
expect(frame).toContain("Mira includes free models")

// test/mini/blocker.responsive.test.tsx
expect(app.captureCharFrame()).toContain("Tell Mira what to do differently")

// test/stats.view.test.tsx
.find((line) => line.includes("mira / stats"))
await setup.waitForFrame((frame) => frame.includes("commands") && !frame.includes("mira / stats"))
```

- [ ] **Step 2: Run the tests to verify they fail**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/app-lifecycle.test.tsx test/component/dialog-update.test.tsx test/feature-plugins/sidebar-footer.test.tsx test/mini/blocker.responsive.test.tsx test/stats.view.test.tsx
```

Expected: FAIL on the old `OpenCode` / `OC |` / `opencode / stats` strings.

- [ ] **Step 3: Replace the visible strings**

Apply these replacements exactly. Do not touch `OpenCode Console`, `OpenCode Go`, the provider label `OpenCode`, `opencode` commands, config paths, or comments.

Terminal title prefixes:

- `src/app.tsx:674`: replace the prefix `OC | ` with `Mira | `.
- `src/app.tsx:679`: replace the prefix `OC | ` with `Mira | `.
- `src/mini/runtime.lifecycle.ts:181`: replace the prefix `OC | ` with `Mira | `.

The rest:

| File | Old text | New text |
| --- | --- | --- |
| `src/app.tsx:663,670` | `"OpenCode"` | `"Mira"` |
| `src/app.tsx:1107` | `Update OpenCode` | `Update Mira` |
| `src/attention.ts:35` | `"OpenCode"` | `"Mira"` |
| `src/mini/runtime.lifecycle.ts:180` | `"OpenCode"` | `"Mira"` |
| `src/config/index.tsx:256` | `after OpenCode updates` | `after Mira updates` |
| `src/component/dialog-update.tsx:88` | `Updating OpenCode` | `Updating Mira` |
| `src/component/dialog-update.tsx:113` | `restart OpenCode.` | `restart Mira.` |
| `src/component/dialog-update.tsx:118` | `Installing OpenCode` | `Installing Mira` |
| `src/component/dialog-update.tsx:123` | `Restart closes OpenCode,` | `Restart closes Mira,` |
| `src/component/dialog-update.tsx:127` | `OpenCode is already up to date.` | `Mira is already up to date.` |
| `src/component/error-component.tsx:120` | `OpenCode crashed` | `Mira crashed` |
| `src/component/error-component.tsx:213` | `OpenCode {app.version}` | `Mira {app.version}` |
| `src/component/error-component.tsx:232` | `OpenCode crash screen` | `Mira crash screen` |
| `src/component/error-component.tsx:241` | `The OpenCode TUI crashed` | `The Mira TUI crashed` |
| `src/component/terminal-pane.tsx:238` | `restart OpenCode` | `restart Mira` |
| `src/routes/session/permission.tsx:328` | `Tell OpenCode` | `Tell Mira` |
| `src/mini/footer.permission.tsx:114,326` | `Tell OpenCode` | `Tell Mira` |
| `src/mini/footer.prompt.tsx:532` | `close OpenCode` | `close Mira` |
| `src/feature-plugins/sidebar/footer.tsx:57` | `OpenCode includes free models` | `Mira includes free models` |
| `src/feature-plugins/system/stats.tsx:65` | `opencode / stats` | `mira / stats` |
| `src/feature-plugins/system/storybook/highlights.tsx:12` | `Ask OpenCode` | `Ask Mira` |

Leave `src/component/dialog-update.tsx:123`'s trailing `` run opencode `` unchanged, and leave `src/feature-plugins/system/storybook/highlights.tsx:20`'s `OpenCode web app` unchanged because the web app is outside this TUI-only scope. Leave `src/feature-plugins/system/stats.tsx:134`'s `opencode.ai` URL unchanged.

- [ ] **Step 4: Run the tests to verify they pass**

Run from `packages/tui`:

```bash
bun test --timeout 30000 test/app-lifecycle.test.tsx test/component/dialog-update.test.tsx test/feature-plugins/sidebar-footer.test.tsx test/mini/blocker.responsive.test.tsx test/stats.view.test.tsx
```

Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add packages/tui/src/app.tsx packages/tui/src/attention.ts packages/tui/src/config/index.tsx packages/tui/src/component/dialog-update.tsx packages/tui/src/component/error-component.tsx packages/tui/src/component/terminal-pane.tsx packages/tui/src/routes/session/permission.tsx packages/tui/src/mini/footer.prompt.tsx packages/tui/src/mini/footer.permission.tsx packages/tui/src/mini/runtime.lifecycle.ts packages/tui/src/feature-plugins/sidebar/footer.tsx packages/tui/src/feature-plugins/system/stats.tsx packages/tui/src/feature-plugins/system/storybook/highlights.tsx packages/tui/test/app-lifecycle.test.tsx packages/tui/test/component/dialog-update.test.tsx packages/tui/test/feature-plugins/sidebar-footer.test.tsx packages/tui/test/mini/blocker.responsive.test.tsx packages/tui/test/stats.view.test.tsx
git commit -m "feat(tui): rename visible branding to mira"
```

---

## Final Verification

- [ ] **Targeted tests**

From `packages/tui`:

```bash
bun test --timeout 30000 test/component/logo.test.tsx test/util/presentation.test.ts test/mini/splash.test.ts test/mini/footer.test.ts test/component/dialog-update.test.tsx test/feature-plugins/sidebar-footer.test.tsx test/mini/blocker.responsive.test.tsx test/stats.view.test.tsx test/app-lifecycle.test.tsx
```

Expected: PASS.

- [ ] **Full TUI suite**

From `packages/tui`:

```bash
bun test --timeout 30000
```

Expected: PASS. It runs about 170 files and takes a few minutes.

- [ ] **Type check**

From `packages/tui`:

```bash
bun typecheck
```

Expected: exit 0.

- [ ] **Repository check**

From the repository root:

```bash
bun run check
```

Expected: exit 0. If lint reports an unrelated pre-existing issue, record it and fix only diagnostics caused by this change.

- [ ] **Manual visual check**

From the repository root:

```bash
bun run dev:live
```

If `sh` is unavailable on Windows, use `bun run dev` instead.

Check:

1. Home at 100x30: the 9-row Braille art is centered.
2. Resize to 68 columns: the art is replaced by bold `mira`.
3. Resize to 19 rows: the art is replaced by `mira`; at 20 rows the art returns; at 11 rows it disappears.
4. Exit the TUI: the epilogue starts with the dim Braille art, followed by the Session/Continue rows and the unchanged `opencode -s ...` command.
5. Run `bun run dev mini` from the repository root (the command name remains `opencode mini`): the entry label says `▪ mira mini`; mono mode shows `[M] mira mini`; the exit splash draws the M mark and still prints `opencode mini -s ...`.
6. Terminal title: `Mira` on home, `Mira | <session title>` on a titled session.
