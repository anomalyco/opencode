import { For, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Loader } from "@opencode/ui/loader"
import { Menu } from "@opencode/ui/menu"
import { Tooltip } from "@opencode/ui/tooltip"
import { useLanguage } from "@/runtime/i18n/language"
import type { DictationController } from "./context"
import "./dictation.css"

const languageLabel = {
  auto: "dictation.language.auto",
  id: "dictation.language.id",
  en: "dictation.language.en",
} as const

export function DictationControl(props: { dictation: DictationController }) {
  const language = useLanguage()
  const status = () => props.dictation.state().status
  const recording = () => status() === "recording"
  const requesting = () => status() === "requesting"
  const transcribing = () => status() === "transcribing"
  const busy = () => requesting() || transcribing()

  const label = () =>
    language.t(recording() ? "dictation.stop" : transcribing() ? "dictation.transcribing" : "dictation.start")

  const disabled = () => !props.dictation.selected() || transcribing()

  const run = () => {
    if (recording()) return props.dictation.stop()

    if (requesting()) return props.dictation.cancel()

    if (status() === "idle") props.dictation.start()
  }

  return (
    <div data-component="composer-dictation" class="flex items-center">
      <Tooltip value={label()}>
        <IconButton
          data-slot="composer-dictation-action"
          variant="ghost-muted"
          size="large"
          aria-label={label()}
          disabled={disabled()}
          onClick={run}
          classList={{ "dictation-recording": recording() }}
          icon={
            <span class="relative flex items-center justify-center">
              <Show when={busy()} fallback={<Icon name={recording() ? "stop" : "outline-wave-audio"} size="normal" />}>
                <Loader />
              </Show>
              <Show when={recording()}>
                <span class="dictation-pulse" />
              </Show>
            </span>
          }
        />
      </Tooltip>
      <Menu placement="top-start" gutter={4} modal={false}>
        <Menu.Trigger
          as={IconButton}
          data-slot="composer-dictation-settings"
          variant="ghost-faint"
          size="small"
          aria-label={language.t("dictation.model")}
          icon={<Icon name="chevron-down" size="small" />}
        />
        <Menu.Portal>
          <Menu.Content class="w-max min-w-[220px] max-w-[min(360px,calc(100vw-32px))]">
            <div class="px-2 pb-1 pt-1.5 text-11-medium text-v2-text-text-muted">{language.t("dictation.model")}</div>
            <Show
              when={props.dictation.models().length > 0}
              fallback={
                <div class="px-2 pb-2 text-12-regular text-v2-text-text-muted">
                  {language.t("dictation.noModel.description")}
                </div>
              }
            >
              <For each={props.dictation.models()}>
                {(model) => (
                  <Menu.Item onSelect={() => props.dictation.selectModel(model)}>
                    <span class="flex min-w-0 items-center gap-2">
                      <span class="w-4 shrink-0">
                        <Show
                          when={
                            props.dictation.selected()?.providerID === model.providerID &&
                            props.dictation.selected()?.id === model.id
                          }
                        >
                          <Icon name="check" size="small" />
                        </Show>
                      </span>
                      <span class="truncate">{model.name}</span>
                    </span>
                  </Menu.Item>
                )}
              </For>
            </Show>
            <Menu.Separator />
            <div class="px-2 pb-1 pt-1.5 text-11-medium text-v2-text-text-muted">
              {language.t("dictation.language")}
            </div>
            <For each={props.dictation.languages}>
              {(value) => (
                <Menu.Item onSelect={() => props.dictation.selectLanguage(value)}>
                  <span class="flex items-center gap-2">
                    <span class="w-4">
                      <Show when={props.dictation.language() === value}>
                        <Icon name="check" size="small" />
                      </Show>
                    </span>
                    {language.t(languageLabel[value])}
                  </span>
                </Menu.Item>
              )}
            </For>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
    </div>
  )
}
