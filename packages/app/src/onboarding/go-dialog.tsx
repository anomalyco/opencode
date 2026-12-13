import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { Loader } from "@opencode/ui/loader"
import { For, Match, Show, Switch, type JSX } from "solid-js"
import { GoUpsellHero } from "@/providers/connect/go-upsell-hero"
import { ProviderModelIcon } from "@/providers/models/provider-group"
import type { ModelSelection } from "@/providers/models/selection"
import { useLanguage } from "@/runtime/i18n/language"
import { Track } from "@/usage/dialog"
import { useUsageFormat } from "@/usage/format"
import { goRows } from "@/usage/limits"
import { createGoOnboarding } from "./go-driver"
import type { GoMachineState, GoWorkspace } from "./go-machine"

export type GoOnboardingAction =
  | "start"
  | "close"
  | "cancel"
  | "reopen"
  | "checkAgain"
  | "retry"
  | "switchWorkspace"
  | "viewUsage"
  | "chooseModel"
  | "openSignIn"
  | "copySignIn"

/** Opens the Go dialog: sign-in, checkout in the browser, then "You're on Go". */
export function openGoOnboarding(
  dialog: ReturnType<typeof useDialog>,
  options: { directory?: string; selection?: ModelSelection },
) {
  void dialog.show(() => <DialogGoOnboarding directory={options.directory} selection={options.selection} />)
}

export function DialogGoOnboarding(props: { directory?: string; selection?: ModelSelection }) {
  const go = createGoOnboarding({ directory: props.directory, selection: props.selection })

  return (
    <GoOnboardingView
      state={go.state()}
      signedIn={go.signedIn()}
      signInHelp={go.signInHelp()}
      model={go.model()}
      on={go.act}
    />
  )
}

const TEXT = "text-[13px] font-[440] leading-text-base tracking-[-0.04px] text-v2-text-text-muted"

const STRONG = "text-[13px] font-[530] leading-text-compact tracking-[-0.04px] text-v2-text-text-base"

