import type { FormInfo, LocationRef } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Option, Schema } from "effect"
import { createMemo, onCleanup, onMount, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useData } from "@/runtime/server/current"
import { formatServerError } from "@/runtime/server/errors"
import { showToast } from "@/shell/notifications/toast"
import "./session-secret-dock.css"

const SecretFormMetadata = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  reason: Schema.optionalKey(Schema.String),
  destination: Schema.optionalKey(Schema.Struct({ label: Schema.String })),
})

const decodeMetadata = Schema.decodeUnknownOption(SecretFormMetadata)

export function SessionSecretDock(props: { request: FormInfo & { location?: LocationRef }; onSubmit: () => void }) {
  const language = useLanguage()
  const data = useData()

  const metadata = createMemo(() => Option.getOrUndefined(decodeMetadata(props.request.metadata)))
  const secretName = createMemo(() => metadata()?.name ?? "")
  const reason = createMemo(() => metadata()?.reason)
  const destination = createMemo(() => metadata()?.destination?.label)

  const [state, setState] = createStore<{
    value: string
    revealed: boolean
    busy: boolean
    error: string | undefined
  }>({
    value: "",
    revealed: false,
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
      setState("error", language.t("ui.secret.emptyError"))

      return
    }

    setState({ busy: true, error: undefined })

    // The value field is sensitive: the server hands it to the waiting tool and leaves it out of every event.
    void Promise.try(() =>
      data.session.form.reply(
        { sessionID: props.request.sessionID, formID: props.request.id, answer: { value: secretValue } },
        props.request.location,
      ),
    ).then(
      () => {
        setState({ busy: false, value: "" })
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

        <Show when={destination()}>
          {(label) => (
            <span data-slot="secret-dock-destination" title={label()}>
              {language.t("ui.secret.destination", { destination: label() })}
            </span>
          )}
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
            placeholder={language.t("ui.secret.placeholder")}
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
            aria-label={state.revealed ? language.t("ui.secret.hideValue") : language.t("ui.secret.showValue")}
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
