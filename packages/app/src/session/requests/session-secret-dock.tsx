import type { EnvSecretScope, ExperimentalSecretSetInput, FormInfo, LocationRef } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { Option, Schema } from "effect"
import { createMemo, createSignal, onCleanup, onMount, Show } from "solid-js"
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

  const [value, setValue] = createSignal("")
  const [revealed, setRevealed] = createSignal(false)
  const [scope, setScope] = createSignal<EnvSecretScope>(defaultScope())
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal<string | undefined>(undefined)

  let inputRef: HTMLInputElement | undefined

  onMount(() => {
    queueMicrotask(() => inputRef?.focus({ preventScroll: true }))
  })

  onCleanup(() => {
    setValue("")
  })

  const save = async () => {
    if (busy()) return
    const name = secretName()
    const secretValue = value()

    if (!name || !secretValue) {
      setError(language.t("settings.secrets.error.emptyValue"))

      return
    }

    const project = projectID()
    const chosenScope: EnvSecretScope = project ? scope() : "global"

    setBusy(true)
    setError(undefined)

    const payload: ExperimentalSecretSetInput =
      chosenScope === "project" && project
        ? { name, value: secretValue, scope: chosenScope, projectID: project }
        : { name, value: secretValue, scope: "global" }

    try {
      // Write directly to the write-only secret API so the value never enters Form.reply or SSE events.
      await sdk.api.experimental.secret.set(payload)
      setValue("")
      await data.session.form.reply(
        {
          sessionID: props.request.sessionID,
          formID: props.request.id,
          answer: { status: "saved", scope: chosenScope },
        },
        props.request.location,
      )
      showToast({
        variant: "success",
        title: language.t("settings.secrets.toast.saved", { name }),
      })
      props.onSubmit()
    } catch (cause) {
      setError(formatServerError(cause, language.t))
    } finally {
      setBusy(false)
    }
  }

  const dismiss = async () => {
    if (busy()) return
    setBusy(true)
    setValue("")

    try {
      await data.session.form.cancel(
        {
          sessionID: props.request.sessionID,
          formID: props.request.id,
        },
        props.request.location,
      )
      props.onSubmit()
    } catch (cause) {
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: formatServerError(cause, language.t),
      })
    } finally {
      setBusy(false)
    }
  }

  const toggleScope = () => {
    if (!projectID() || busy()) return
    setScope((current) => (current === "project" ? "global" : "project"))
  }

  return (
    <div
      data-component="session-secret-dock"
      data-secret-dock="true"
      onKeyDown={(event) => {
        if (event.defaultPrevented) return

        if (event.key === "Escape") {
          event.preventDefault()
          void dismiss()

          return
        }

        if (event.key === "Enter" && !event.shiftKey) {
          event.preventDefault()
          void save()
        }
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
              scope() === "project"
                ? language.t("settings.secrets.scope.projectDescription")
                : language.t("settings.secrets.scope.globalDescription")
            }
          >
            <button type="button" data-slot="inline-secret-scope" disabled={busy()} onClick={toggleScope}>
              {scope() === "project"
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
            type={revealed() ? "text" : "password"}
            autocomplete="off"
            spellcheck={false}
            placeholder={language.t("settings.secrets.field.value.placeholder")}
            aria-label={secretName()}
            value={value()}
            disabled={busy()}
            onInput={(event) => {
              setValue(event.currentTarget.value)
              setError(undefined)
            }}
          />
          <button
            type="button"
            data-slot="inline-secret-eye"
            aria-label={
              revealed()
                ? language.t("settings.secrets.action.hideValue")
                : language.t("settings.secrets.action.showValue")
            }
            onClick={() => setRevealed((prev) => !prev)}
          >
            <Icon name={revealed() ? "outline-eye-slash" : "eye"} size="small" />
          </button>
        </div>

        <Button variant="ghost" size="normal" disabled={busy()} onClick={() => void dismiss()}>
          {language.t("ui.common.dismiss")}
        </Button>

        <Button variant="submit" size="normal" disabled={busy() || !value()} onClick={() => void save()}>
          {language.t("common.save")}
        </Button>
      </div>

      <Show when={error()}>
        {(message) => <div data-slot="inline-secret-error">{message()}</div>}
      </Show>
    </div>
  )
}