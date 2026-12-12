import { createSignal, onCleanup, untrack } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { formatServerError } from "@/runtime/server/errors"
import { showToast } from "@/shell/notifications/toast"
import type { ConfigModels } from "./config-models"
import {
  createConfigEditState,
  transitionConfigEdit,
  type ConfigEditEffect,
  type ConfigEditEvent,
} from "./provider-config-machine"

/**
 * The single-flight writer for a provider's configured models. The page and the provider dialog share one instance, so a
 * removal started in a model row and an add started in the dialog cannot overwrite each other in the shared document.
 */
export function useConfigEdit(config: ConfigModels) {
  const sdk = useServerSDK()
  const language = useLanguage()
  const [edit, setEdit] = createSignal(createConfigEditState())

  const dispatch = (event: ConfigEditEvent) => {
    const previous = untrack(edit)
    const result = transitionConfigEdit(previous, event)
    if (result.state !== previous) setEdit(result.state)
    result.effects.forEach(run)
  }

  const run = (effect: ConfigEditEffect) => {
    const model = effect.edit
    void sdk.api.experimental.config
      .update({
        providers: {
          [model.providerID]: { models: { [model.modelID]: model.add ? {} : null } },
        },
      })
      .then(
        () => {
          dispatch({ type: "edit.settled", attempt: effect.attempt })
          config.reload()
        },
        (cause: unknown) => {
          dispatch({ type: "edit.settled", attempt: effect.attempt })
          showToast({
            title: language.t("dialog.providerModels.writeFailed"),
            description: formatServerError(cause, language.t),
          })
        },
      )
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  return {
    writing: () => edit().status === "writing",
    add: (providerID: string, modelID: string) =>
      dispatch({ type: "edit.requested", edit: { providerID, modelID, add: true } }),
    remove: (providerID: string, modelID: string) =>
      dispatch({ type: "edit.requested", edit: { providerID, modelID, add: false } }),
  }
}

export type ConfigEdit = ReturnType<typeof useConfigEdit>
