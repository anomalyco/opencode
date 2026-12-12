import { Show, createEffect, createMemo, createSignal, onCleanup, untrack } from "solid-js"
import { makeEventListener } from "@solid-primitives/event-listener"
import { createMediaQuery } from "@solid-primitives/media"
import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { Keybind } from "@opencode/ui/keybind"
import { Slash } from "@opencode/ui/slash"
import { Tooltip } from "@opencode/ui/tooltip"
import { ComposerEditor } from "./editor/editor"
import { DictationControl } from "@/dictation/button"
import { createDictation } from "@/dictation/context"
import { DialogSelectModel, ModelSelectorDrawer } from "@/providers/models/select-dialog"
import { DialogSelectModelUnpaid } from "@/providers/models/unpaid"
import { ModelPresetControl } from "@/providers/models/preset-menu"
import { useSettings } from "@/settings/model"
import { formatKeybind, useCommand } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { useUsageFormat } from "@/usage/format"
import type { ModelBadge } from "@/usage/limits"
import { composerSecrets, secretScopeKey } from "@/secrets/composer-secret-state"
import { InlineSecretBar } from "@/secrets/inline-secret-bar"
import { useSessionLayout } from "@/session/session-layout"
import { createEnvSecretsEnabled } from "@/secrets/enabled"
import { useData } from "@/runtime/server/current"
import { useWorkspaceLocation } from "@/workspaces/location"
import type { ComposerModel } from "./model"
import type { ComposerModelLabel } from "./model-label"
import {
  createModelChipState,
  selectModelChipPending,
  transitionModelChip,
  type ModelChipEvent,
} from "./model-chip-machine"

export function Composer(props: {
  class?: string
  model: ComposerModel
  borderUnderlay?: boolean
  readOnly?: boolean
  suggestionBoundary?: () => HTMLElement | undefined
}) {
  const dialog = useDialog()
  const command = useCommand()
  const language = useLanguage()
  const data = useData()
  const workspace = useWorkspaceLocation()

  const envSecrets = createEnvSecretsEnabled(
    () => data,
    () => workspace().directory,
  )

  const layout = useSessionLayout()
  const secretScope = () => secretScopeKey(layout.params.id, workspace().directory)

  const settings = useSettings()
  const mobile = createMediaQuery("(max-width: 767px)")
  const dictation = createDictation({ controller: props.model })

  // The preset menu (Settings › Experimental) stands in for the model dialog on wider screens, once the catalog has
  // loaded and for accounts that can choose a model.
  const presetMenu = () =>
    settings.general.modelPresets() !== "off" && !mobile() && !props.model.model.loading && props.model.model.paid

  const modelName = () => {
    const preview = props.model.model.preview

    if (preview) return preview.model
    const selection = props.model.model.selection
    // The speed shows beside the name, so the name is the model's own.
    const model = selection.standard?.() ?? selection.current()

    if (model) return model.name
    const key = selection.key()

    if (key) return language.t("dialog.model.unavailable", { model: key.modelID })

    return language.t("dialog.model.select.title")
  }

  const modelLabel = () => {
    const preview = props.model.model.preview
    const label = preview ? preview.label : props.model.model.label

    if (label) return label

    return { provider: preview ? preview.provider : props.model.model.providerName, model: modelName() }
  }

  return (
    <div class="flex flex-col gap-3">
      <ComposerEditor
        controller={props.model}
        borderUnderlay={props.borderUnderlay}
        readOnly={props.readOnly}
        class={props.class}
        modelControlsVisible={!props.model.model.loading || !!props.model.model.preview}
        modelControlTunes={presetMenu()}
        attachKeybind={command.keybindParts("file.attach")}
        attachShortcut={command.keybind("file.attach")}
        alternateKeybind={[formatKeybind("mod", language.t), "↵"]}
        queueFirstKeybind={[formatKeybind("alt", language.t), "↵"]}
        queueFirstLabel={language.t("session.queue.first")}
        exitShellKeybind={[formatKeybind("esc", language.t)]}
        suggestionBoundary={props.suggestionBoundary}
        dictationControl={<DictationControl dictation={dictation} />}
        secrets={envSecrets() ? composerSecrets.attached(secretScope()) : undefined}
        secretLabel={language.t("settings.secrets.action.add")}
        onAddSecret={envSecrets() ? () => composerSecrets.open(secretScope()) : undefined}
        onSecretClick={(secret) =>
          composerSecrets.open(secretScope(), {
            mode: "rotate",
            name: secret.name,
            scope: secret.scope,
            projectID: secret.projectID,
          })
        }
        onSecretRemove={(name) => composerSecrets.detach(secretScope(), name)}
        secretEditor={
          // Only while a draft is open: the editor wraps whatever it gets in padding, so an empty element would still show.
          envSecrets() && composerSecrets.draft(secretScope()) ? (
            <Show when={composerSecrets.draft(secretScope())} keyed>
              {(draft) => (
                <InlineSecretBar
                  mode={draft.mode}
                  initialName={draft.name}
                  initialScope={draft.scope}
                  projectID={draft.mode === "rotate" ? draft.projectID : workspace().current?.project.id}
                  onSaved={(saved) => {
                    composerSecrets.attach(secretScope(), saved)
                    composerSecrets.close(secretScope())
                    props.model.restoreFocus()
                  }}
                  onCancel={() => {
                    composerSecrets.close(secretScope())
                    props.model.restoreFocus()
                  }}
                />
              )}
            </Show>
          ) : undefined
        }
        modelControl={
          <ComposerModelControl
            presets={presetMenu()}
            loading={props.model.model.loading}
            preview={!!props.model.model.preview}
            paid={props.model.model.paid}
            badge={(props.model.model.preview ?? props.model.model).badge}
            title={language.t("command.model.choose")}
            keybind={command.keybindParts("model.choose")}
            model={props.model.model.selection}
            label={modelLabel()}
            onClose={props.model.restoreFocus}
            onUnpaidClick={() => dialog.show(() => <DialogSelectModelUnpaid model={props.model.model.selection} />)}
          />
        }
      />
    </div>
  )
}

