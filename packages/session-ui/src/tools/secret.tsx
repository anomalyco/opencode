import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Option, Schema } from "effect"
import { createMemo, createSignal, onCleanup, onMount, Show } from "solid-js"
import { useData } from "../context"
import type { ToolProps } from "./tool-renderer"
import "./secret.css"

const SecretInputSchema = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  reason: Schema.optionalKey(Schema.String),
  scope: Schema.optionalKey(Schema.Literals(["global", "project"])),
})

const SecretMetaSchema = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  scope: Schema.optionalKey(Schema.Literals(["global", "project"])),
  status: Schema.optionalKey(Schema.Literals(["already_set", "set"])),
})

const decodeInput = Schema.decodeUnknownOption(SecretInputSchema)

const decodeMeta = Schema.decodeUnknownOption(SecretMetaSchema)

const scopeLabels = {
  global: "Global",
  project: "Project",
} as const

export function SecretRequestTool(props: ToolProps & { id?: string }) {
  const data = useData()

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
    { equals: (a, b) => a?.formID === b?.formID && a?.name === b?.name && a?.projectID === b?.projectID },
  )

  const settledScope = createMemo(() => parsedMeta()?.scope ?? parsedInput()?.scope)
  const alreadySet = createMemo(() => parsedMeta()?.status === "already_set")
  const declined = createMemo(() => props.status === "error")
  const waiting = createMemo(() => props.status === "running" || props.status === "streaming")

  const statusLabel = createMemo(() => {
    if (declined()) return "Declined"

    if (waiting()) return "Waiting for secret…"

    return alreadySet() ? "Already set · Write-only" : "Saved · Write-only"
  })

  const scopeLabel = createMemo(() => {
    const raw = settledScope()

    return raw ? scopeLabels[raw] : undefined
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
            <Show when={scopeLabel()}>
              {(label) => <span data-slot="transcript-secret-scope">{label()}</span>}
            </Show>
          </div>

          <div data-slot="transcript-secret-row">
            <div data-slot="transcript-secret-settled">
              <span data-slot="transcript-secret-settled-status">
                <Icon name={declined() ? "close" : "check"} size="small" />
                <span>{statusLabel()}</span>
              </span>
              <Show when={!declined() && !waiting()}>
                <span data-slot="transcript-secret-mask" aria-hidden="true">
                  ••••••••
                </span>
              </Show>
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

  const [value, setValue] = createSignal("")
  const [revealed, setRevealed] = createSignal(false)
  const [scope, setScope] = createSignal<"global" | "project">(props.request.defaultScope)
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
    if (busy() || !data.secretRequest) return
    const secretValue = value()

    if (!secretValue) {
      setError("Enter a secret value")

      return
    }

    const chosenScope: "global" | "project" = props.request.projectID ? scope() : "global"
    setBusy(true)
    setError(undefined)

    try {
      await data.secretRequest.save({
        formID: props.request.formID,
        sessionID: props.request.sessionID,
        name: props.request.name,
        value: secretValue,
        scope: chosenScope,
        projectID: chosenScope === "project" ? props.request.projectID : undefined,
        location: props.request.location,
      })
      setValue("")
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  const dismiss = async () => {
    if (busy() || !data.secretRequest) return
    setBusy(true)
    setValue("")

    try {
      await data.secretRequest.dismiss({
        formID: props.request.formID,
        sessionID: props.request.sessionID,
        location: props.request.location,
      })
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  const toggleScope = () => {
    if (!props.request.projectID || busy()) return
    setScope((current) => (current === "project" ? "global" : "project"))
  }

  const reasonText = () => props.request.reason ?? props.fallbackReason

  return (
    <div
      data-component="transcript-secret-card"
      data-secret-state="pending"
      data-transcript-secret="true"
      onKeyDown={(event) => {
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
      <div data-slot="transcript-secret-header">
        <div data-slot="transcript-secret-title">
          <span data-slot="transcript-secret-icon">
            <Icon name="lock" size="small" />
          </span>
          <span data-slot="transcript-secret-name">{props.request.name}</span>
          <Show when={reasonText()}>
            {(text) => (
              <span data-slot="transcript-secret-reason" title={text()}>
                {text()}
              </span>
            )}
          </Show>
        </div>

        <Show when={props.request.projectID}>
          <button
            type="button"
            data-slot="transcript-secret-scope"
            data-interactive="true"
            disabled={busy()}
            onClick={toggleScope}
          >
            {scope() === "project" ? "Project" : "Global"}
          </button>
        </Show>
      </div>

      <div data-slot="transcript-secret-row">
        <div data-slot="transcript-secret-input-box" data-invalid={error() ? "true" : undefined}>
          <input
            ref={inputRef}
            data-slot="transcript-secret-input"
            type={revealed() ? "text" : "password"}
            autocomplete="off"
            spellcheck={false}
            placeholder={error() ?? "Paste secret value"}
            aria-label={props.request.name}
            value={value()}
            disabled={busy()}
            onInput={(event) => {
              setValue(event.currentTarget.value)
              setError(undefined)
            }}
          />
          <button
            type="button"
            data-slot="transcript-secret-eye"
            aria-label={revealed() ? "Hide secret value" : "Show secret value"}
            onClick={() => setRevealed((prev) => !prev)}
          >
            <Icon name={revealed() ? "outline-eye-slash" : "eye"} size="small" />
          </button>
        </div>

        <Button type="button" variant="ghost" size="small" disabled={busy()} onClick={() => void dismiss()}>
          Dismiss
        </Button>

        <Button
          type="button"
          variant="submit"
          size="small"
          disabled={busy() || !value()}
          onClick={() => void save()}
        >
          Save
        </Button>
      </div>
    </div>
  )
}
