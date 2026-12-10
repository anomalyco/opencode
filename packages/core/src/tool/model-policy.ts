import type { Model } from "@opencode/schema/model"

const fullCodeModeSearchHidden = ["glob", "grep"] as const
const fullCodeModeHidden = ["webfetch"] as const

export interface ModelTools {
  readonly hidden: Set<string>
  readonly direct: Set<string>
}

export function modelTools(input: {
  readonly model?: Model.Info
  readonly websearch: boolean
  readonly fullCodeMode: boolean
  readonly codeModeSearch?: boolean
}): ModelTools {
  const hidden = new Set<string>()
  if (!input.websearch) hidden.add("websearch")
  // Code Mode programs search and fetch through shell and their `fetch` global, so these tools only add noise,
  // unless `codemode_search` opts into exposing `tools.grep` and `tools.glob` inside Code Mode.
  if (input.fullCodeMode) {
    for (const name of fullCodeModeHidden) hidden.add(name)
    if (!input.codeModeSearch) for (const name of fullCodeModeSearchHidden) hidden.add(name)
  }

  // GPT-5+ edits with patch; every other model edits with edit and write.
  if (input.model) {
    for (const name of usesPatch(input.model) ? ["edit", "write"] : ["patch"]) hidden.add(name)
  }

  return { hidden, direct: new Set<string>() }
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
