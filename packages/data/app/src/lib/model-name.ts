import { HY4_FLASH_SPLIT, statModel } from "@opencode/data-core/domain/model-normalization"

const glmFlashModel = "glm-5.3-flash"

// The stealth name a model was served under before its release, shown on its page as "Formerly …".
const formerNames = new Map([
  [glmFlashModel, "ox-alpha"],
  ["muse-ember-1.0", "crouton-alpha"],
])

const modelNameOverrides = new Map([
  [HY4_FLASH_SPLIT.from, "Hy4 flash"],
  [HY4_FLASH_SPLIT.to, "Hy4.1 flash"],
  [HY4_FLASH_SPLIT.to.replace(".", "-"), "Hy4.1 flash"],
])

export function modelNameOverride(model: string) {
  return modelNameOverrides.get(statModel(model, undefined))
}

// The public name of a model that has stats but no catalog entry, such as a stealth model.
export function publicModelName(model: string) {
  if (model === "unknown") return undefined
  if (model === glmFlashModel) return "GLM-5.3-Flash"
  return model
}

export function formerModelName(model: string) {
  return formerNames.get(statModel(model, undefined))
}
