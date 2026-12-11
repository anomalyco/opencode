import { Button } from "@opencode/ui/button"
import { useI18n } from "@opencode/ui/context/i18n"
import { Icon } from "@opencode/ui/icon"
import { Option, Schema } from "effect"
import { createMemo, onCleanup, onMount, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { useData } from "../context"
import type { ToolProps } from "./tool-renderer"
import "./secret.css"

const SecretInputSchema = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  reason: Schema.optionalKey(Schema.String),
  destination: Schema.optionalKey(
    Schema.Struct({ file: Schema.optionalKey(Schema.String), command: Schema.optionalKey(Schema.String) }),
  ),
})

const SecretMetaSchema = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  destination: Schema.optionalKey(Schema.String),
  cancelled: Schema.optionalKey(Schema.Boolean),
})

const decodeInput = Schema.decodeUnknownOption(SecretInputSchema)

const decodeMeta = Schema.decodeUnknownOption(SecretMetaSchema)

const focusedForms = new Set<string>()

export function isCancelledSecretError(metadata: ToolProps["metadata"], error?: string) {
  const parsed = Option.getOrUndefined(decodeMeta(metadata))

  if (parsed?.cancelled === true) return true

  return !!error && error.includes("nothing was saved")
}

export function SecretRequestTool(props: ToolProps & { id?: string }) {
  const data = useData()
  const i18n = useI18n()

  const parsedInput = createMemo(() => Option.getOrUndefined(decodeInput(props.input)))
  const parsedMeta = createMemo(() => Option.getOrUndefined(decodeMeta(props.metadata)))

  const secretName = createMemo(() => parsedMeta()?.name ?? parsedInput()?.name ?? "SECRET")
  const reason = createMemo(() => parsedInput()?.reason)

  const pending = createMemo(
    () => {
      if (props.status === "completed" || props.status === "error") return undefined

      return data.secretRequest?.pending({ callID: props.id, name: secretName() })
    },
    undefined,
    { equals: (a, b) => a?.formID === b?.formID && a?.name === b?.name && a?.destination === b?.destination },
  )

  const destination = createMemo(
    () => parsedMeta()?.destination ?? parsedInput()?.destination?.file ?? parsedInput()?.destination?.command,
  )

  const declined = createMemo(() => props.status === "error")
  const waiting = createMemo(() => props.status === "running" || props.status === "streaming")

  const statusLabel = createMemo(() => {
    if (declined()) return i18n.t("ui.secret.status.declined")

    if (waiting()) return i18n.t("ui.secret.status.waiting")

    return i18n.t("ui.secret.status.saved", { destination: destination() ?? "" })
  })

  return (
    <Show
      when={pending()}
      keyed
      fallback={
        <div
          data-component="transcript-secret-card"
          data-secret-state={declined() ? "declined" : waiting() ? "waiting" : "settled"}
        >
          <div data-slot="transcript-secret-header">
            <div data-slot="transcript-secret-title">
              <span data-slot="transcript-secret-icon">
                <Icon name="lock" size="small" />
              </span>
              <span data-slot="transcript-secret-name">{secretName()}</span>
              <Show when={reason()}>
                {(text) => (
                  <span data-slot="transcript-secret-reason" title={text()}>
                    {text()}
                  </span>
                )}
              </Show>
            </div>
          </div>

          <div data-slot="transcript-secret-row">
            <div data-slot="transcript-secret-settled">
              <span data-slot="transcript-secret-settled-status">
                <Icon name={declined() ? "close" : "check"} size="small" />
                <span>{statusLabel()}</span>
              </span>
            </div>
          </div>
        </div>
      }
    >
      {(request) => <PendingSecretCard request={request} fallbackReason={reason()} />}
    </Show>
  )
}

