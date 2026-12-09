import type { EnvSecretScope, ExperimentalSecretSetInput } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Select } from "@opencode/ui/select"
import { Tooltip } from "@opencode/ui/tooltip"
import { createEffect, createMemo, on, onCleanup, onMount, Show, type Component } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { formatServerError } from "@/runtime/server/errors"
import { showToast } from "@/shell/notifications/toast"
import { isValidSecretName, normalizeSecretName } from "./name"
import "./inline-secret.css"

export type SecretProjectOption = {
  id: string
  label: string
}

export const InlineSecretBar: Component<{
  mode?: "add" | "rotate"
  initialName?: string
  initialScope?: EnvSecretScope
  projectID?: string
  projects?: readonly SecretProjectOption[]
  onSaved?: (saved: { name: string; scope: EnvSecretScope; projectID?: string }) => void
  onCancel?: () => void
}> = (props) => {
  const language = useLanguage()
  const sdk = useServerSDK()

  const rotate = () => props.mode === "rotate"

  const projects = createMemo(() => {
    if (props.projects && props.projects.length > 0) return props.projects

    if (props.projectID) return [{ id: props.projectID, label: language.t("settings.secrets.scope.currentProject") }]

    return []
  })

  const canProject = () => (rotate() ? props.initialScope === "project" && !!props.projectID : projects().length > 0)

  const [state, setState] = createStore<{
    name: string
    value: string
    revealed: boolean
    scope: EnvSecretScope
    projectID: string | undefined
    busy: boolean
    error: string | undefined
  }>({
    name: normalizeSecretName(props.initialName ?? ""),
    value: "",
    revealed: false,
    scope: props.initialScope ?? (projects().length > 0 ? "project" : "global"),
    projectID: props.projectID ?? projects()[0]?.id,
    busy: false,
    error: undefined,
  })

  let nameInput: HTMLInputElement | undefined
  let valueInput: HTMLInputElement | undefined

  // A new request resets the bar; a project that loads later only fills an empty choice, keeping what was typed.
  createEffect(
    on(
      () => [props.initialName, props.initialScope] as const,
      ([initialName, initialScope]) =>
        setState({
          name: normalizeSecretName(initialName ?? ""),
          value: "",
          error: undefined,
          scope: initialScope ?? (projects().length > 0 ? "project" : "global"),
          projectID: props.projectID ?? projects()[0]?.id,
        }),
      { defer: true },
    ),
  )

  createEffect(() => {
    const projectID = props.projectID ?? projects()[0]?.id

    if (state.projectID === undefined && projectID !== undefined) setState("projectID", projectID)
  })

  onMount(() => {
    queueMicrotask(() => {
      if (rotate() || normalizeSecretName(props.initialName ?? "")) {
        valueInput?.focus({ preventScroll: true })

        return
      }

      nameInput?.focus({ preventScroll: true })
    })
  })

  onCleanup(() => {
    setState("value", "")
  })

  const selectedProject = createMemo(() => projects().find((item) => item.id === state.projectID) ?? projects()[0])

  const toggleScope = () => {
    if (rotate() || !canProject()) return
    setState("scope", (current) => (current === "project" ? "global" : "project"))
  }

  const submit = () => {
    if (state.busy) return

    const secretName = normalizeSecretName(state.name)

    if (!isValidSecretName(secretName)) {
      setState("error", language.t("settings.secrets.error.invalidName"))
      nameInput?.focus()

      return
    }

    const secretValue = state.value

    if (!secretValue) {
      setState("error", language.t("settings.secrets.error.emptyValue"))
      valueInput?.focus()

      return
    }

    // Rotate always preserves the existing secret's exact scope and projectID.
    const chosenScope: EnvSecretScope = rotate()
      ? (props.initialScope ?? "global")
      : canProject()
        ? state.scope
        : "global"

    const chosenProject =
      chosenScope === "project" ? (rotate() ? props.projectID : selectedProject()?.id) : undefined

    if (chosenScope === "project" && !chosenProject) {
      setState("error", language.t("settings.secrets.error.missingProject"))

      return
    }

    setState({ busy: true, error: undefined })

    const payload: ExperimentalSecretSetInput =
      chosenScope === "project" && chosenProject
        ? { name: secretName, value: secretValue, scope: chosenScope, projectID: chosenProject }
        : { name: secretName, value: secretValue, scope: "global" }

    void Promise.try(() => sdk.api.experimental.secret.set(payload)).then(
      () => {
        setState({ value: "", busy: false })
        showToast({
          variant: "success",
          title: rotate()
            ? language.t("settings.secrets.toast.rotated", { name: secretName })
            : language.t("settings.secrets.toast.saved", { name: secretName }),
        })

        if (chosenScope === "project" && chosenProject) {
          props.onSaved?.({ name: secretName, scope: chosenScope, projectID: chosenProject })

          return
        }

        props.onSaved?.({ name: secretName, scope: "global" })
      },
      (cause) => {
        setState({ busy: false, error: formatServerError(cause, language.t) })
      },
    )
  }

  const onInputKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || event.shiftKey || event.isComposing) return
    event.preventDefault()
    event.stopPropagation()
    submit()
  }

  const onEscapeKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Escape") return
    event.preventDefault()
    event.stopPropagation()
    setState("value", "")
    props.onCancel?.()
  }

  const scopeLabel = () =>
    state.scope === "project" && canProject()
      ? language.t("settings.secrets.scope.project")
      : language.t("settings.secrets.scope.global")

  return (
    <div data-component="inline-secret-bar" onKeyDown={onEscapeKeyDown}>
      <div data-slot="inline-secret-row">
        <span data-slot="inline-secret-icon">
          <Icon name="lock" size="small" />
        </span>

        <input
          ref={nameInput}
          data-slot="inline-secret-name"
          type="text"
          autocomplete="off"
          spellcheck={false}
          placeholder="ELEVENLABS_API_KEY"
          aria-label={language.t("settings.secrets.field.name.label")}
          value={state.name}
          disabled={rotate() || state.busy}
          onInput={(event) => {
            setState({ name: event.currentTarget.value.toUpperCase(), error: undefined })
          }}
          onKeyDown={onInputKeyDown}
        />

        <span data-slot="inline-secret-divider" />

        <div data-slot="inline-secret-value-wrap">
          <input
            ref={valueInput}
            data-slot="inline-secret-value"
            type={state.revealed ? "text" : "password"}
            autocomplete="off"
            spellcheck={false}
            placeholder={language.t("settings.secrets.field.value.placeholder")}
            aria-label={language.t("settings.secrets.field.value.label")}
            aria-invalid={state.error ? true : undefined}
            value={state.value}
            disabled={state.busy}
            onInput={(event) => {
              setState({ value: event.currentTarget.value, error: undefined })
            }}
            onKeyDown={onInputKeyDown}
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

        <Show when={canProject() || rotate()}>
          <Tooltip
            placement="top"
            value={
              state.scope === "project"
                ? language.t("settings.secrets.scope.projectDescription")
                : language.t("settings.secrets.scope.globalDescription")
            }
          >
            <button
              type="button"
              data-slot="inline-secret-scope"
              disabled={rotate() || state.busy}
              onClick={toggleScope}
            >
              {scopeLabel()}
            </button>
          </Tooltip>
        </Show>

        <Show when={!rotate() && state.scope === "project" && projects().length > 1}>
          <Select
            options={[...projects()]}
            current={selectedProject()}
            value={(item) => item.id}
            label={(item) => item.label}
            onSelect={(item) => {
              if (item) setState("projectID", item.id)
            }}
          />
        </Show>

        <Button
          type="button"
          variant="submit"
          size="small"
          disabled={state.busy || !state.name.trim() || !state.value}
          onClick={submit}
        >
          {rotate() ? language.t("settings.secrets.action.rotate") : language.t("common.save")}
        </Button>

        <Show when={props.onCancel}>
          <button
            type="button"
            data-slot="inline-secret-close"
            aria-label={language.t("common.cancel")}
            onClick={() => {
              setState("value", "")
              props.onCancel?.()
            }}
          >
            <Icon name="close" size="small" />
          </button>
        </Show>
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