export function GoOnboardingView(props: {
  state: GoMachineState
  /** The signed-in workspace's name, shown on the intro. */
  signedIn?: string
  /** Set when sign-in's browser didn't open, so the dialog offers the sign-in link. */
  signInHelp?: { copied: boolean }
  /** The selected Go model's name, shown once Go is active. */
  model?: string
  on: (action: GoOnboardingAction) => void
}) {
  const language = useLanguage()
  const name = (workspace: GoWorkspace | undefined) => workspace?.name ?? language.t("usage.workspace.fallback")

  const narrow = <T extends GoMachineState["type"]>(...types: T[]) => {
    const state = props.state

    const matches = (item: GoMachineState): item is Extract<GoMachineState, { type: T }> =>
      types.some((type) => type === item.type)

    return matches(state) ? state : undefined
  }

  const action = (key: Parameters<typeof language.t>[0], value: GoOnboardingAction, contrast?: boolean) => (
    <Button variant={contrast ? "contrast" : "ghost"} data-action={value} onClick={() => props.on(value)}>
      {language.t(key)}
    </Button>
  )

  const waiting = () => !narrow("intro", "failed", "not-admin", "active", "cancelled")

  return (
    <Dialog fit preventBackdropDismiss={waiting()}>
      <div data-component="go-onboarding" data-state={props.state.type} class="flex flex-col self-stretch">
        <Switch>
          <Match when={narrow("intro")}>
            <div class="px-3 pt-3">
              <GoUpsellHero />
            </div>
            <DialogHeader>
              <DialogTitleGroup
                title={language.t("go.onboarding.intro.title")}
                description={language.t("go.onboarding.intro.description")}
              />
            </DialogHeader>
            <DialogBody>
              <ul class="m-0 flex list-none flex-col gap-2 px-4 pb-2">
                <For each={["models", "limits", "keep"] as const}>
                  {(point) => (
                    <li class="flex items-start gap-2">
                      <Icon name="circle-check" class="mt-0.5 shrink-0 text-v2-icon-icon-muted" />
                      <span class={TEXT}>{language.t(`go.onboarding.intro.${point}`)}</span>
                    </li>
                  )}
                </For>
              </ul>
            </DialogBody>
            <DialogFooter>
              {/* Long locales push the hint onto its own line above the buttons instead of cutting it off. */}
              <div class="flex min-w-0 flex-1 flex-wrap items-center justify-end gap-2">
                <span data-slot="go-onboarding-hint" class={`min-w-0 grow break-words ${TEXT}`}>
                  {props.signedIn
                    ? language.t("go.onboarding.intro.signedIn", { workspace: props.signedIn })
                    : language.t("go.onboarding.intro.browser")}
                </span>
                <div class="flex shrink-0 gap-2">
                  {action("go.onboarding.intro.notNow", "close")}
                  {action(
                    props.signedIn ? "go.onboarding.intro.continue" : "go.onboarding.intro.signIn",
                    "start",
                    true,
                  )}
                </div>
              </div>
            </DialogFooter>
          </Match>
          <Match when={narrow("signing-in")}>
            <Waiting
              title={language.t("go.onboarding.signingIn.title")}
              body={language.t(
                props.signInHelp ? "provider.connect.console.browserFailed" : "go.onboarding.signingIn.body",
              )}
              actions={
                <>
                  {action("common.cancel", "cancel")}
                  <Show when={props.signInHelp}>
                    {(help) => (
                      <>
                        {action(
                          help().copied ? "provider.connect.console.linkCopied" : "provider.connect.console.copyLink",
                          "copySignIn",
                        )}
                        {action("provider.connect.console.openBrowserAgain", "openSignIn", true)}
                      </>
                    )}
                  </Show>
                </>
              }
            />
          </Match>
          <Match when={narrow("checking")}>
            <Waiting
              title={language.t("go.onboarding.checking.title")}
              body={language.t("go.onboarding.checking.body")}
              actions={action("common.cancel", "cancel")}
            />
          </Match>
          <Match when={narrow("checkout", "slow", "stalled")}>
            {(state) => (
              <Waiting
                title={language.t("go.onboarding.checkout.title")}
                body={
                  state().type === "checkout"
                    ? language.t("go.onboarding.checkout.body", { workspace: name(state().workspace) })
                    : `${language.t("go.onboarding.checkout.slow", { workspace: name(state().workspace) })} ${language.t("go.onboarding.checkout.notAdmin")}`
                }
                workspace={name(state().workspace)}
                idle={state().type === "stalled"}
                actions={
                  <>
                    {action("common.cancel", "cancel")}
                    {state().type === "stalled"
                      ? action("go.onboarding.checkout.checkAgain", "checkAgain", true)
                      : action("go.onboarding.checkout.reopen", "reopen", true)}
                  </>
                }
              />
            )}
          </Match>
          <Match when={narrow("activating")}>
            {(state) => (
              <Waiting
                title={language.t("go.onboarding.activating.title")}
                body={language.t("go.onboarding.activating.body", { workspace: name(state().workspace) })}
                actions={action("common.cancel", "cancel")}
              />
            )}
          </Match>
          <Match when={narrow("not-admin")}>
            {(state) => (
              <Notice
                title={language.t("go.onboarding.notAdmin.title", { workspace: name(state().workspace) })}
                body={language.t("go.onboarding.notAdmin.body", { workspace: name(state().workspace) })}
                actions={
                  <>
                    {action("go.onboarding.notAdmin.keepFree", "close")}
                    {action("go.onboarding.notAdmin.switch", "switchWorkspace", true)}
                  </>
                }
              />
            )}
          </Match>
          <Match when={narrow("failed")}>
            {(state) => (
              <Notice
                title={language.t("go.onboarding.failed.title")}
                body={language.t("go.onboarding.failed.body", { workspace: name(state().workspace) })}
                actions={
                  <>
                    {action("common.close", "close")}
                    {action("go.onboarding.failed.retry", "retry", true)}
                  </>
                }
              />
            )}
          </Match>
          <Match when={narrow("active")}>
            {(state) => (
              <Active
                state={state()}
                workspace={name(state().workspace)}
                model={props.model}
                actions={
                  <>
                    {action("go.onboarding.active.viewUsage", "viewUsage")}
                    {state().needsModelChoice || !props.model
                      ? action("go.onboarding.active.choose", "chooseModel", true)
                      : action("go.onboarding.active.start", "close", true)}
                  </>
                }
              />
            )}
          </Match>
        </Switch>
      </div>
    </Dialog>
  )
}

