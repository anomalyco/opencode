import { createStore } from "solid-js/store"
import { motionTuning } from "@opencode/ui/motion-tuning"

const group = "Experiments"

const subsection = "Attachment mentions"

const thumbnail = motionTuning.choice("composer.attachment-mentions.thumbnail", {
  label: "Thumbnail",
  group,
  subsection,
  description: "Image preview and size on attachment mentions in the composer",
  target: '[data-component="composer-editor"] [data-mention="attachment"]',
  experiment: true,
  value: "16",
  labels: { "16": "16px", "14": "14px", "12": "12px" },
})

const size = motionTuning.toggle("composer.attachment-mentions.size", {
  label: "Show size",
  group,
  subsection,
  value: true,
})

const replaceAt = motionTuning.toggle("composer.attachment-mentions.replace-at", {
  label: "Thumbnail replaces @",
  group,
  subsection,
  value: false,
})

const read = () => ({ thumbnail: Number(thumbnail()), size: size(), replaceAt: replaceAt() })

const [state, setState] = createStore(read())

motionTuning.subscribe(() => setState(read()))

/**
 * Experiment: how attachment mentions show their image preview (in px), whether they show the file's size, and whether
 * the preview stands in for the label's "@".
 */
export const attachmentMentionExperiment = state
