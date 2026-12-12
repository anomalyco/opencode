import { motionTuning } from "@opencode/ui/motion-tuning"
import { createSignal } from "solid-js"
import { createStore } from "solid-js/store"

export type MediaPlacement = "line" | "reply"

export type MediaDedupe = "tools" | "reply" | "off"

export type MediaStrip = "small" | "large" | "named"

export type MediaLimit = "2" | "3" | "4" | "6" | "all"

// Switched on in the app's settings, under Experimental. The knobs below tune it while it is on.
const [enabled, setEnabled] = createSignal(false)

const placement = motionTuning.choice<MediaPlacement>("media.placement", {
  label: "Placement",
  group: "Experiments",
  subsection: "Media",
  // The feature's description too, so its page says where it is switched on while the knobs are hidden.
  description: "Images, video and audio a reply names. Switched on in Settings > Experimental",
  when: enabled,
  value: "line",
  labels: { line: "Under its line", reply: "End of the reply" },
})

// Beside the reply's own placement: everything the turn named, once more, above its footer.
const turn = motionTuning.toggle("media.turn", {
  label: "Gallery at the end of the turn",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: true,
})

// The rest of a longer gallery waits behind a "+N" on its last tile.
const limit = motionTuning.choice<MediaLimit>("media.limit", {
  label: "Files shown",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: "4",
  labels: { "2": "2", "3": "3", "4": "4", "6": "6", all: "All" },
})

// A tool's thumbnail and the reply that names its file would show one file twice. Either keeps it: the tool call, where
// it shows first and never moves, or the reply. The turn's gallery then only gathers what is not already in view.
const dedupe = motionTuning.choice<MediaDedupe>("media.dedupe", {
  label: "A file shown twice",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: "tools",
  labels: { tools: "Stays with the tool call", reply: "Stays with the reply", off: "Shows twice" },
})

const strip = motionTuning.choice<MediaStrip>("media.strip", {
  label: "Tool call images",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: "small",
  labels: { small: "Small", large: "Large", named: "Large when a reply names them" },
})

// A path with no file is also tried under the project, since agents re-root and repeat folders.
const lookup = motionTuning.toggle("media.lookup", {
  label: "Look in the project",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: true,
})

const gap = motionTuning.number("media.gap", {
  label: "Gutter",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: 4,
  min: 0,
  max: 16,
  step: 1,
  unit: "px",
})

const loneHeight = motionTuning.number("media.loneHeight", {
  label: "Single file height",
  group: "Experiments",
  subsection: "Media",
  when: enabled,
  value: 360,
  min: 160,
  max: 640,
  step: 20,
  unit: "px",
})

const read = () => ({
  enabled: enabled(),
  placement: placement(),
  turn: turn(),
  limit: limit() === "all" ? Infinity : Number(limit()),
  dedupe: dedupe(),
  strip: strip(),
  lookup: lookup(),
  gap: gap(),
  loneHeight: loneHeight(),
})

const [state, setState] = createStore(read())

motionTuning.subscribe(() => setState(read()))

/** Turns the experiment on or off, from the setting that owns it. */
export function setMediaExperimentEnabled(value: boolean) {
  setEnabled(value)
  setState(read())
}

/**
 * Experiment: the media files a reply names in inline code show in the timeline, in the reply where `placement` says
 * and, with `turn`, in a gallery of the whole turn.
 */
export const mediaExperiment = state
