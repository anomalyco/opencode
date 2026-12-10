import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { Loader } from "@opencode/ui/loader"
import { Tooltip } from "@opencode/ui/tooltip"
import { Predicate } from "effect"
import { createMemo, For, Match, Show, Switch, type JSX } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { CodeSurface, CopyPathButton, HighlightedCode } from "./code-block"
import { formatDate, relativeTime, statusLabel, triggerTimeSpan } from "./format"
import type { AutomationItem } from "./model"

export function AutomationListRow(props: {
  entry: AutomationItem
  running: boolean
  selected: boolean
  onSelect: () => void
}) {
  const language = useLanguage()
  const row = () => props.entry.row

  const icon = () => {
    switch (row().action.type) {
      case "shell":
        return "terminal" as const
      case "code":
        return "code" as const
      case "prompt":
        return "speech-bubble" as const
    }
  }

  const dot = () => {
    if (row().lastOutcome === "failed" && row().status !== "done")
      return { tone: "danger" as const, label: language.t("automations.note.failed") }

    if (row().status === "active" && row().trigger.type === "event")
      return { tone: "live" as const, label: language.t("automations.note.live") }
  }

  return (
    <button
      type="button"
      aria-pressed={props.selected}
      data-state={props.selected ? "active" : undefined}
      onClick={props.onSelect}
      class="group flex w-full shrink-0 items-start gap-2 rounded-[6px] px-1.5 py-1.5 text-start text-v2-text-text-muted transition-colors hover:bg-v2-background-bg-layer-01 hover:text-v2-text-text-base focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-v2-border-border-focus data-[state=active]:bg-v2-background-bg-layer-03 data-[state=active]:text-v2-text-text-base"
    >
      <span class="relative inline-flex size-4 shrink-0 items-center justify-center">
        <Show
          when={!props.running}
          fallback={<Loader class="size-3.5 shrink-0" />}
        >
          <Icon
            name={icon()}
            class="shrink-0 text-v2-icon-icon-muted transition-colors group-hover:text-v2-icon-icon-base group-data-[state=active]:text-v2-icon-icon-base"
          />
        </Show>
        <Show when={!props.running && dot()}>
          {(item) => (
            <span
              title={item().label}
              class="pointer-events-none absolute -top-[1px] -end-0.5 size-1.5 rounded-full ring-[1.5px] ring-v2-background-bg-base transition-colors group-hover:ring-v2-background-bg-layer-01 group-data-[state=active]:ring-v2-background-bg-layer-03"
              classList={{
                "bg-v2-state-fg-danger": item().tone === "danger",
                "bg-v2-state-fg-success": item().tone === "live",
              }}
              aria-hidden="true"
            />
          )}
        </Show>
      </span>
      <span class="flex min-w-0 flex-1 flex-col gap-0.5">
        <bdi class="min-w-0 truncate text-[13px] leading-4 font-[440] tracking-[-0.04px]">
          {row().name}
        </bdi>
        <span class="truncate text-[11px] leading-[14px] tracking-[-0.02px] text-v2-text-text-faint transition-colors group-data-[state=active]:text-v2-text-text-muted">
          <bdi>{props.entry.trigger}</bdi>
        </span>
      </span>
      <Show when={props.running ? { label: language.t("automations.status.running") } : dot()}>
        {(item) => <span class="sr-only">{item().label}</span>}
      </Show>
    </button>
  )
}

