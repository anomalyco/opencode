import { Badge } from "@opencode/ui/badge"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Schema } from "effect"
import { createMemo, createUniqueId, For, Show, type Accessor, type JSX } from "solid-js"
import { useProviders } from "@/providers/catalog/providers"
import { ProviderModelIcon } from "@/providers/models/provider-group"
import type { ModelSelection } from "@/providers/models/selection"
import { useLanguage } from "@/runtime/i18n/language"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { useGoOnboardingEnabled } from "./arm"

export const GoFirstRunSchema = Persistence.struct({
  dismissed: Schema.Boolean,
})

// Undefined directory reads the server's default Location.
export function createGoFirstRun(directory: Accessor<string | undefined>) {
  const enabled = useGoOnboardingEnabled(directory)
  const providers = useProviders(directory)

  const [state, setState, , ready] = persisted(Persist.global("new-session.go-first-run"), GoFirstRunSchema, {
    dismissed: false,
  })

  return {
    directory,
    // The card's only gate. Nothing connected, a Go credential included, is the provider tip's rule.
    visible: createMemo(() => enabled() && ready() && providers.anyConnection() === false && !state.dismissed),
    dismiss: () => setState("dismissed", true),
  }
}

type Door = "go" | "free" | "byok"

// How to run models, offered under the new-session composer on a first run. The composer keeps working.
export function GoFirstRun(props: {
  start: ReturnType<typeof createGoFirstRun>
  selection?: ModelSelection
  onDone?: () => void
}) {
  const language = useLanguage()
  const dialog = useDialog()
  const title = createUniqueId()

  const dismiss = () => {
    props.start.dismiss()
    props.onDone?.()
  }

  const go = () => {
    const directory = props.start.directory()

    void import("./go-dialog").then((x) => x.openGoOnboarding(dialog, { directory, selection: props.selection }))
  }

  const connect = () => {
    const directory = props.start.directory()

    void import("@/providers/connect/dialog").then(({ DialogConnectProvider }) => {
      void dialog.show(() => (
        <DialogConnectProvider
          directory={directory}
          defaultLocation={directory === undefined}
          selection={props.selection}
          onDone={props.onDone}
        />
      ))
    })
  }

  const icon = (id: string, name: string) => (
    <ProviderModelIcon provider={{ id, name }} class="shrink-0 text-v2-icon-icon-base" />
  )

  const doors: { id: Door; icon: JSX.Element; select: () => void }[] = [
    { id: "go", icon: icon("opencode-go", "OpenCode Go"), select: go },
    { id: "free", icon: icon("opencode", "OpenCode"), select: dismiss },
    { id: "byok", icon: <Icon name="keyboard" class="shrink-0 text-v2-icon-icon-muted" />, select: connect },
  ]

  return (
    <div
      data-component="go-first-run"
      role="group"
      aria-labelledby={title}
      class="flex flex-col gap-1 rounded-xl border-[0.5px] border-v2-border-border-base bg-v2-background-bg-base p-1.5 [font-family:var(--v2-font-family-sans)]"
    >
      <div class="flex h-7 items-center justify-between ps-2">
        <span id={title} class="text-[13px] font-[440] leading-text-compact tracking-[-0.04px] text-v2-text-text-muted">
          {language.t("onboarding.start.title")}
        </span>
        <IconButton
          data-action="dismiss"
          type="button"
          size="small"
          variant="ghost-muted"
          icon={<Icon name="close" />}
          aria-label={language.t("common.dismiss")}
          onClick={dismiss}
        />
      </div>
      <For each={doors}>
        {(door) => (
          <button
            type="button"
            data-door={door.id}
            class="group/door flex min-h-12 w-full items-center gap-3 rounded-md px-2 py-2 text-start hover:bg-v2-overlay-simple-overlay-hover focus-visible:outline-offset-[-2px]"
            onClick={door.select}
          >
            <span class="flex size-6 items-center justify-center">{door.icon}</span>
            <span class="flex min-w-0 flex-1 flex-col gap-0.5">
              <span class="flex items-center gap-2 text-[13px] font-[530] leading-text-compact tracking-[-0.04px] text-v2-text-text-base">
                {language.t(`onboarding.start.${door.id}.title`)}
                <Show when={door.id === "free"}>
                  <Badge>{language.t("onboarding.start.free.current")}</Badge>
                </Show>
              </span>
              <span class="truncate text-[13px] font-[440] leading-text-compact tracking-[-0.04px] text-v2-text-text-muted">
                {language.t(`onboarding.start.${door.id}.body`)}
              </span>
            </span>
            <span
              class="flex shrink-0 items-center gap-0.5 text-[13px] font-[530] leading-text-compact tracking-[-0.04px]"
              classList={{
                "text-v2-text-text-base": door.id === "go",
                "text-v2-text-text-muted group-hover/door:text-v2-text-text-base": door.id !== "go",
              }}
            >
              {language.t(`onboarding.start.${door.id}.action`)}
              <Icon name="chevron-right" class="text-v2-icon-icon-muted rtl:rotate-180" />
            </span>
          </button>
        )}
      </For>
    </div>
  )
}
