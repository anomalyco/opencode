import { createMemo, createSignal, For, Match, Show, Switch } from "solid-js"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { showToast } from "@opencode/ui/toast"
import { DockPrompt } from "@opencode/session-ui/dock-prompt"
import { SessionAssistantContent } from "@opencode/session-ui/message"
import { createKeyed, usePlugin, type MountedSession } from "@opencode/plugin/gui"
import type Btw from "./index"
import { sideThreadMessages, sideThreadsOf } from "./side"

/** One /btw side thread: its own messages, its pending approval and a follow-up composer. */
export function SideThreadPanel(props: { session: MountedSession; threadID: string }) {
  const ctx = usePlugin<typeof Btw>()
  const data = () => props.session.server.data
  const [draft, setDraft] = createSignal("")
  const [sending, setSending] = createSignal(false)

  createKeyed(
    () => `${props.session.server.id}\n${props.threadID}`,
    () => {
      const sessionID = props.threadID
      void Promise.allSettled([
        data().session.sync(sessionID),
        data().session.message.sync(sessionID),
        // The thread's question may still be queued; its delivery moves it into the messages.
        data().session.pending.sync(sessionID),
        data().session.permission.sync(sessionID),
      ])
    },
  )

  const messages = createMemo(() => sideThreadMessages(data().session.message.list(props.threadID)))

  // Shown until the user dismisses it or a thread has handed work over once.
  const tips = ctx.stores.tips

  const handedOff = createMemo(() =>
    messages().some(
      (message) =>
        message.type === "assistant" &&
        message.content.some((content) => content.type === "tool" && content.name === "handoff"),
    ),
  )

  createKeyed(
    () => handedOff() && tips.value.handoff,
    () =>
      tips.update((draft) => {
        draft.handoff = false
      }),
  )

  const dismissTip = () =>
    tips.update((draft) => {
      draft.handoff = false
    })

  const running = () => data().session.status(props.threadID) === "running"
  const request = () => data().session.permission.list(props.threadID)?.[0]

  const failed = () => showToast({ title: ctx.t("common.requestFailed") })

  const reply = (requestID: string, decision: "once" | "reject") =>
    void props.session.server.client.permission.reply({ sessionID: props.threadID, requestID, decision }).catch(failed)

  const stop = () => void props.session.server.client.session.interrupt({ sessionID: props.threadID }).catch(failed)

  const send = () => {
    const text = draft().trim()

    if (!text || sending()) return
    setSending(true)
    void props.session.server.client.session
      .prompt({ sessionID: props.threadID, text })
      .then(() => setDraft(""), failed)
      .finally(() => setSending(false))
  }

  return (
    <div class="flex h-full min-h-0 flex-col bg-v2-background-bg-base" data-slot="session-btw-panel">
      <div class="min-h-0 flex-1 overflow-y-auto" data-scrollable>
        <div class="flex min-w-0 w-full flex-col gap-4 px-4 pt-6 pb-8 md:px-6">
          <For each={messages()}>
            {(message) => (
              <Switch>
                <Match when={message.type === "user" ? message : undefined}>
                  {(user) => (
                    <div data-component="user-message">
                      <div data-slot="user-message-body">
                        <div data-slot="user-message-text" dir="auto">
                          {user().text}
                        </div>
                      </div>
                    </div>
                  )}
                </Match>
                <Match when={message.type === "assistant" ? message : undefined}>
                  {(assistant) => (
                    <For each={assistant().content}>
                      {(content, index) => (
                        <SessionAssistantContent
                          message={assistant()}
                          content={content}
                          contentID={`${assistant().id}:${index()}`}
                        />
                      )}
                    </For>
                  )}
                </Match>
              </Switch>
            )}
          </For>
          <Show when={running() && !request()}>
            <div
              data-component="session-working"
              role="status"
              class="flex h-9 items-center text-[13px] font-[530] leading-text-compact"
            >
              <TextShimmer text={ctx.t("session.timeline.working")} active />
            </div>
          </Show>
        </div>
      </div>
      <div class="w-full shrink-0 px-3 pb-3">
        <Show when={tips.value.handoff && !request()}>
          <div
            data-slot="session-btw-tip"
            class="mb-2 flex items-start gap-2 rounded-lg bg-v2-background-bg-layer-01 py-2 ps-3 pe-1 text-[12px] leading-4 text-v2-text-text-muted"
          >
            <Icon name="comment" class="mt-px shrink-0" />
            <span class="min-w-0 flex-1 pt-px">{ctx.t("thread.tip")}</span>
            <IconButton
              icon={<Icon name="close" />}
              variant="ghost-muted"
              class="size-6 shrink-0"
              aria-label={ctx.t("thread.tip.dismiss")}
              onClick={dismissTip}
            />
          </div>
        </Show>
        <Show
          when={request()}
          fallback={
            // Styled as the session's own composer, so a follow-up reads like any other prompt.
            <form
              class="relative w-full overflow-clip rounded-xl bg-v2-background-bg-base shadow-[var(--v2-elevation-raised)] [[data-color-scheme=dark]_&]:bg-v2-background-bg-layer-01"
              onSubmit={(event) => {
                event.preventDefault()
                send()
              }}
            >
              <textarea
                rows={1}
                aria-label={ctx.t("thread.followUp")}
                placeholder={ctx.t("thread.followUp")}
                value={draft()}
                onInput={(event) => setDraft(event.currentTarget.value)}
                onKeyDown={(event) => {
                  if (event.key !== "Enter" || event.shiftKey || event.isComposing) return
                  event.preventDefault()
                  send()
                }}
                class="block max-h-[180px] w-full resize-none overflow-y-auto bg-transparent ps-4 pe-4 pt-4 pb-2 text-[13px] font-[440] leading-5 text-v2-text-text-base [field-sizing:content] placeholder:text-v2-text-text-faint focus:outline-none"
              />
              <div class="flex h-11 shrink-0 items-center px-2">
                <span class="ms-2 min-w-0 flex-1 truncate text-[13px] font-[440] leading-5 text-v2-text-text-faint">
                  {ctx.t("thread.label")}
                </span>
                <IconButton
                  type="button"
                  variant="submit"
                  class="size-7 rounded-md p-[6px]"
                  icon={<Icon name={running() ? "stop" : "arrow-up"} />}
                  aria-label={running() ? ctx.t("thread.stop") : ctx.t("thread.send")}
                  disabled={!running() && (sending() || !draft().trim())}
                  onClick={() => (running() ? stop() : send())}
                />
              </div>
            </form>
          }
        >
          {(pending) => (
            <DockPrompt
              kind="permission"
              header={<div class="text-14-medium text-text-strong">{ctx.t("thread.handoff.title")}</div>}
              footer={
                <div class="flex items-center justify-end gap-2">
                  <Button size="small" variant="ghost" onClick={() => reply(pending().id, "reject")}>
                    {ctx.t("thread.handoff.reject")}
                  </Button>
                  <Button size="small" variant="contrast" onClick={() => reply(pending().id, "once")}>
                    {ctx.t("thread.handoff.allow")}
                  </Button>
                </div>
              }
            >
              <div class="text-13-regular text-text-weak">{ctx.t("thread.handoff.description")}</div>
            </DockPrompt>
          )}
        </Show>
      </div>
    </div>
  )
}