export function AutomationInspector(props: {
  entry: AutomationItem
  busy: boolean
  running: boolean
  context: string[]
  onTogglePause: () => void
  onRunNow: () => void
  onFixInSession: () => void
  onOpenSession: (id: string) => void
  onDelete: () => void
}) {
  const language = useLanguage()
  const t = language.t
  const row = () => props.entry.row

  const event = createMemo(() => {
    const trigger = row().trigger

    return trigger.type === "event" ? trigger : undefined
  })

  const eventFilterTooltip = createMemo(() => {
    const value = event()?.args

    if (!value) return

    const entries = Object.entries(value)

    if (!entries.length) return

    if (entries.some(([, item]) => Predicate.isObject(item))) return JSON.stringify(value, null, 2)

    return entries.map(([key, item]) => `${key} = ${JSON.stringify(item)}`).join(", ")
  })

  const next = () => (row().status === "active" ? row().nextDueAt : undefined)
  const failed = () => row().lastOutcome === "failed" && row().status !== "done"
  const expired = () => row().status === "done" && row().lastOutcome === "expired"
  const scheduleSpan = createMemo(() => triggerTimeSpan(row(), props.entry.trigger))

  // Takes accessors: `Show` keeps its children when the selection moves to another automation.
  const link = (id: () => string, name: () => string) => (
    <button
      type="button"
      onClick={() => props.onOpenSession(id())}
      class="inline max-w-full text-start font-[530] text-v2-text-text-base underline decoration-v2-border-border-strong underline-offset-[3px] hover:decoration-current"
    >
      <bdi>{name()}</bdi>
    </button>
  )

  const action = () => {
    const value = row().action

    switch (value.type) {
      case "prompt": {
        const session = value.to.session

        return {
          type: "prompt" as const,
          summary: session
            ? language.rich("automations.do.prompt", {
                session: link(
                  () => session,
                  () => props.entry.recipient ?? t("automations.session.unknown"),
                ),
              })
            : t("automations.do.subagent", { agent: value.to.subagent ?? "" }),
          body: value.prompt,
        }
      }

      case "code":
        return {
          type: "code" as const,
          summary: language.rich("automations.do.code", {
            token: (
              <code class="rounded-[4px] border-[0.5px] border-v2-border-border-base bg-v2-background-bg-layer-01 px-1 py-px font-mono text-[11.5px] text-v2-text-text-base">
                send
              </code>
            ),
          }),
          body: value.code,
          args: value.args === undefined ? undefined : JSON.stringify(value.args, null, 2),
        }

      case "shell":
        return {
          type: "shell" as const,
          summary: t("automations.do.shell"),
          body: value.command,
        }
    }
  }

  const timeWithZone = (text: () => string) => (
    <Tooltip placement="top" value={row().tz} class="!inline-flex">
      <span class="cursor-default text-v2-text-text-base underline decoration-dotted decoration-v2-border-border-strong underline-offset-[3px]">
        {text()}
      </span>
    </Tooltip>
  )

  const relativeWithDate = (at: () => number) => (
    <time>{relativeTime(at(), language)}</time>
  )

  const live = () => row().status === "active" && !!event()

  const headerStatus = () => {
    if (props.running) return t("automations.status.running")

    if (failed()) return t("automations.note.failed")

    if (expired() && row().expires)
      return language.rich("automations.endedOn", {
        date: timeWithZone(() => formatDate(row().expires!, row().tz, language)),
      })

    if (live()) return t("automations.note.live")

    if (row().status === "paused") return t("automations.status.paused")

    return statusLabel(row(), t)
  }

  const scheduleInline = () => {
    const span = scheduleSpan()

    if (!span) return <bdi>{props.entry.trigger}</bdi>

    return (
      <bdi>
        {span.before}
        {timeWithZone(() => span.time)}
        {span.after}
      </bdi>
    )
  }

  return (
    <article class="flex w-full flex-col gap-7">
      {/* Header: 15px title + 13px status & inline schedule/trigger with divider */}
      <header class="flex items-start justify-between gap-6 border-b-[0.5px] border-v2-border-border-base pb-6">
        <div class="min-w-0 flex-1">
          <h2
            dir="auto"
            class="truncate text-[15px] leading-5 font-[560] tracking-[-0.13px] text-v2-text-text-base"
          >
            {row().name}
          </h2>
          <p class="mt-1 flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-[13px] leading-5 font-[440] tracking-[-0.04px] text-v2-text-text-muted">
            <span
              aria-live="polite"
              classList={{
                "inline-flex items-center gap-1.5 text-v2-text-text-base": props.running,
                "inline-flex items-center gap-1.5 text-v2-state-fg-danger": failed() && !props.running,
                "inline-flex items-center gap-1.5 text-v2-state-fg-success": live() && !failed(),
                "text-v2-text-text-base": row().status === "active" && !live() && !failed() && !props.running,
              }}
            >
              <Show
                when={props.running}
                fallback={
                  <Show when={failed() || live()}>
                    <span class="size-1.5 shrink-0 rounded-full bg-current" aria-hidden="true" />
                  </Show>
                }
              >
                <Loader class="size-3 shrink-0 self-center" />
              </Show>
              {headerStatus()}
            </span>
            <span class="text-v2-text-text-faint">·</span>
            <Show
              when={!event()}
              fallback={
                <Show
                  when={eventFilterTooltip()}
                  fallback={<bdi class="break-words">{props.entry.trigger}</bdi>}
                >
                  {(filter) => (
                    <Tooltip
                      placement="top"
                      value={<span class="font-mono text-[11px]">{filter()}</span>}
                      class="!inline-flex"
                    >
                      <bdi class="cursor-default break-words text-v2-text-text-base underline decoration-dotted decoration-v2-border-border-strong underline-offset-[3px]">
                        {props.entry.trigger}
                      </bdi>
                    </Tooltip>
                  )}
                </Show>
              }
            >
              <span>{scheduleInline()}</span>
            </Show>
            <Show when={props.context.length > 0}>
              <span class="text-v2-text-text-faint">·</span>
              <Parts items={props.context} />
            </Show>
          </p>
        </div>

        <div class="flex shrink-0 items-center gap-2">
          <Show when={row().status === "active" && !event()}>
            <Show
              when={props.running}
              fallback={
                <Button type="button" variant="neutral" size="small" disabled={props.busy} onClick={props.onRunNow}>
                  {t("automations.action.runNow")}
                </Button>
              }
            >
              <Button type="button" variant="loading" size="small" class="!ps-1.5">
                <Loader class="size-3.5 shrink-0" />
                {t("automations.action.running")}
              </Button>
            </Show>
          </Show>
          <Show when={row().status !== "done"}>
            <Button type="button" variant="neutral" size="small" disabled={props.busy} onClick={props.onTogglePause}>
              {t(row().status === "paused" ? "automations.action.resume" : "automations.action.pause")}
            </Button>
          </Show>
          <Button type="button" variant="danger" size="small" disabled={props.busy} onClick={props.onDelete}>
            {t("automations.delete.button")}
          </Button>
        </div>
      </header>

      {/* Calm neutral failure card */}
      <Show when={failed()}>
        <div
          role="alert"
          class="flex items-start justify-between gap-4 rounded-[8px] bg-v2-background-bg-layer-01 px-4 py-3.5 shadow-[inset_0_0_0_0.5px_var(--v2-border-border-muted)]"
        >
          <div class="min-w-0 flex-1 text-[13px] leading-5 tracking-[-0.04px]">
              <div class="font-[530] text-v2-state-fg-danger">
                {row().status === "paused" ? statusLabel(row(), t) : t("automations.lastRunFailed")}
                <Show when={row().lastRunAt}>
                  {(at) => (
                    <span class="font-[440] text-v2-text-text-muted"> · {relativeTime(at(), language)}</span>
                  )}
                </Show>
              </div>
              <Show when={row().lastOutput}>
                {(output) => (
                  <pre
                    data-scrollable
                    dir="ltr"
                    class="m-0 mt-1.5 max-h-32 overflow-auto whitespace-pre-wrap break-words font-mono text-[12px] leading-5 text-v2-text-text-muted select-text"
                  >
                    {output()}
                  </pre>
                )}
              </Show>
          </div>

          <div class="flex shrink-0 items-center gap-2">
            <Button type="button" variant="neutral" size="small" onClick={props.onFixInSession}>
              {t("automations.action.fixInSession")}
            </Button>
            <Show when={row().status === "paused"}>
              <Button type="button" variant="neutral" size="small" disabled={props.busy} onClick={props.onTogglePause}>
                {t("automations.action.resume")}
              </Button>
            </Show>
          </div>
        </div>
      </Show>

      {/* Action section — single label */}
      <SubjectSection title={t("automations.action")} description={action().summary}>
        <CodeSurface copyText={action().body}>
          <Switch>
            <Match when={action().type === "prompt"}>
              <div
                data-scrollable
                dir="auto"
                class="max-h-64 overflow-auto whitespace-pre-wrap break-words px-3.5 py-[10px] pe-10 text-[13px] leading-5 text-v2-text-text-base select-text"
              >
                {action().body}
              </div>
            </Match>

            <Match when={action().type === "shell"}>
              <pre
                data-scrollable
                dir="ltr"
                class="m-0 max-h-64 overflow-auto whitespace-pre-wrap break-words px-3.5 py-[10px] pe-10 font-mono text-[13px] leading-5 font-[440] tracking-[-0.04px] text-v2-text-text-base select-text"
              >
                {action().body}
              </pre>
            </Match>

            <Match when={action().type === "code"}>
              <HighlightedCode code={action().body} lang="javascript" />
            </Match>
          </Switch>
        </CodeSurface>
      </SubjectSection>

      {/* Arguments section (separate from Code Mode block) */}
      <Show when={action().args}>
        {(argsJson) => (
          <SubjectSection title={t("automations.args")} description={t("automations.argsHint")}>
            <CodeSurface copyText={argsJson()}>
              <HighlightedCode code={argsJson()} lang="json" />
            </CodeSurface>
          </SubjectSection>
        )}
      </Show>

      {/* Last output (shown only when there's output and not already in the failure card) */}
      <Show when={!failed() ? row().lastOutput : undefined}>
        {(output) => (
          <SubjectSection
            title={t("automations.lastOutput")}
            description={
              <Show when={row().lastRunAt}>
                {(at) => (
                  <span class="inline-flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                    <span>{relativeWithDate(at)}</span>
                    <span class="text-v2-text-text-faint">·</span>
                    <span>{timeWithZone(() => formatDate(at(), row().tz, language))}</span>
                  </span>
                )}
              </Show>
            }
          >
            <CodeSurface copyText={output()}>
              <pre
                data-scrollable
                dir="ltr"
                class="m-0 max-h-56 overflow-auto whitespace-pre-wrap break-words px-3.5 py-[10px] pe-10 font-mono text-[12px] leading-5 text-v2-text-text-base select-text"
              >
                {output()}
              </pre>
            </CodeSurface>
          </SubjectSection>
        )}
      </Show>

      {/* Quiet footer metadata */}
      <dl class="grid grid-cols-[88px_minmax(0,1fr)] items-baseline gap-x-4 gap-y-1.5 border-t-[0.5px] border-v2-border-border-base pt-5 text-[12px] leading-5">
        <Show when={next()}>
          {(at) => (
            <>
              <dt class="text-v2-text-text-faint">{t("automations.nextRunLabel")}</dt>
              <dd class="min-w-0 text-v2-text-text-muted">
                <span>{relativeWithDate(at)}</span>
                <span class="text-v2-text-text-faint"> · </span>
                <span>{timeWithZone(() => formatDate(at(), row().tz, language))}</span>
              </dd>
            </>
          )}
        </Show>

        <dt class="text-v2-text-text-faint">{t("automations.folder")}</dt>
        <dd class="min-w-0">
          <CopyPathButton path={row().directory} />
        </dd>

        <Show when={row().sessionID && props.entry.creator}>
          {(name) => (
            <>
              <dt class="text-v2-text-text-faint">{t("automations.creator")}</dt>
              <dd class="min-w-0">{link(() => row().sessionID!, name)}</dd>
            </>
          )}
        </Show>

        <Show when={row().expires && row().status !== "done"}>
          <dt class="text-v2-text-text-faint">{t("automations.expires")}</dt>
          <dd class="min-w-0 text-v2-text-text-muted">
            {timeWithZone(() => formatDate(row().expires!, row().tz, language))}
          </dd>
        </Show>
      </dl>
    </article>
  )
}

function SubjectSection(props: { title: JSX.Element; description?: JSX.Element; children?: JSX.Element }) {
  return (
    <section class="flex flex-col gap-2.5">
      <div class="flex flex-col">
        <h3 class="text-[13px] leading-5 font-[530] tracking-[-0.04px] text-v2-text-text-base">{props.title}</h3>
        <Show when={props.description}>
          {(description) => (
            <div class="text-[13px] leading-5 font-[440] tracking-[-0.04px] text-v2-text-text-muted">
              {description()}
            </div>
          )}
        </Show>
      </div>
      {props.children}
    </section>
  )
}

function Parts(props: { items: string[] }) {
  return (
    <For each={props.items}>
      {(item, index) => (
        <>
          <Show when={index() > 0}> · </Show>
          <bdi>{item}</bdi>
        </>
      )}
    </For>
  )
}
