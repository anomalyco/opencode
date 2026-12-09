import { isIntegrationNotFoundError } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { Checkbox } from "@opencode/ui/checkbox"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { RadioGroup, RadioItem } from "@opencode/ui/radio"
import { TextInput } from "@opencode/ui/text-input"
import { createMemo, createUniqueId, For, type JSX, onMount, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { formatServerError } from "@/runtime/server/errors"
import { showToast } from "@/shell/notifications/toast"
import {
  customProviderConfig,
  customProviderID,
  customProviderIssue,
  type CustomProviderApi,
  type CustomProviderModel,
  type savedCustomProviders,
} from "./custom-provider"

type SavedCustomProvider = ReturnType<typeof savedCustomProviders>[number]

const STEP_CLASS =
  "flex flex-col items-start gap-5 px-2 text-[13px] font-[440] leading-5 tracking-[-0.04px] text-v2-text-text-muted"

const LABEL_CLASS = "flex w-full flex-col gap-2 font-[530] leading-4 text-v2-text-text-base"

// The server registers the new provider's integration once its plugins see the config change, a moment after the
// config write returns, so storing the key waits for it.
const KEY_RETRY_DELAY = 100

const KEY_RETRY_ATTEMPTS = 50

type FormState = {
  name: string
  api: CustomProviderApi
  baseURL: string
  key: string
  /** Every model listed so far, fetched or typed in; `picked` holds the IDs that will be saved. */
  models: CustomProviderModel[]
  picked: string[]
  manual: string
  phase: "idle" | "fetching" | "saving"
  fetched: boolean
  error: string | undefined
  issue: ReturnType<typeof customProviderIssue>
}

/**
 * Adds a provider that speaks the OpenAI or Anthropic API, or edits one Settings added: its endpoint, API key and
 * the models its `/models` list offers. It writes the same `providers` entry a hand-edited config would.
 */
export function DialogCustomProvider(props: {
  directory: string | undefined
  /** Provider IDs already in use, so a new provider never takes over a catalog one. */
  taken: readonly string[]
  editing?: SavedCustomProvider
}) {
  const dialog = useDialog()
  const language = useLanguage()
  const serverSdk = useServerSDK()
  const location = () => (props.directory ? { directory: props.directory } : undefined)
  const errorID = createUniqueId()

  const [store, setStore] = createStore<FormState>({
    name: props.editing?.name ?? "",
    api: props.editing?.api ?? "openai",
    baseURL: props.editing?.baseURL ?? "",
    key: "",
    models: [...(props.editing?.models ?? [])],
    picked: (props.editing?.models ?? []).map((model) => model.id),
    manual: "",
    phase: "idle",
    fetched: false,
    error: undefined,
    issue: undefined,
  })

  const busy = () => store.phase !== "idle"
  const allPicked = createMemo(() => store.models.length > 0 && store.picked.length === store.models.length)

  let nameRef: HTMLInputElement | undefined
  onMount(() => nameRef?.focus({ preventScroll: true }))

  // An edited provider's key stays hidden, so fetching with the field left empty uses the active stored key.
  const storedOrTypedKey = () => {
    const typed = store.key.trim()
    const editing = props.editing

    if (typed || !editing) return Promise.resolve(typed || undefined)

    return serverSdk.api.credential
      .list()
      .then((credentials) =>
        credentials.find((item) => item.integrationID === editing.id && item.active && item.value.type === "key"),
      )
      .then((credential) => (credential?.value.type === "key" ? credential.value.key : undefined))
  }

  const fetchModels = () => {
    if (busy()) return

    if (customProviderIssue({ name: "-", baseURL: store.baseURL, models: ["-"] }) === "baseURL") {
      setStore({ issue: "baseURL", error: undefined })

      return
    }

    setStore({ phase: "fetching", error: undefined, issue: undefined })
    void storedOrTypedKey()
      .then((key) =>
        serverSdk.api.experimental.provider.discover({ api: store.api, baseURL: store.baseURL.trim(), key }),
      )
      .then((found) => {
        // Models picked before keep their place; newly listed ones start picked only on a first fetch.
        const known = new Set(store.models.map((model) => model.id))
        const added = found.filter((model) => !known.has(model.id))
        setStore({
          phase: "idle",
          fetched: true,
          models: [...store.models, ...added],
          picked: store.fetched || store.picked.length > 0 ? store.picked : found.map((model) => model.id),
        })
      })
      .catch((error) =>
        setStore({ phase: "idle", error: formatServerError(error, language.t), fetched: store.fetched }),
      )
  }

  const toggle = (id: string, checked: boolean) =>
    setStore("picked", (picked) => (checked ? [...picked, id] : picked.filter((item) => item !== id)))

  const addManual = () => {
    const id = store.manual.trim()

    if (!id) return
    setStore({
      manual: "",
      issue: undefined,
      models: store.models.some((model) => model.id === id) ? store.models : [...store.models, { id }],
      picked: store.picked.includes(id) ? store.picked : [...store.picked, id],
    })
  }

  const storeKey = (integrationID: string, key: string, attempts: number): Promise<void> =>
    serverSdk.api.integration.connect
      .key({ integrationID, location: location(), key })
      .catch((error) =>
        attempts > 1 && isIntegrationNotFoundError(error)
          ? new Promise((resolve) => setTimeout(resolve, KEY_RETRY_DELAY)).then(() =>
              storeKey(integrationID, key, attempts - 1),
            )
          : Promise.reject(error),
      )

  const save = (event: SubmitEvent) => {
    event.preventDefault()

    if (busy()) return
    const issue = customProviderIssue({ name: store.name, baseURL: store.baseURL, models: store.picked })

    if (issue) {
      setStore({ issue, error: undefined })

      return
    }

    const id = props.editing?.id ?? customProviderID(store.name, props.taken)
    const key = store.key.trim()
    setStore({ phase: "saving", error: undefined, issue: undefined })
    void serverSdk.api.experimental.config
      .update({
        providers: {
          [id]: customProviderConfig({
            name: store.name,
            api: store.api,
            baseURL: store.baseURL,
            models: store.models.filter((model) => store.picked.includes(model.id)),
          }),
        },
      })
      .then(() => (key ? storeKey(id, key, KEY_RETRY_ATTEMPTS) : undefined))
      .then(() => {
        showToast({
          variant: "success",
          icon: "circle-check",
          title: language.t(
            props.editing ? "settings.providers.custom.toast.updated" : "settings.providers.custom.toast.added",
            { provider: store.name.trim() },
          ),
          description: language.t("settings.providers.custom.toast.description", { id }),
        })
        dialog.close()
      })
      .catch((error) => setStore({ phase: "idle", error: formatServerError(error, language.t) }))
  }

  const issueText = () => {
    if (store.issue === "name") return language.t("settings.providers.custom.error.name")

    if (store.issue === "baseURL") return language.t("settings.providers.custom.error.baseURL")

    if (store.issue === "models") return language.t("settings.providers.custom.error.models")

    return store.error
  }

  const Field = (input: { label: string; hint?: string; children: JSX.Element }) => (
    <label class={LABEL_CLASS}>
      {input.label}
      {input.children}
      <Show when={input.hint}>
        <span class="text-11-regular font-[440] text-v2-text-text-muted">{input.hint}</span>
      </Show>
    </label>
  )

  return (
    <Dialog size="tall" fit>
      <DialogHeader>
        <DialogTitleGroup
          title={language.t(
            props.editing ? "settings.providers.custom.editTitle" : "settings.providers.custom.addTitle",
          )}
          description={language.t("settings.providers.custom.dialogDescription")}
        />
      </DialogHeader>
      <form class="contents" onSubmit={save} data-component="custom-provider-form">
        <DialogBody>
          <div class={STEP_CLASS}>
            <Field label={language.t("settings.providers.custom.name")}>
              <TextInput
                ref={(el) => (nameRef = el)}
                class="!w-full"
                appearance="large"
                name="name"
                placeholder={language.t("settings.providers.custom.namePlaceholder")}
                value={store.name}
                readOnly={busy()}
                invalid={store.issue === "name"}
                autocomplete="off"
                onInput={(event) => setStore({ name: event.currentTarget.value, issue: undefined })}
              />
            </Field>

            <RadioGroup
              label={language.t("settings.providers.custom.api")}
              value={store.api}
              disabled={busy()}
              onChange={(value) => setStore({ api: value === "anthropic" ? "anthropic" : "openai" })}
            >
              <RadioItem value="openai" label={language.t("settings.providers.custom.api.openai")} />
              <RadioItem value="anthropic" label={language.t("settings.providers.custom.api.anthropic")} />
            </RadioGroup>

            <Field
              label={language.t("settings.providers.custom.baseURL")}
              hint={language.t("settings.providers.custom.baseURLHint")}
            >
              <TextInput
                class="!w-full"
                appearance="large"
                name="baseURL"
                inputmode="url"
                placeholder="https://api.example.com/v1"
                value={store.baseURL}
                readOnly={busy()}
                invalid={store.issue === "baseURL"}
                autocomplete="off"
                spellcheck={false}
                onInput={(event) => setStore({ baseURL: event.currentTarget.value, issue: undefined })}
              />
            </Field>

            <Field
              label={language.t("settings.providers.custom.apiKey")}
              hint={language.t(
                props.editing ? "settings.providers.custom.apiKeyKeepHint" : "settings.providers.custom.apiKeyHint",
              )}
            >
              <TextInput
                class="!w-full"
                appearance="large"
                type="password"
                name="apiKey"
                data-input="provider-api-key"
                placeholder={language.t("provider.connect.apiKey.placeholder")}
                value={store.key}
                readOnly={busy()}
                autocomplete="off"
                spellcheck={false}
                onInput={(event) => setStore({ key: event.currentTarget.value })}
              />
            </Field>

            <div class="flex w-full flex-col gap-3" role="group" aria-labelledby={`${errorID}-models`}>
              <div class="flex w-full items-center justify-between gap-2">
                <span id={`${errorID}-models`} class="font-[530] leading-4 text-v2-text-text-base">
                  {language.t("settings.providers.custom.models")}
                </span>
                <div class="flex items-center gap-1">
                  <Show when={store.models.length > 1}>
                    <Button
                      type="button"
                      size="small"
                      variant="ghost-muted"
                      disabled={busy()}
                      onClick={() => setStore("picked", allPicked() ? [] : store.models.map((model) => model.id))}
                    >
                      {language.t(
                        allPicked() ? "settings.providers.custom.selectNone" : "settings.providers.custom.selectAll",
                      )}
                    </Button>
                  </Show>
                  <Button
                    type="button"
                    size="small"
                    variant="neutral"
                    icon="outline-rotate-clockwise"
                    data-action="custom-provider-fetch-models"
                    disabled={busy()}
                    aria-busy={store.phase === "fetching"}
                    onClick={fetchModels}
                  >
                    {language.t(
                      store.phase === "fetching"
                        ? "settings.providers.custom.fetching"
                        : "settings.providers.custom.fetch",
                    )}
                  </Button>
                </div>
              </div>

              <Show
                when={store.models.length > 0}
                fallback={<p>{language.t("settings.providers.custom.modelsEmpty")}</p>}
              >
                <div class="flex w-full flex-col gap-2" data-component="custom-provider-models">
                  <For each={store.models}>
                    {(model) => (
                      <Checkbox
                        checked={store.picked.includes(model.id)}
                        disabled={busy()}
                        description={model.name && model.name !== model.id ? model.id : undefined}
                        onChange={(checked: boolean) => toggle(model.id, checked)}
                      >
                        {model.name ?? model.id}
                      </Checkbox>
                    )}
                  </For>
                </div>
              </Show>

              <div class="flex w-full items-center gap-2">
                <TextInput
                  class="!w-full"
                  appearance="base"
                  name="manualModel"
                  placeholder={language.t("settings.providers.custom.manualPlaceholder")}
                  aria-label={language.t("settings.providers.custom.manualPlaceholder")}
                  value={store.manual}
                  readOnly={busy()}
                  autocomplete="off"
                  spellcheck={false}
                  onInput={(event) => setStore({ manual: event.currentTarget.value })}
                  onKeyDown={(event) => {
                    if (event.key !== "Enter") return
                    event.preventDefault()
                    addManual()
                  }}
                />
                <Button
                  type="button"
                  size="normal"
                  variant="ghost-muted"
                  icon="plus"
                  disabled={busy()}
                  onClick={addManual}
                >
                  {language.t("settings.providers.custom.addModel")}
                </Button>
              </div>
            </div>

            <Show when={issueText()}>
              {(text) => (
                <div id={errorID} role="alert" class="text-xs text-v2-state-fg-danger [overflow-wrap:anywhere]">
                  {text()}
                </div>
              )}
            </Show>
          </div>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost" disabled={store.phase === "saving"} onClick={() => dialog.close()}>
            {language.t("common.cancel")}
          </Button>
          <Button
            type="submit"
            variant="submit"
            data-action="custom-provider-save"
            disabled={busy()}
            aria-busy={store.phase === "saving"}
          >
            {language.t("common.save")}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  )
}