function Waiting(props: { title: string; body: string; workspace?: string; idle?: boolean; actions: JSX.Element }) {
  const language = useLanguage()

  return (
    <>
      <DialogHeader>
        <DialogTitleGroup title={props.title} />
      </DialogHeader>
      <DialogBody>
        <div class="flex items-start gap-3 px-4 pb-2">
          <Show when={!props.idle}>
            <span class="flex size-5 shrink-0 items-center justify-center pt-0.5">
              <Loader />
            </span>
          </Show>
          <div class="flex min-w-0 flex-col gap-2">
            <p class={`m-0 ${TEXT}`}>{props.body}</p>
            <Show when={props.workspace}>
              {(workspace) => (
                <span class="flex items-center gap-1.5">
                  <span class={TEXT}>{language.t("go.onboarding.checkout.workspace")}</span>
                  <Badge>{workspace()}</Badge>
                </span>
              )}
            </Show>
          </div>
        </div>
      </DialogBody>
      <DialogFooter>
        <span class="flex-1" />
        {props.actions}
      </DialogFooter>
    </>
  )
}

function Notice(props: { title: string; body: string; actions: JSX.Element }) {
  return (
    <>
      <DialogHeader>
        <DialogTitleGroup title={props.title} />
      </DialogHeader>
      <DialogBody>
        <p class={`m-0 px-4 pb-2 ${TEXT}`}>{props.body}</p>
      </DialogBody>
      <DialogFooter>
        <span class="flex-1" />
        {props.actions}
      </DialogFooter>
    </>
  )
}

function Active(props: {
  state: Extract<GoMachineState, { type: "active" }>
  workspace: string
  model?: string
  actions: JSX.Element
}) {
  const language = useLanguage()
  const format = useUsageFormat()

  return (
    <>
      <DialogHeader>
        <DialogTitleGroup
          title={language.t("go.onboarding.active.title")}
          description={language.t("go.onboarding.active.body", { workspace: props.workspace })}
        />
      </DialogHeader>
      <DialogBody>
        <div class="flex flex-col gap-3 px-3 pb-2">
          <div class="flex items-center gap-3 rounded-lg border-[0.5px] border-v2-border-border-base bg-v2-background-bg-base px-4 py-3">
            <ProviderModelIcon
              provider={{ id: "opencode-go", name: "OpenCode Go" }}
              class="shrink-0 text-v2-icon-icon-base"
            />
            <div class="flex min-w-0 flex-1 flex-col gap-0.5">
              <Show when={!props.state.needsModelChoice && props.model}>
                {(model) => <span class={STRONG}>{model()}</span>}
              </Show>
              <span class={TEXT}>
                {language.t(
                  props.state.needsModelChoice || !props.model
                    ? "go.onboarding.active.chooseBody"
                    : "go.onboarding.active.selected",
                )}
              </span>
            </div>
          </div>
          <Show when={props.state.usage.go}>
            {(go) => (
              <div class="flex flex-col gap-4 rounded-lg border-[0.5px] border-v2-border-border-base bg-v2-background-bg-base px-4 py-4">
                <For each={goRows(go())}>
                  {(row) => (
                    <div data-slot="go-onboarding-meter" class="flex flex-col gap-2">
                      <div class="flex items-center justify-between gap-3">
                        <span class={STRONG}>{language.t(`usage.go.window.${row.window}`)}</span>
                        <span class={`${TEXT} tabular-nums`}>
                          {language.t("usage.go.used", { percent: Math.round(row.percent) })} ·{" "}
                          {language.t("usage.go.resetsIn", { duration: format.duration(row.resetsAt) })}
                        </span>
                      </div>
                      <Track fill={row.percent / 100} reached={row.limited} />
                    </div>
                  )}
                </For>
              </div>
            )}
          </Show>
          <p class={`m-0 px-1 ${TEXT}`}>{language.t("go.onboarding.active.where")}</p>
        </div>
      </DialogBody>
      <DialogFooter>
        <span class="flex-1" />
        {props.actions}
      </DialogFooter>
    </>
  )
}
