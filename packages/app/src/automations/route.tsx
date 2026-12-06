import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Loader } from "@opencode/ui/loader"
import { TextInput } from "@opencode/ui/text-input"
import { Tooltip } from "@opencode/ui/tooltip"
import { For, Show } from "solid-js"
import { AutomationInspector, AutomationListRow } from "./view"
import { CollapsedSidebarToggleSpace } from "@/shell/sidebar-toggle"
import { type AutomationItem, createAutomationsController } from "./model"
import "./automations.css"

export function AutomationsScreen() {
  const controller = createAutomationsController()
  const dialog = useDialog()
  const language = controller.language

  function confirmDelete(entry: AutomationItem) {
    const name = entry.row.name
    void dialog.show(() => (
      <Dialog fit>
        <DialogHeader hideClose>
          <DialogTitleGroup
            title={language.t("automations.delete.title")}
            description={language.t("automations.delete.confirm", { name })}
          />
        </DialogHeader>
        <DialogFooter>
          <Button variant="ghost" autofocus onClick={() => dialog.close()}>
            {language.t("common.cancel")}
          </Button>
          <Button
            variant="danger"
            onClick={() => {
              void controller.update(entry, "delete")
              dialog.close()
            }}
          >
            {language.t("automations.delete.button")}
          </Button>
        </DialogFooter>
      </Dialog>
    ))
  }

  return (
    <div
      data-slot="automations-panel"
      class="automations-screen mx-[var(--shell-inline-inset,8px)] mb-[var(--shell-bottom-inset,8px)] mt-[var(--shell-top-inset,8px)] flex min-h-0 flex-1 flex-col self-stretch overflow-hidden rounded-[10px] bg-v2-background-bg-base shadow-[var(--v2-elevation-raised)]"
    >
      <Show
        when={controller.entries().length > 0}
        fallback={
          <>
            <div
              data-slot="automations-header"
              data-tauri-drag-region
              class="flex h-12 shrink-0 items-center gap-2 px-3"
            >
              <CollapsedSidebarToggleSpace />
              <h1 class="truncate text-[13px] leading-4 font-[530] tracking-[-0.04px] text-v2-text-text-base">
                {language.t("automations.title")}
              </h1>
            </div>

            <div class="mx-auto flex w-full max-w-[440px] flex-1 flex-col items-center justify-center gap-4 px-6 text-center">
              <div class="flex flex-col items-center gap-2">
                <span class="text-v2-icon-icon-muted">
                  <Show when={controller.loading()} fallback={<Icon name="clock" />}>
                    <Loader />
                  </Show>
                </span>
                <div class="flex flex-col items-center gap-1 text-[13px] leading-5 tracking-[-0.04px]">
                  <h2 class="font-[530] text-v2-text-text-base">
                    {language.t(
                      controller.failed()
                        ? "automations.failed"
                        : controller.loading()
                          ? "automations.loading"
                          : "automations.empty.title",
                    )}
                  </h2>
                  <Show when={controller.draftTarget() && !controller.loading() && !controller.failed()}>
                    <p class="font-[440] text-v2-text-text-muted">{language.t("automations.empty.description")}</p>
                  </Show>
                </div>
              </div>
              <Show when={controller.draftTarget() && !controller.loading() && !controller.failed()}>
                <Button variant="neutral" size="small" onClick={() => controller.openNewAutomation()}>
                  <Icon name="plus" size="small" />
                  {language.t("automations.empty.cta")}
                </Button>
              </Show>
            </div>
          </>
        }
      >
        <div data-scrollable class="automations-layout">
          <aside class="automations-sidebar">
            <div data-slot="automations-header" class="mb-[18px] flex shrink-0 flex-col gap-[14px]">
              <div class="flex h-7 min-w-0 items-center justify-between pl-1.5 pr-1">
                <div class="flex min-w-0 items-center">
                  <CollapsedSidebarToggleSpace start={20} class="lg:hidden" />
                  <h1 class="text-[13px] leading-4 [font-weight:530] tracking-[-0.04px] text-v2-text-text-muted">
                    {language.t("automations.title")}
                  </h1>
                </div>
                <Show when={controller.draftTarget()}>
                  <Tooltip placement="bottom" value={language.t("automations.new")}>
                    <IconButton
                      data-action="automations-new"
                      variant="ghost-muted"
                      size="large"
                      class="titlebar-icon [&_[data-slot=icon-svg]]:text-v2-icon-icon-muted"
                      icon={<Icon name="plus" />}
                      onClick={() => controller.openNewAutomation()}
                      aria-label={language.t("automations.new")}
                    />
                  </Tooltip>
                </Show>
              </div>
              <div class="automations-search" data-empty={!controller.state.query || undefined}>
                <TextInput
                  type="search"
                  class="w-full"
                  value={controller.state.query}
                  onInput={(event) => controller.setQuery(event.currentTarget.value)}
                  placeholder={language.t("automations.search")}
                  aria-label={language.t("automations.search")}
                  leadingIcon={<Icon name="magnifying-glass" />}
                  showClearButton
                  clearIcon="close"
                  onClearClick={() => controller.setQuery("")}
                  spellcheck={false}
                  autocomplete="off"
                />
              </div>
            </div>

            <div data-scrollable class="min-h-0 flex-1 overflow-y-auto">
              <Show
                when={controller.filtered().length > 0}
                fallback={
                  <div class="px-1.5 py-6 text-center text-[13px] leading-5 text-v2-text-text-faint">
                    {language.t("automations.empty.filtered")}
                  </div>
                }
              >
                <div class="flex flex-col gap-4">
                  <For each={controller.groups()}>
                    {(group) => {
                      const done = () => group.status === "done"
                      const open = () => !done() || controller.state.showDone || !!controller.state.query.trim()

                      return (
                        <section class="flex flex-col gap-1">
                          <Show
                            when={done()}
                            fallback={
                              <Show when={group.status !== "active"}>
                                <h2 class="flex h-6 items-center px-1.5 text-[12px] leading-4 font-medium tracking-[-0.04px] text-v2-text-text-muted">
                                  {language.t(`automations.status.${group.status}`)}
                                </h2>
                              </Show>
                            }
                          >
                            <button
                              type="button"
                              aria-expanded={open()}
                              onClick={controller.toggleDone}
                              class="flex h-6 w-full items-center gap-1.5 rounded-[6px] px-1.5 text-start text-[12px] leading-4 font-medium tracking-[-0.04px] text-v2-text-text-muted hover:text-v2-text-text-base"
                            >
                              <span>{language.t("automations.status.done")}</span>
                              <Icon
                                name="fill-triangle-down"
                                class="shrink-0 transition-transform"
                                classList={{ "-rotate-90 rtl:rotate-90": !open() }}
                              />
                            </button>
                          </Show>
                          <Show when={open()}>
                            <For each={group.items}>
                              {(entry) => (
                                <AutomationListRow
                                  entry={entry}
                                  running={controller.running(entry)}
                                  selected={controller.selected()?.key === entry.key}
                                  onSelect={() => controller.select(entry.key)}
                                />
                              )}
                            </For>
                          </Show>
                        </section>
                      )
                    }}
                  </For>
                </div>
              </Show>
            </div>
          </aside>

          <div class="automations-content">
            <Show when={controller.selected()}>
              {(entry) => (
                <AutomationInspector
                  entry={entry()}
                  busy={controller.busy()}
                  running={controller.running(entry())}
                  context={controller.context(entry())}
                  onTogglePause={() => controller.update(entry(), entry().row.status === "paused" ? "resume" : "pause")}
                  onRunNow={() => controller.update(entry(), "run")}
                  onFixInSession={() => controller.fixInSession(entry())}
                  onOpenSession={(id) => controller.openSession(entry(), id)}
                  onDelete={() => confirmDelete(entry())}
                />
              )}
            </Show>
          </div>
        </div>
      </Show>
    </div>
  )
}
