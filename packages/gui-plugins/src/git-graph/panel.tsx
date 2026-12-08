import { createMemo, createSignal, For, onCleanup, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { createLatest, usePanel, usePlugin, type MountedSession } from "@opencode/plugin/gui"
import type GitGraph from "./index"
import { layoutGraph, type GraphRow } from "./layout"

const PAGE = 50

const MAX = 200

const ROW_HEIGHT = 32

const LANE_WIDTH = 14

const LANE_ORIGIN = 9

type Target = {
  readonly serverID: string
  readonly directory: string
  readonly limit: number
  readonly version: number
}

/**
 * The Git Graph tab: a lane rail and commit rows, with the refs each commit carries and a details pane for the
 * selected commit. Reads only: nothing here writes to the repository.
 */
export default function GitGraphPanel(props: { session: MountedSession }) {
  const ctx = usePlugin<typeof GitGraph>()
  const frame = usePanel()

  const [limit, setLimit] = createSignal(PAGE)
  const [version, setVersion] = createSignal(0)
  const [selected, setSelected] = createSignal<string>()

  const target = createMemo<Target | undefined>(
    () =>
      frame.visible()
        ? {
            serverID: props.session.server.id,
            directory: props.session.directory,
            limit: limit(),
            version: version(),
          }
        : undefined,
    undefined,
    {
      equals: (previous, next) =>
        previous?.serverID === next?.serverID &&
        previous?.directory === next?.directory &&
        previous?.limit === next?.limit &&
        previous?.version === next?.version,
    },
  )

  // The server answers null when the flag or the provider disallows the graph.
  const page = createLatest(target, (value, signal) =>
    props.session.server.client.experimental.vcs
      .graph({ location: { directory: value.directory }, limit: value.limit }, { signal })
      .then((response) => response.data),
  )

  const commits = () => page.latest?.commits ?? []
  const rows = createMemo(() => layoutGraph(commits(), page.latest?.defaultBranch))
  const chosen = createMemo(() => rows().find((row) => row.commit.hash === selected()))

  const refresh = () => setVersion((value) => value + 1)
  const loadMore = () => setLimit((value) => Math.min(MAX, value + PAGE))

  return (
    <div class="flex h-full min-h-0 flex-col bg-v2-background-bg-base" data-slot="session-git-graph">
      <header class="flex shrink-0 items-center gap-2 border-b border-v2-border-border-base px-3 py-2">
        <span class="text-12-medium text-v2-text-text-strong">{ctx.t("tab.title")}</span>
        <div class="flex-1" />
        <button
          type="button"
          class="rounded px-1.5 py-0.5 text-12-medium text-v2-text-text-weak hover:bg-v2-background-bg-hover hover:text-v2-text-text-strong disabled:opacity-50"
          disabled={page.loading}
          onClick={refresh}
        >
          {ctx.t("refresh")}
        </button>
      </header>

      <Show when={page.latest !== null} fallback={<Message title={ctx.t("unsupported")} />}>
        <Show
          when={page.error === undefined}
          fallback={
            <Message title={ctx.t("error.title")} description={ctx.t("error.description")} action={{ label: ctx.t("refresh"), run: refresh }} />
          }
        >
          <Show when={commits().length > 0} fallback={<Show when={!page.loading} fallback={<Message title={ctx.t("loading")} />}><Message title={ctx.t("empty.title")} description={ctx.t("empty.description")} /></Show>}>
            <div class="min-h-0 flex-1 overflow-y-auto" data-scrollable>
              <For each={rows()}>
                {(row) => (
                  <CommitRow
                    row={row}
                    selected={row.commit.hash === selected()}
                    onSelect={() => setSelected(row.commit.hash === selected() ? undefined : row.commit.hash)}
                  />
                )}
              </For>
              <Show when={page.latest?.hasMore && limit() < MAX}>
                <div class="px-3 py-2">
                  <button
                    type="button"
                    class="rounded px-2 py-1 text-12-medium text-v2-text-text-weak hover:bg-v2-background-bg-hover hover:text-v2-text-text-strong"
                    disabled={page.loading}
                    onClick={loadMore}
                  >
                    {ctx.t("load.more")}
                  </button>
                </div>
              </Show>
            </div>
          </Show>
        </Show>
      </Show>

      <Show when={chosen()}>
        {(row) => <CommitDetails row={row()} onClose={() => setSelected(undefined)} />}
      </Show>
    </div>
  )
}

function CommitRow(props: { row: GraphRow; selected: boolean; onSelect: () => void }) {
  const ctx = usePlugin<typeof GitGraph>()
  const row = props.row
  const width = () => row.width * LANE_WIDTH + LANE_ORIGIN
  const x = (lane: number) => LANE_ORIGIN + lane * LANE_WIDTH
  const middle = ROW_HEIGHT / 2

  return (
    <button
      type="button"
      class="flex w-full items-stretch gap-2 px-2 text-left hover:bg-v2-background-bg-hover"
      classList={{ "bg-v2-background-bg-hover": props.selected }}
      style={{ height: `${ROW_HEIGHT}px` }}
      onClick={props.onSelect}
      aria-pressed={props.selected}
    >
      <svg width={width()} height={ROW_HEIGHT} class="shrink-0" aria-hidden="true">
        <For each={row.upper}>
          {(lane) => (
            <line x1={x(lane.lane)} y1={0} x2={x(lane.lane)} y2={middle} class={`git-graph-lane git-graph-color-${lane.color}`} />
          )}
        </For>
        <For each={row.merges}>
          {(lane) => (
            <path
              d={`M ${x(lane.lane)} 0 C ${x(lane.lane)} ${middle - 6}, ${x(row.lane)} ${middle - 6}, ${x(row.lane)} ${middle}`}
              class={`git-graph-lane git-graph-color-${lane.color}`}
            />
          )}
        </For>
        <For each={row.branches}>
          {(lane) => (
            <path
              d={`M ${x(row.lane)} ${middle} C ${x(row.lane)} ${middle + 6}, ${x(lane.lane)} ${middle + 6}, ${x(lane.lane)} ${ROW_HEIGHT}`}
              class={`git-graph-lane git-graph-color-${lane.color}`}
            />
          )}
        </For>
        <For each={row.lower}>
          {(lane) => (
            <line x1={x(lane.lane)} y1={middle} x2={x(lane.lane)} y2={ROW_HEIGHT} class={`git-graph-lane git-graph-color-${lane.color}`} />
          )}
        </For>
        <circle cx={x(row.lane)} cy={middle} r={3} class={`git-graph-node git-graph-color-${row.color}`} />
      </svg>

      <div class="flex min-w-0 flex-1 items-center gap-2">
        <Show when={row.commit.refs.length > 0}>
          <span class="flex shrink-0 items-center gap-1">
            <For each={row.commit.refs}>
              {(ref) => <span class="git-graph-ref" data-kind={ref.kind}>{ref.name}</span>}
            </For>
          </span>
        </Show>
        <span class="min-w-0 flex-1 truncate text-12-regular text-v2-text-text-strong" dir="auto">
          {row.commit.subject || ctx.t("detail.none")}
        </span>
        <span class="shrink-0 text-12-regular text-v2-text-text-weak">{formatDate(row.commit.authoredAtMs)}</span>
      </div>
    </button>
  )
}

function CommitDetails(props: { row: GraphRow; onClose: () => void }) {
  const ctx = usePlugin<typeof GitGraph>()

  return (
    <aside class="relative flex max-h-[40%] shrink-0 flex-col border-t border-v2-border-border-base">
      <div class="min-h-0 flex-1 overflow-y-auto px-3 py-2" data-scrollable>
        <div class="pr-6">
          <p class="text-12-medium text-v2-text-text-strong" dir="auto">
            {props.row.commit.subject}
          </p>
          <Show when={props.row.commit.body}>
            {(body) => (
              <p class="mt-1 whitespace-pre-wrap text-12-regular text-v2-text-text-weak" dir="auto">
                {body()}
              </p>
            )}
          </Show>
        </div>
        <dl class="mt-2 grid grid-cols-[auto_1fr] gap-x-2 gap-y-1 text-12-regular">
          <dt class="text-v2-text-text-weak">{ctx.t("detail.commit")}</dt>
          <dd class="flex min-w-0 items-center gap-1">
            <span class="truncate text-12-mono text-v2-text-text-base" dir="ltr">
              {props.row.commit.hash}
            </span>
            <CopyHash hash={props.row.commit.hash} />
          </dd>
          <Show when={props.row.commit.refs.length > 0}>
            <dt class="text-v2-text-text-weak">{ctx.t("detail.refs")}</dt>
            <dd class="flex min-w-0 flex-wrap items-center gap-1">
              <For each={props.row.commit.refs}>
                {(ref) => <span class="git-graph-ref" data-kind={ref.kind}>{ref.name}</span>}
              </For>
            </dd>
          </Show>
          <dt class="text-v2-text-text-weak">{ctx.t("detail.author")}</dt>
          <dd class="truncate text-v2-text-text-base" dir="auto">{props.row.commit.authorName ?? "—"}</dd>
          <dt class="text-v2-text-text-weak">{ctx.t("detail.date")}</dt>
          <dd class="text-v2-text-text-base">{formatDate(props.row.commit.authoredAtMs, "full")}</dd>
          <Show when={props.row.commit.parents.length > 0}>
            <dt class="text-v2-text-text-weak">{ctx.t("detail.parents")}</dt>
            <dd class="truncate text-12-mono text-v2-text-text-base" dir="ltr">
              {props.row.commit.parents.join(", ")}
            </dd>
          </Show>
        </dl>
      </div>
      {/* Fixed over the scrolling body, at the panel's top-right corner, with a backing so text never shows through. */}
      <div class="absolute right-1.5 top-1.5 rounded-[4px] bg-v2-background-bg-base">
        <IconButton
          variant="ghost-muted"
          size="small"
          aria-label={ctx.t("detail.close")}
          icon={<Icon name="close" />}
          onClick={props.onClose}
        />
      </div>
    </aside>
  )
}

function CopyHash(props: { hash: string }) {
  const ctx = usePlugin<typeof GitGraph>()
  const [copied, setCopied] = createSignal(false)
  let timer: ReturnType<typeof setTimeout> | undefined

  const copy = () => {
    void Promise.try(() => ctx.system.copy(props.hash)).then(
      () => {
        setCopied(true)
        clearTimeout(timer)
        timer = setTimeout(() => setCopied(false), 1500)
      },
      () => setCopied(false),
    )
  }

  onCleanup(() => clearTimeout(timer))

  const label = () => (copied() ? ctx.t("detail.copied") : ctx.t("detail.copyHash"))

  return (
    <IconButton
      variant="ghost-muted"
      size="small"
      aria-label={label()}
      title={label()}
      icon={<Icon name={copied() ? "check" : "copy"} />}
      onClick={copy}
    />
  )
}

function Message(props: { title: string; description?: string; action?: { label: string; run: () => void } }) {
  return (
    <div class="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center">
      <div class="text-12-medium text-v2-text-text-strong">{props.title}</div>
      <Show when={props.description}>
        <div class="text-12-regular text-v2-text-text-weak">{props.description}</div>
      </Show>
      <Show when={props.action}>
        {(action) => (
          <button
            type="button"
            class="rounded px-2 py-1 text-12-medium text-v2-text-text-weak hover:bg-v2-background-bg-hover hover:text-v2-text-text-strong"
            onClick={() => action().run()}
          >
            {action().label}
          </button>
        )}
      </Show>
    </div>
  )
}

const formatDate = (ms: number | null, style: "short" | "full" = "short") => {
  if (ms === null) return "—"
  const date = new Date(ms)

  if (Number.isNaN(date.getTime())) return "—"

  return new Intl.DateTimeFormat(undefined, style === "full" ? { dateStyle: "medium", timeStyle: "short" } : { dateStyle: "medium" }).format(date)
}