/** A session's side threads, newest first, each opening its own tab. */
export function SideThreadsPanel(props: { session: MountedSession; onOpen: (threadID: string) => void }) {
  const ctx = usePlugin<typeof Btw>()
  const data = () => props.session.server.data
  const timefmt = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" })

  // Session events keep the loaded threads current; this loads the ones asked before the window opened.
  createKeyed(
    () => props.session.id && `${props.session.server.id}\n${props.session.id}`,
    () => {
      const sessionID = props.session.id

      if (!sessionID) return
      void props.session.server.client.experimental.session.side
        .list({ sessionID })
        .then((threads) => threads.forEach((thread) => data().session.remember(thread)))
        .catch(() => undefined)
    },
  )

  const threads = createMemo(() => sideThreadsOf(data().session.list(), props.session.id))

  const remove = (threadID: string) =>
    void props.session.server.client.session
      .remove({ sessionID: threadID })
      .catch(() => showToast({ title: ctx.t("common.requestFailed") }))

  return (
    <div class="flex h-full min-h-0 flex-col bg-v2-background-bg-base" data-slot="session-btw-threads">
      <div class="min-h-0 flex-1 overflow-y-auto px-2 py-3" data-scrollable>
        <Show
          when={threads().length > 0}
          fallback={<div class="px-2 text-13-regular text-text-weak">{ctx.t("threads.empty")}</div>}
        >
          <For each={threads()}>
            {(thread) => (
              <div class="group flex items-center gap-2 rounded-md px-2 py-1.5 hover:bg-surface-raised-base-hover">
                <button
                  type="button"
                  class="flex min-w-0 flex-1 flex-col items-start text-left"
                  onClick={() => props.onOpen(thread.id)}
                >
                  <span class="w-full truncate text-13-medium text-text-strong">
                    {thread.title ?? ctx.t("tab.title")}
                  </span>
                  <span class="text-12-regular text-text-weak">
                    {data().session.status(thread.id) === "running"
                      ? ctx.t("session.timeline.working")
                      : timefmt.format(thread.time.created)}
                  </span>
                </button>
                <IconButton
                  icon={<Icon name="trash" />}
                  variant="ghost-muted"
                  aria-label={ctx.t("threads.delete")}
                  onClick={() => remove(thread.id)}
                />
              </div>
            )}
          </For>
        </Show>
      </div>
    </div>
  )
}
