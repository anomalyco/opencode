import type { EnvSecretScope, ExperimentalSecretSetInput, FormInfo, LocationRef } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { Option, Schema } from "effect"
import { createMemo, onCleanup, onMount, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { useData } from "@/runtime/server/current"
import { formatServerError } from "@/runtime/server/errors"
import { showToast } from "@/shell/notifications/toast"
import "@/secrets/inline-secret.css"

const SecretFormMetadata = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  reason: Schema.optionalKey(Schema.String),
  projectID: Schema.optionalKey(Schema.String),
  defaultScope: Schema.optionalKey(Schema.Literals(["global", "project"])),
})

const decodeMetadata = Schema.decodeUnknownOption(SecretFormMetadata)

export function SessionSecretDock(props: {
  request: FormInfo & { location?: LocationRef }
  onSubmit: () => void
}) {
  const language = useLanguage()
  const sdk = useServerSDK()
  const data = useData()

  const metadata = createMemo(() => Option.getOrUndefined(decodeMetadata(props.request.metadata)))
  const secretName = createMemo(() => metadata()?.name ?? "")
  const reason = createMemo(() => metadata()?.reason)
  const projectID = createMemo(() => metadata()?.projectID)

  const defaultScope = createMemo<EnvSecretScope>(() => {
    const raw = metadata()?.defaultScope

    if (raw === "global") return "global"

    return projectID() ? "project" : "global"
  })

  const [state, setState] = createStore<{
    value: string
    revealed: boolean
    scope: EnvSecretScope
    busy: boolean
    error: string | undefined
  }>({
    value: "",
    revealed: false,
    scope: defaultScope(),
    busy: false,
    error: undefined,
  })

  let inputRef: HTMLInputElement | undefined

  onMount(() => {
    queueMicrotask(() => inputRef?.focus({ preventScroll: true }))
  })

  onCleanup(() => {
    setState("value", "")
  })

  const save = () => {
    if (state.busy) return
    const name = secretName()
    const secretValue = state.value

    if (!name || !secretValue) {
      setState("error", language.t("settings.secrets.error.emptyValue"))

      return
    }

    const project = projectID()
    const chosenScope: EnvSecretScope = project ? state.scope : "global"

    setState({ busy: true, error: undefined })

    const payload: ExperimentalSecretSetInput =
      chosenScope === "project" && project
        ? { name, value: secretValue, scope: chosenScope, projectID: project }
        : { name, value: secretValue, scope: "global" }

    // Write directly to the write-only secret API so the value never enters Form.reply or SSE events.
    void Promise.try(() => sdk.api.experimental.secret.set(payload))
      .then(() => {
        setState("value", "")

        return data.session.form.reply(
          {
            sessionID: props.request.sessionID,
            formID: props.request.id,
            answer: { status: "saved", scope: chosenScope },
          },
          props.request.location,
        )
      })
      .then(
        () => {
          setState("busy", false)
          showToast({
            variant: "success",
            title: language.t("settings.secrets.toast.saved", { name }),
          })
          props.onSubmit()
        },
        (cause) => {
          setState({ busy: false, error: formatServerError(cause, language.t) })
        },
      )
  }

  const dismiss = () => {
    if (state.busy) return
    setState({ busy: true, value: "", error: undefined })

    void Promise.try(() =>
      data.session.form.cancel(
        {
          sessionID: props.request.sessionID,
          formID: props.request.id,
        },
        props.request.location,
      ),
    ).then(
      () => {
        setState("busy", false)
        props.onSubmit()
      },
      (cause) => {
        setState("busy", false)
        showToast({
          variant: "error",
          title: language.t("common.requestFailed"),
          description: formatServerError(cause, language.t),
        })
      },
    )
  }

  const toggleScope = () => {
    if (!projectID() || state.busy) return
    setState("scope", (current) => (current === "project" ? "global" : "project"))
  }

  return (
    <div
      data-component="session-secret-dock"
      data-secret-dock="true"
      onKeyDown={(event) => {
        if (event.defaultPrevented || event.key !== "Escape") return
        event.preventDefault()
        event.stopPropagation()
        dismiss()
      }}
    >
      <div data-slot="secret-dock-header">
        <div data-slot="secret-dock-title">
          <span data-slot="inline-secret-icon">
            <Icon name="lock" size="small" />
          </span>
          <span data-slot="secret-dock-name">{secretName()}</span>
          <Show when={reason()}>
            {(text) => (
              <span data-slot="secret-dock-reason" title={text()}>
                {text()}
              </span>
            )}
          </Show>
        </div>

        <Show when={projectID()}>
          <Tooltip
            placement="top"
            value={
              state.scope === "project"
                ? language.t("settings.secrets.scope.projectDescription")
                : language.t("settings.secrets.scope.globalDescription")
            }
          >
            <button type="button" data-slot="inline-secret-scope" disabled={state.busy} onClick={toggleScope}>
              {state.scope === "project"
                ? language.t("settings.secrets.scope.project")
                : language.t("settings.secrets.scope.global")}
            </button>
          </Tooltip>
        </Show>
      </div>

      <div data-slot="secret-dock-input-row">
        <div data-slot="secret-dock-input-box">
          <input
            ref={inputRef}
            data-slot="inline-secret-value"
            type={state.revealed ? "text" : "password"}
            autocomplete="off"
            spellcheck={false}
            placeholder={language.t("settings.secrets.field.value.placeholder")}
            aria-label={secretName()}
            aria-invalid={state.error ? true : undefined}
            value={state.value}
            disabled={state.busy}
            onInput={(event) => {
              setState({ value: event.currentTarget.value, error: undefined })
            }}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.isComposing) return
              event.preventDefault()
              event.stopPropagation()
              save()
            }}
          />
          <button
            type="button"
            data-slot="inline-secret-eye"
            aria-label={
              state.revealed
                ? language.t("settings.secrets.action.hideValue")
                : language.t("settings.secrets.action.showValue")
            }
            onClick={() => setState("revealed", (prev) => !prev)}
          >
            <Icon name={state.revealed ? "outline-eye-slash" : "eye"} size="small" />
          </button>
        </div>

        <Button variant="ghost" size="normal" disabled={state.busy} onClick={dismiss}>
          {language.t("ui.common.dismiss")}
        </Button>

        <Button variant="submit" size="normal" disabled={state.busy || !state.value} onClick={save}>
          {language.t("common.save")}
        </Button>
      </div>

      <Show when={state.error}>
        {(message) => (
          <div data-slot="inline-secret-error" role="alert">
            {message()}
          </div>
        )}
      </Show>
    </div>
  )
}
