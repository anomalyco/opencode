import { Button } from "@opencode/ui/button"
import type { SessionDecision } from "@opencode/schema/session-decision"
import { createMemo, For, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { InboxDecisionCard, InboxSessionCard, InboxSessionList } from "./inbox"
import { useLanguage } from "@/runtime/i18n/language"

const now = Date.UTC(2026, 10, 29, 12)

const decisions: { id: string; title: string; info: SessionDecision.Decision }[] = [
  {
    id: "acme",
    title: "Acme renewal terms",
    info: {
      kind: "decision",
      priority: 90,
      summary: "Acme wants a 3-year term at 12% off and asks for an answer today.",
      recommendation: "Counter at 8% off with an annual price review.",
      options: [{ label: "Counter at 8%" }, { label: "Accept 12%" }, { label: "Book a call first" }],
      links: [
        { label: "Thread", url: "https://example.com/thread" },
        { label: "Deal", url: "https://example.com/deal" },
      ],
    },
  },
  {
    id: "hire",
    title: "Second AE start date",
    info: {
      kind: "decision",
      priority: 60,
      summary: "The candidate can start Dec 8 or Jan 5.",
      recommendation: "Dec 8, so onboarding lands before the January push.",
      options: [{ label: "Dec 8" }, { label: "Jan 5" }],
    },
  },
  {
    id: "launch",
    title: "Launch post wording",
    info: {
      kind: "decision",
      priority: 20,
      summary: "Two drafts of the changelog post are ready.",
      options: [{ label: "Draft A" }, { label: "Draft B" }, { label: "Rewrite" }],
    },
  },
]

const digest: SessionDecision.Digest = {
  kind: "digest",
  summary: "Rescheduled 2 calls, answered 5 Slack threads, drafted 3 follow-ups.",
}

function DecisionInboxStory(props: { decisionCount: number; width: number; height: number }) {
  const language = useLanguage()

  const [state, setState] = createStore({ answered: new Array<string>(), selected: "acme", action: "" })

  const pending = createMemo(() =>
    decisions.slice(0, props.decisionCount).filter((item) => !state.answered.includes(item.id)),
  )

  const answer = (id: string, index: number) => {
    const item = decisions.find((entry) => entry.id === id)
    const keys = pending().map((entry) => entry.id)
    const next = keys[keys.indexOf(id) + 1] ?? keys[keys.indexOf(id) - 1]

    setState({
      answered: [...state.answered, id],
      selected: next ?? "digest",
      action: `Sent "${item?.info.options?.[index]?.label}" to ${item?.title}`,
    })
  }

  const working = ["Pipeline review prep", "Console pricing page"]

  const sections = [
    {
      id: "decisions",
      get label() {
        return language.t("sidebar.inbox.section.decisions")
      },
      count: 1,
      get badge() {
        return pending().length
      },
      rows: () => (
        <>
          <Show when={pending().length === 0}>
            <div class="px-2 py-1 text-[13px] leading-4 text-v2-text-text-faint">
              {language.t("sidebar.inbox.decisions.zero")}
            </div>
          </Show>
          <For each={pending()}>
            {(item) => (
              <InboxDecisionCard
                directory="/work/opencode"
                title={item.title}
                info={item.info}
                selected={state.selected === item.id}
                onOpen={() => setState("selected", item.id)}
                onAnswer={(index) => answer(item.id, index)}
              />
            )}
          </For>
          <InboxDecisionCard
            directory="/work/opencode"
            info={digest}
            selected={state.selected === "digest"}
            onOpen={() => setState("selected", "digest")}
            onAnswer={() => undefined}
          />
        </>
      ),
    },
    {
      id: "recent",
      get label() {
        return language.t("sidebar.inbox.section.recent")
      },
      count: working.length,
      rows: () => (
        <For each={working}>
          {(title, index) => (
            <InboxSessionCard
              directory="/work/opencode"
              title={title}
              status="ready"
              since={now - (index() + 1) * 30 * 60_000}
              now={now}
              selected={state.selected === title}
              branch="dev"
              worktree={false}
              archived={false}
              onOpen={() => setState("selected", title)}
              onArchive={() => undefined}
              onUnarchive={() => undefined}
              onDelete={() => undefined}
            />
          )}
        </For>
      ),
    },
  ]

  return (
    <div class="flex flex-col gap-3">
      <div
        class="flex min-h-0 flex-col overflow-hidden rounded-[6px] bg-v2-background-bg-deep py-2 ps-[11px] pe-[3px]"
        style={{ width: `${props.width}px`, height: `${props.height}px` }}
      >
        <InboxSessionList
          current={{ count: 0, rows: () => undefined }}
          sections={sections}
          working={{ count: 0, rows: () => undefined, expanded: true, onToggle: () => undefined }}
        />
      </div>
      <div class="flex items-center gap-3 text-[12px] leading-4 text-v2-text-text-muted">
        <Button variant="ghost-muted" size="small" onClick={() => setState({ answered: [], selected: "acme" })}>
          Reset inbox
        </Button>
        <span aria-live="polite">{state.action}</span>
      </div>
      <span class="max-w-[360px] text-[12px] leading-4 text-v2-text-text-muted">
        Focus a row, then press 1-3 to answer or j/k to move. All actions stay local to this story.
      </span>
    </div>
  )
}

export default {
  title: "App/Inbox/Decision inbox",
  id: "app-inbox-decision-inbox",
  render: DecisionInboxStory,
  args: { decisionCount: 3, width: 300, height: 720 },
  argTypes: {
    decisionCount: { control: { type: "range", min: 0, max: 3, step: 1 } },
    width: { control: { type: "range", min: 200, max: 640, step: 8 } },
    height: { control: { type: "range", min: 240, max: 900, step: 20 } },
  },
  parameters: {
    docs: {
      description: {
        component:
          "Decision inbox items in the experimental Inbox sidebar: priority order, numbered answers, the pinned Done for you digest, and inbox zero.",
      },
    },
  },
}

export const Queue = {}

export const InboxZero = { args: { decisionCount: 0 } }
