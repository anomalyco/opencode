import type { ModelInfo } from "@opencode/client"
import type { WidthMethod } from "@opentui/core"
import { countBy } from "remeda"
import { typedMentions } from "./mention"

export type ModelTag = {
  /** What follows `@` in the prompt, such as `fable5.1-xhigh`. */
  name: string
  /** The value the subagent tool takes as its `model`, such as `cli-proxy/claude-fable-5-1#xhigh`. */
  ref: string
  providerID: string
  modelID: string
}

/** Every selectable model and each of its variants, keyed by lowercase tag name. */
export type ModelTags = ReadonlyMap<string, ModelTag>

export function modelTags(
  models: ReadonlyArray<
    Pick<ModelInfo, "id" | "providerID" | "name" | "status"> & { variants: ReadonlyArray<{ id: string }> }
  >,
): ModelTags {
  const entries = models
    .filter((model) => model.status !== "deprecated")
    .flatMap((model) =>
      [undefined, ...model.variants.map((variant) => variant.id)].map((variant) => {
        const name = tagName(variant === undefined ? model.name : `${model.name} ${variant}`)
        const ref = `${model.providerID}/${model.id}${variant === undefined ? "" : `#${variant}`}`
        // Shortest first; the ref is unique, so a model that shares its name with another still gets a tag.
        const names = [...new Set([name, `${model.providerID}/${name}`, ref])]
        return { names, ref, providerID: model.providerID, modelID: model.id }
      }),
    )
  const uses = countBy(
    entries.flatMap((entry) => entry.names),
    (name) => name,
  )
  return new Map(
    entries.map(({ names, ...model }) => {
      const name = names.find((name) => uses[name] === 1) ?? model.ref
      return [name.toLowerCase(), { ...model, name }]
    }),
  )
}

/**
 * The model tags in `text` with the text each one is sent as. The main model reads that text and passes the ref to the
 * subagent tool; less explicit wording made it answer a bare `@tag do this` itself. The sent text is not itself a tag, so
 * a message put back in the composer is not expanded again. Ranges are in cells.
 */
export function modelTagRanges(text: string, tags: ModelTags, widthMethod: WidthMethod) {
  return typedMentions(text, (name) => tags.has(name.toLowerCase()), widthMethod).flatMap(({ name, mention }) => {
    const tag = tags.get(name.toLowerCase())
    return tag ? [{ start: mention.start, end: mention.end, text: `@subagent(model: ${tag.ref})` }] : []
  })
}

// "Fable 5.1 xhigh" becomes "fable5.1-xhigh", and "GPT-6 Astra" becomes "gpt-6-astra".
function tagName(value: string) {
  return value
    .toLowerCase()
    .replace(/(\p{L})\s+(?=\d)/gu, "$1")
    .replace(/[^\p{L}\p{N}._-]+/gu, "-")
    .replace(/^-+|-+$/g, "")
}
