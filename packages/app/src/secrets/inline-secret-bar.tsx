import type { EnvSecretScope, ExperimentalSecretSetInput } from "@opencode/client/promise"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Select } from "@opencode/ui/select"
import { Tooltip } from "@opencode/ui/tooltip"
import { createEffect, createMemo, createSignal, onCleanup, onMount, Show, type Component } from "solid-js"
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

  const canProject = () => projects().length > 0

  const [name, setName] = createSignal(normalizeSecretName(props.initialName ?? ""))
  const [value, setValue] = createSignal("")
  const [revealed, setRevealed] = createSignal(false)

  const [scope, setScope] = createSignal<EnvSecretScope>(
    props.initialScope ?? (canProject() ? "project" : "global"),
  )

  const [projectID, setProjectID] = createSignal<string | undefined>(props.projectID ?? projects()[0]?.id)
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal<string | undefined>(undefined)

  let nameInput: HTMLInputElement | undefined
  let valueInput: HTMLInputElement | undefined

  createEffect(() => {
    const nextName = normalizeSecretName(props.initialName ?? "")
    setName(nextName)
    setValue("")
    setError(undefined)

    if (props.initialScope) setScope(props.initialScope)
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
    setValue("")
  })

  const selectedProject = createMemo(() => projects().find((item) => item.id === projectID()) ?? projects()[0])

  const toggleScope = () => {
    if (rotate() || !canProject()) return
    setScope((current) => (current === "project" ? "global" : "project"))
  }

  const submit = async () => {
    if (busy()) return

    const secretName = normalizeSecretName(name())

    if (!isValidSecretName(secretName)) {
      setError(language.t("settings.secrets.error.invalidName"))
      nameInput?.focus()

      return
    }

    const secretValue = value()

    if (!secretValue) {
      setError(language.t("settings.secrets.error.emptyValue"))
      valueInput?.focus()

      return
    }

    const chosenScope: EnvSecretScope = canProject() ? scope() : "global"
    const chosenProject = chosenScope === "project" ? selectedProject()?.id : undefined

    if (chosenScope === "project" && !chosenProject) {
      setError(language.t("settings.secrets.error.missingProject"))

      return
    }

    setBusy(true)
    setError(undefined)

    const payload: ExperimentalSecretSetInput =
      chosenScope === "project" && chosenProject
        ? { name: secretName, value: secretValue, scope: chosenScope, projectID: chosenProject }
        : { name: secretName, value: secretValue, scope: "global" }

    try {
      await sdk.api.experimental.secret.set(payload)
      setValue("")
      showToast({
        variant: "success",
        title: rotate()
          ? language.t("settings.secrets.toast.rotated", { name: secretName })
          : language.t("settings.secrets.toast.saved", { name: secretName }),
      })

      if (chosenScope === "project" && chosenProject) {
        props.onSaved?.({ name: secretName, scope: chosenScope, projectID: chosenProject })
      } else {
        props.onSaved?.({ name: secretName, scope: "global" })
      }
    } catch (cause) {
      setError(formatServerError(cause, language.t))
    } finally {
      setBusy(false)
    }
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      setValue("")
      props.onCancel?.()

      return
    }

    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault()
      event.stopPropagation()
      void submit()
    }
  }

  const scopeLabel = () =>
    scope() === "project" && canProject()
      ? language.t("settings.secrets.scope.project")
      : language.t("settings.secrets.scope.global")

  return (
    <div data-component="inline-secret-bar" onKeyDown={onKeyDown}>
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
          value={name()}
          disabled={rotate() || busy()}
          onInput={(event) => {
            setName(event.currentTarget.value.toUpperCase())
            setError(undefined)
          }}
        />

        <span data-slot="inline-secret-divider" />

        <div data-slot="inline-secret-value-wrap">
          <input
            ref={valueInput}
            data-slot="inline-secret-value"
            type={revealed() ? "text" : "password"}
            autocomplete="off"
            spellcheck={false}
            placeholder={language.t("settings.secrets.field.value.placeholder")}
            aria-label={language.t("settings.secrets.field.value.label")}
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

        <Show when={canProject()}>
          <Tooltip
            placement="top"
            value={
              scope() === "project"
                ? language.t("settings.secrets.scope.projectDescription")
                : language.t("settings.secrets.scope.globalDescription")
            }
          >
            <button
              type="button"
              data-slot="inline-secret-scope"
              disabled={rotate() || busy()}
              onClick={toggleScope}
            >
              {scopeLabel()}
            </button>
          </Tooltip>
        </Show>

        <Show when={!rotate() && scope() === "project" && projects().length > 1}>
          <Select
            options={[...projects()]}
            current={selectedProject()}
            value={(item) => item.id}
            label={(item) => item.label}
            onSelect={(item) => {
              if (item) setProjectID(item.id)
            }}
          />
        </Show>

        <Button
          type="button"
          variant="submit"
          size="small"
          disabled={busy() || !name().trim() || !value()}
          onClick={() => void submit()}
        >
          {rotate() ? language.t("settings.secrets.action.rotate") : language.t("common.save")}
        </Button>

        <Show when={props.onCancel}>
          <button
            type="button"
            data-slot="inline-secret-close"
            aria-label={language.t("common.cancel")}
            onClick={() => {
              setValue("")
              props.onCancel?.()
            }}
          >
            <Icon name="close" size="small" />
          </button>
        </Show>
      </div>

      <Show when={error()}>
        {(message) => <div data-slot="inline-secret-error">{message()}</div>}
      </Show>
    </div>
  )
}