/** @jsxImportSource @opentui/solid */
// P-COMP fixtures for the settings and experiments dialogs (packages/tui/src/component/dialog-config.tsx,
// dialog-experiments.tsx): crates/tui/tests/all/settings.rs. The harness has no config service, so a changed value is
// shown by starting from a config that already holds it.
import { DialogConfig } from "../../../tui/src/component/dialog-config"
import { DialogExperiments, experiments as registry } from "../../../tui/src/component/dialog-experiments"
import { renderComponent } from "../lib/component"

const settings = { width: 80, height: 30, dialog: () => <DialogConfig />, ready: (f: string) => f.includes("esc") && f.includes("Scroll") }

await renderComponent({ ...settings, fixture: "E.18a/settings" })
await renderComponent({
  ...settings,
  fixture: "E.18a/settings-down",
  act: (setup) => {
    // Two moves: from the third on, the Rust select scrolls one step earlier than TS (U.3 follow-up).
    setup.mockInput.pressArrow("down")
    setup.mockInput.pressArrow("down")
  },
})
await renderComponent({
  ...settings,
  fixture: "E.18a/settings-filter",
  act: (setup) => setup.mockInput.typeText("scroll"),
})
await renderComponent({
  ...settings,
  fixture: "E.18a/settings-config",
  config: { animations: true, session: { sidebar: "hide" }, scroll: { speed: 2.5 }, leader: { timeout: 2250 } },
  act: (setup) => setup.mockInput.typeText("speed"),
})
// The `rich_media` flag turns both image previews on unless the config sets them.
await renderComponent({
  ...settings,
  fixture: "E.18a/settings-rich-media",
  config: { experimental: { rich_media: true } },
  // Ready unfiltered, then filtered.
  ready: (f: string) => f.includes("esc") && (f.includes("Scroll") || f.includes("Image previews")),
  act: (setup) => setup.mockInput.typeText("images"),
})

// The Rust client graduated `new-designs` (parity/deviations/X02-new-designs-graduated.md) and `compaction_fold`
// (X05-compaction-fold-graduated.md): its registry drops the entries, as packages/tui/AGENTS.md describes graduating.
// The dialog is recorded with the same registry.
const graduated = ["new-designs", "compaction_fold"]
registry.splice(0, registry.length, ...registry.filter((experiment) => !graduated.includes(experiment.id)))
// It also lists `quiet-transcript`, which only the Rust client has (parity/deviations/X06-quiet-transcript.md).
registry.splice(registry.findIndex((experiment) => experiment.id === "session-find") + 1, 0, {
  id: "quiet-transcript",
  title: "Quiet transcript",
  description: "Prose-first Low view, shifted Medium/High levels, and <leader>d to expand work",
})
const experiments = {
  width: 80,
  height: 24,
  dialog: () => <DialogExperiments />,
  ready: (f: string) => f.includes("Experiments"),
}
await renderComponent({ ...experiments, fixture: "E.18a/experiments" })
await renderComponent({
  ...experiments,
  fixture: "E.18a/experiments-on",
  config: { experimental: { "client-mcp": true } },
  act: (setup) => setup.mockInput.pressArrow("down"),
})
// A flag's entry shows the flag's resolved value, which `all_flags` turns on.
await renderComponent({ ...experiments, fixture: "E.18a/experiments-flag", config: { experimental: { all_flags: true } } })
