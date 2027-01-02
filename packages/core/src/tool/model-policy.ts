import { Model } from "../model.js"
import { Provider } from "../provider.js"

const fullCodeModeHidden = ["glob", "grep"] as const
// Built-ins that always register Code Mode metadata; requests without full Code Mode keep them direct.
const fullCodeModeDirect = ["edit", "patch", "read", "shell", "websearch", "write"]

export interface ModelTools {
  readonly hidden: Set<string>
  readonly direct: Set<string>
}

export function modelTools(input: {
  readonly model?: Model.Info
  readonly websearch: boolean
  readonly fullCodeMode: boolean
  /** A /btw side thread, the only place handoff works. */
  readonly side?: boolean
}): ModelTools {
  const hidden = new Set<string>()
  if (!input.side) hidden.add("handoff")
  if (!input.websearch) hidden.add("websearch")
  // Code Mode programs search through shell, so these tools only add noise.
  if (input.fullCodeMode) for (const name of fullCodeModeHidden) hidden.add(name)

  // GPT-5+ edits with patch; every other model edits with edit and write.
  if (input.model) {
    for (const name of usesPatch(input.model) ? ["edit", "write"] : ["patch"]) hidden.add(name)
    // OpenCode's free tier does not support stateless generate.text calls.
    if (input.model.providerID === Provider.ID.opencode && Model.isFree(input.model)) hidden.add("generate_text")
  }

  return { hidden, direct: new Set(input.fullCodeMode ? [] : fullCodeModeDirect) }
}

function usesPatch(model: Model.Info) {
  const id = model.id.toLowerCase()
  const modelID = model.modelID.toLowerCase()
  return (
    (id.includes("gpt-") || modelID.includes("gpt-")) &&
    !id.includes("oss") &&
    !modelID.includes("oss") &&
    !id.includes("gpt-4") &&
    !modelID.includes("gpt-4")
  )
}
