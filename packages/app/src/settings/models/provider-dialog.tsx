import { Button } from "@opencode/ui/button"
import { Dialog, DialogBody, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Loader } from "@opencode/ui/loader"
import { TextInput } from "@opencode/ui/text-input"
import { createMemo, createSignal, For, onCleanup, Show, untrack, type Component } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { formatServerError } from "@/runtime/server/errors"
import { createExtensionLoad } from "@/settings/extension-load"
import { showToast } from "@/shell/notifications/toast"
import { ProviderModelIcon } from "@/providers/models/provider-group"
import type { ConfigModels } from "./config-models"
import { useModelTests } from "./model-test"
import {
  createConfigEditState,
  transitionConfigEdit,
  type ConfigEditEffect,
  type ConfigEditEvent,
} from "./provider-config-machine"
import { ModelTestIndicator } from "./test-indicator"
import "@/settings/settings.css"
import "@/shell/search-list.css"

type Provider = { id: string; name: string; canonical?: string }

/**
 * A provider's live model list, as its own API reports it. The list is the provider's, not the catalog's: a model here
 * can be added to the global config, or removed from it, and each model can be tested with a real minimal request.
 */
export const DialogProviderModels: Component<{ provider: Provider; config: ConfigModels }> = (props) => {
  const language = useLanguage()
  const sdk = useServerSDK()
  const tests = useModelTests()

  const [store, setStore] = createStore<{ filter: string }>({ filter: "" })

  const live = createExtensionLoad({
    key: () => props.provider.id,
    task: async (providerID, signal) => {
      const result = await sdk.api.experimental.provider.models({ providerID }, { signal })
      return result.data
    },
  })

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
          props.config.reload()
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

  const ready = () => live.view().status === "ready" && props.config.status() === "ready"
  const failed = () => live.view().status === "error" || props.config.status() === "error"

  const models = createMemo(() => {
    const view = live.view()
    if (view.status !== "ready") return []
    const query = store.filter.trim().toLowerCase()
    if (!query) return view.value
    return view.value.filter((model) => `${model.id} ${model.name ?? ""}`.toLowerCase().includes(query))
  })

  const writing = () => edit().status === "writing"

  function remove(modelID: string) {
    dispatch({ type: "edit.requested", edit: { providerID: props.provider.id, modelID, add: false } })
  }

  function add(modelID: string) {
    dispatch({ type: "edit.requested", edit: { providerID: props.provider.id, modelID, add: true } })
  }

  return (
    <Dialog size="large" variant="settings" class="provider-models-dialog search-dialog">
      <DialogHeader hideClose={true} closeLabel={language.t("common.close")}>
        <DialogTitleGroup
          title={
            <span class="provider-models-dialog-title">
              <ProviderModelIcon provider={props.provider} class="shrink-0" />
              <bdi>{props.provider.name}</bdi>
            </span>
          }
          description={language.t("dialog.providerModels.description")}
        />
      </DialogHeader>
      <DialogBody class="flex min-h-0 flex-1 flex-col">
        <div class="provider-models-search search-dialog-search">
          <TextInput
            type="search"
            appearance="base"
            class="!h-8 !w-full self-stretch"
            leadingIcon={<Icon name="magnifying-glass" />}
            value={store.filter}
            onInput={(event) => setStore("filter", event.currentTarget.value)}
            placeholder={language.t("dialog.providerModels.search.placeholder")}
            spellcheck={false}
            autocorrect="off"
            autocomplete="off"
            autocapitalize="off"
            autofocus
            aria-label={language.t("dialog.providerModels.search.placeholder")}
            showClearButton={!!store.filter}
            clearIcon="close"
            clearLabel={language.t("common.clear")}
            onClearClick={() => setStore("filter", "")}
          />
        </div>
        <div class="search-list-scroll" data-scrollable>
          <Show
            when={ready()}
            fallback={
              <Show
                when={failed()}
                fallback={
                  <div class="provider-models-status" role="status">
                    <Loader />
                    <span>{language.t("dialog.providerModels.loading")}</span>
                  </div>
                }
              >
                <div class="provider-models-status" role="status">
                  <span>{live.view().status === "error" ? loadError() : configError()}</span>
                  <Button
                    variant="ghost-muted"
                    onClick={() => {
                      live.retry()
                      props.config.retry()
                    }}
                  >
                    {language.t("common.retry")}
                  </Button>
                </div>
              </Show>
            }
          >
            <Show
              when={models().length > 0}
              fallback={
                <div class="provider-models-status" role="status">
                  {store.filter
                    ? language.t("dialog.providerModels.search.empty")
                    : language.t("dialog.providerModels.empty")}
                </div>
              }
            >
              <div class="search-list-results provider-models-rows">
                <For each={models()}>
                  {(model) => {
                    const key = { providerID: props.provider.id, modelID: model.id }
                    const configured = () => props.config.models(props.provider.id).has(model.id)
                    const result = () => tests.result(key)
                    const failure = () => {
                      const value = result()
                      return value?.type === "failed" ? value.message : undefined
                    }

                    return (
                      <div
                        class="search-list-row provider-model-row"
                        data-outside-config={configured() ? undefined : ""}
                      >
                        <div class="search-list-row-text">
                          <span class="search-list-title search-list-title--regular">{model.name ?? model.id}</span>
                          <Show when={model.name && model.name !== model.id}>
                            <span class="search-list-detail">{model.id}</span>
                          </Show>
                          <ModelTestIndicator running={tests.running(key)} result={result()} />
                        </div>
                        <Show when={failure()}>
                          {(message) => (
                            <span class="provider-model-error" title={message()}>
                              {message()}
                            </span>
                          )}
                        </Show>
                        <div class="search-list-trailing provider-model-row-actions">
                          <IconButton
                            variant="ghost-muted"
                            size="small"
                            icon={<Icon name="flask" />}
                            aria-label={language.t("settings.models.test.model", { model: model.name ?? model.id })}
                            title={language.t("settings.models.test.model", { model: model.name ?? model.id })}
                            disabled={tests.running(key)}
                            onClick={() => tests.run([key])}
                          />
                          <Show
                            when={configured()}
                            fallback={
                              <IconButton
                                variant="ghost-muted"
                                size="small"
                                icon={<Icon name="plus" />}
                                aria-label={language.t("dialog.providerModels.add", { model: model.name ?? model.id })}
                                title={language.t("dialog.providerModels.add", { model: model.name ?? model.id })}
                                disabled={writing()}
                                onClick={() => add(model.id)}
                              />
                            }
                          >
                            <IconButton
                              variant="ghost-muted"
                              size="small"
                              icon={<Icon name="trash" />}
                              aria-label={language.t("dialog.providerModels.remove", { model: model.name ?? model.id })}
                              title={language.t("dialog.providerModels.remove", { model: model.name ?? model.id })}
                              disabled={writing()}
                              onClick={() => remove(model.id)}
                            />
                          </Show>
                        </div>
                      </div>
                    )
                  }}
                </For>
              </div>
            </Show>
          </Show>
        </div>
      </DialogBody>
    </Dialog>
  )

  function loadError() {
    const view = live.view()
    return view.status === "error"
      ? language.t("dialog.providerModels.loadFailed", { provider: props.provider.name })
      : ""
  }

  function configError() {
    return language.t("dialog.providerModels.configFailed")
  }
}