function PendingSecretCard(props: {
  request: NonNullable<ReturnType<NonNullable<ReturnType<typeof useData>["secretRequest"]>["pending"]>>
  fallbackReason?: string
}) {
  const data = useData()
  const i18n = useI18n()

  const [state, setState] = createStore<{
    value: string
    revealed: boolean
    phase: "idle" | "saving" | "dismissing"
    error: string | undefined
  }>({
    value: "",
    revealed: false,
    phase: "idle",
    error: undefined,
  })

  const busy = () => state.phase !== "idle"

  let inputRef: HTMLInputElement | undefined

  onMount(() => {
    if (focusedForms.has(props.request.formID)) return
    focusedForms.add(props.request.formID)
    queueMicrotask(() => inputRef?.focus({ preventScroll: true }))
  })

  onCleanup(() => {
    setState("value", "")
  })

  const save = () => {
    if (busy() || !data.secretRequest) return

    if (!state.value) {
      setState("error", i18n.t("ui.secret.emptyError"))
      inputRef?.focus()

      return
    }

    const secretValue = state.value
    setState({ phase: "saving", error: undefined })

    void Promise.try(() =>
      data.secretRequest!.save({
        formID: props.request.formID,
        sessionID: props.request.sessionID,
        value: secretValue,
        location: props.request.location,
      }),
    ).then(
      () => {
        setState({ value: "", phase: "idle" })
      },
      (cause) => {
        setState({ phase: "idle", error: cause instanceof Error ? cause.message : String(cause) })
      },
    )
  }

  const dismiss = () => {
    if (busy() || !data.secretRequest) return
    setState({ phase: "dismissing", value: "", error: undefined })

    void Promise.try(() =>
      data.secretRequest!.dismiss({
        formID: props.request.formID,
        sessionID: props.request.sessionID,
        location: props.request.location,
      }),
    ).then(
      () => {
        setState("phase", "idle")
      },
      (cause) => {
        setState({ phase: "idle", error: cause instanceof Error ? cause.message : String(cause) })
      },
    )
  }

  const subtitleText = () => state.error ?? props.request.reason ?? props.fallbackReason

  return (
    <div
      data-component="transcript-secret-card"
      data-secret-state="pending"
      data-transcript-secret="true"
      onKeyDown={(event) => {
        if (event.key !== "Escape") return
        event.preventDefault()
        event.stopPropagation()
        dismiss()
      }}
    >
      <div data-slot="transcript-secret-header">
        <div data-slot="transcript-secret-title">
          <span data-slot="transcript-secret-icon">
            <Icon name="lock" size="small" />
          </span>
          <span data-slot="transcript-secret-name">{props.request.name}</span>
          <Show when={subtitleText()}>
            {(text) => (
              <span
                data-slot="transcript-secret-reason"
                data-error={state.error ? "true" : undefined}
                role={state.error ? "alert" : undefined}
                title={text()}
              >
                {text()}
              </span>
            )}
          </Show>
        </div>

        <span data-slot="transcript-secret-scope" title={props.request.destination}>
          {i18n.t("ui.secret.destination", { destination: props.request.destination })}
        </span>
      </div>

      <div data-slot="transcript-secret-row">
        <div data-slot="transcript-secret-input-box" data-invalid={state.error ? "true" : undefined}>
          <input
            ref={inputRef}
            data-slot="transcript-secret-input"
            type={state.revealed ? "text" : "password"}
            autocomplete="off"
            spellcheck={false}
            placeholder={i18n.t("ui.secret.placeholder")}
            aria-label={props.request.name}
            aria-invalid={state.error ? true : undefined}
            value={state.value}
            disabled={busy()}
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
            data-slot="transcript-secret-eye"
            aria-label={state.revealed ? i18n.t("ui.secret.hideValue") : i18n.t("ui.secret.showValue")}
            onClick={() => setState("revealed", (prev) => !prev)}
          >
            <Icon name={state.revealed ? "outline-eye-slash" : "eye"} size="small" />
          </button>
        </div>

        <Button type="button" variant="ghost" size="small" disabled={busy()} onClick={dismiss}>
          {i18n.t("ui.secret.dismiss")}
        </Button>

        <Button type="button" variant="submit" size="small" disabled={busy() || !state.value} onClick={save}>
          {i18n.t("ui.secret.save")}
        </Button>
      </div>
    </div>
  )
}
