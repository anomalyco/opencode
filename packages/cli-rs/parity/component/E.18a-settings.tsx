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

// The Rust client graduated `new-designs` (parity/deviations/X02-new-designs-graduated.md): its registry drops the
// entry, as packages/tui/AGENTS.md describes graduating. The dialog is recorded with the same registry.
registry.splice(
  registry.findIndex((experiment) => experiment.id === "new-designs"),
  1,
)
// The Rust-only model picker experiment (parity/deviations/E16-model-picker.md).
registry.push({
  id: "model-picker",
  title: "Model picker",
  description: "Try the model picker changes in progress, such as search by model ID and provider/model",
})
registry.push({
  id: "model-picker-collapse",
  title: "Model picker: older versions",
  description: "Collapse older model versions in the model picker; needs Model picker on too",
})
// The TS TUI has no automations UI; the Rust client adds the experiment (parity/deviations/X03-automations-dialog.md).
registry.push({
  id: "automations",
  title: "Automations",
  description: "List the server's automations with /automations",
})
// `quiet-chrome` is the Rust client's own (parity/deviations/Q01-quiet-chrome.md); the dialog lists it last.
registry.push(
  { id: "quiet-chrome", title: "Quiet chrome", description: "Show less around the prompt" },
  {
    id: "drawer-slide",
    title: "Sliding drawers",
    description: "Slide floating side panels in from their edge (with Quiet chrome)",
  },
)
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