function ComposerModelControl(props: {
  presets: boolean
  loading: boolean
  preview: boolean
  paid: boolean
  badge?: ModelBadge
  title: string
  keybind: string[]
  model: ComposerModel["model"]["selection"]
  label: ComposerModelLabel
  onClose: () => void
  onUnpaidClick: () => void
}) {
  // A preview paints the chip in its resting state, and the loaded names replace it in place.
  const shouldAnimate = createMemo<boolean>((previous) => previous ?? (props.loading && !props.preview))
  const mobile = createMediaQuery("(max-width: 767px)")
  const dialog = useDialog()
  const language = useLanguage()
  const format = useUsageFormat()

  const badge = () => {
    const value = props.badge

    if (!value) return

    if (value.kind === "free") return { label: language.t("model.tag.free"), danger: false }

    return {
      label: language.t("usage.budget.left", { amount: format.money(value.left, "auto") }),
      danger: value.danger,
    }
  }

  const open = (detail: number) => {
    if (!props.paid) return props.onUnpaidClick()
    // A pointer open keeps focus in the composer, so the dialog returns it to the caret. A keyboard open
    // (a click with no pointer presses) returns focus to this trigger instead of moving it to the editor.
    void dialog.show(() => <DialogSelectModel model={props.model} />, detail === 0 ? undefined : props.onClose)
  }

  // A previewed chip is visible before the catalog loads, so a click on it opens the dialog once loading finishes,
  // unless the user moved on first.
  const [chip, setChip] = createSignal(createModelChipState())
  const pending = createMemo(() => selectModelChipPending(chip()))
  let timer: ReturnType<typeof setTimeout> | undefined
  let trigger: HTMLButtonElement | undefined

  const dispatch = (event: ModelChipEvent) => {
    const next = transitionModelChip(chip(), event)
    setChip(next.state)
    next.effects.forEach((effect) => {
      if (effect.type === "open") return open(effect.detail)
      clearTimeout(timer)

      if (effect.type === "timer.start")
        timer = setTimeout(() => dispatch({ type: "timed-out", attempt: effect.attempt }), effect.delayMs)
    })
  }

  createEffect(() => {
    if (!props.loading) untrack(() => dispatch({ type: "loaded", mobile: mobile(), dialogOpen: !!dialog.active }))
  })

  createEffect(() => {
    if (mobile() || dialog.active) untrack(() => dispatch({ type: "cancelled" }))
  })

  // Any other press, key or window switch means the user moved on, so the late catalog must not pop the dialog.
  createEffect(() => {
    if (!pending()) return
    const cancel = () => dispatch({ type: "cancelled" })
    makeEventListener(
      document,
      "pointerdown",
      (event) => {
        if (!(event.target instanceof Node && trigger?.contains(event.target))) cancel()
      },
      { capture: true },
    )
    makeEventListener(document, "keydown", cancel, { capture: true })
    makeEventListener(window, "blur", cancel)
  })

  onCleanup(() => dispatch({ type: "disposed" }))

  const content = () => (
    <>
      <span class="flex min-w-0 whitespace-nowrap leading-4">
        <Show when={props.label.provider}>
          {(name) => (
            <>
              <bdi class="min-w-0 shrink-[2] truncate text-v2-text-text-faint">{name()}</bdi>
              <Slash />
              <span class="sr-only">{" / "}</span>
            </>
          )}
        </Show>
        <bdi class="min-w-0 truncate">{props.label.model}</bdi>
      </span>
      <Show when={badge()}>
        {(item) => (
          <Badge class="shrink-0" variant={item().danger ? "danger" : "neutral"}>
            {item().label}
          </Badge>
        )}
      </Show>
      <span class="-ml-0.5 -mr-1 flex shrink-0">
        <Icon name="chevron-down" />
      </span>
    </>
  )

  return (
    <Show when={!props.loading || props.preview}>
      <Show when={props.presets} fallback={chipControl()}>
        <ModelPresetControl
          model={props.model}
          title={props.title}
          keybind={props.keybind}
          onClose={props.onClose}
        />
      </Show>
    </Show>
  )

  function chipControl() {
    return (
      <Tooltip
        inactive={mobile()}
        placement="top"
        value={
          <>
            {props.title}
            <Keybind keys={props.keybind} variant="neutral" />
          </>
        }
      >
        {/* While loading, the drawer would open on a catalog that isn't there yet, so the inert chip stands in. */}
        <Show
          when={mobile() && !props.loading}
          fallback={
            <Button
              ref={trigger}
              data-action="composer-model"
              data-control-type="dialog"
              variant="ghost-muted"
              size="normal"
              class="min-w-0 max-w-[60cqw] justify-start ![font-weight:440]"
              classList={{ "animate-in fade-in": shouldAnimate() }}
              style={{ height: "28px" }}
              aria-busy={pending() || undefined}
              onMouseDown={(event: MouseEvent) => event.preventDefault()}
              onClick={(event: MouseEvent) =>
                dispatch({
                  type: "clicked",
                  detail: event.detail,
                  loading: props.loading,
                  mobile: mobile(),
                  dialogOpen: !!dialog.active,
                })
              }
            >
              {content()}
            </Button>
          }
        >
          <ModelSelectorDrawer
            model={props.model}
            trigger={(triggerProps) => (
              <Button
                {...triggerProps}
                variant="ghost-muted"
                size="normal"
                style={{ height: "28px" }}
                class="min-w-0 max-w-[60cqw] justify-start ![font-weight:440]"
                classList={{ "animate-in fade-in": shouldAnimate() }}
                data-action="composer-model"
                data-control-type="drawer"
              >
                {content()}
              </Button>
            )}
            onClose={props.onClose}
          />
        </Show>
      </Tooltip>
    )
  }
}
