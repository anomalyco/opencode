import { createSignal, For, Show } from "solid-js"
import { Feedback, PointerActivationConstraints } from "@dnd-kit/dom"
import { DragDropProvider, PointerSensor, useDraggable, useDroppable } from "@dnd-kit/solid"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection } from "@/runtime/server/registry"
import {
  DEFAULT_ROW_LAYOUT,
  FORM_ITEMS,
  ITEM_FORMS,
  PROJECT_FORMS,
  LANES,
  navigationKey,
  ROW_ITEMS,
  type FormItem,
  type ItemForm,
  type Lane,
  type NavSession,
  type RowItem,
  type RowLayout,
  type Section,
  type SessionRow,
  type Status,
} from "./model"
import { NavigationSessionRow, type NavigationRowContext } from "./row"
import { editLayout, laneOf, moveBefore, moveItem, nudgeItem, resetLayout, sameLayout, setForm } from "./row-layout"

const LOCAL = ServerConnection.Key.make("navigation-preview-local")

const REMOTE = ServerConnection.Key.make("navigation-preview-remote")

/** One row in each state the layout has to read well in, titled by that state. */
const SAMPLES = [
  { id: "working", status: "working", minutes: 0, branch: "dev", running: 2 },
  { id: "approval", status: "approval", minutes: 2, branch: "sidebar-tests", worktree: "opencode-sidebar" },
  { id: "unread", status: "unread", minutes: 14, branch: "dev", server: REMOTE },
  { id: "failed", status: "failed", minutes: 180, branch: "redirects" },
  { id: "pinned", status: "idle", minutes: 1440, branch: "dev", pinned: true },
] satisfies {
  id: string
  status: Status
  minutes: number
  branch?: string
  worktree?: string
  server?: ServerConnection.Key
  running?: number
  pinned?: boolean
}[]

/** A session timeline in outline beside the preview rows: a prompt, the reply's lines and a tool call. */
const TIMELINE = ["user", "92%", "84%", "60%", "tool", "88%", "72%", "user", "90%", "48%"]

const SECTION: Section = {
  id: "preview",
  kind: "main",
  heading: undefined,
  collapsible: false,
  collapsed: false,
  rows: [],
  total: 0,
  more: 0,
  hiddenMark: undefined,
}

const noop = () => {}

const isRowItem = (value: unknown): value is RowItem => ROW_ITEMS.some((item) => item === value)

const isFormItem = (item: RowItem): item is FormItem => FORM_ITEMS.some((entry) => entry === item)

/**
 * The row layout dialog for Row details → Custom: a live preview of real rows above three lanes. Drag an item between
 * lanes, or use its menu (Move to…, Move left/right, and Icon only or Icon and name for Branch and Server). Edits stay
 * in the dialog until Done saves them as Custom; Cancel or closing keeps what was saved. Title stays on a line, and a
 * line left empty doesn't show.
 */
export function NavigationLayoutDialog(props: { layout: RowLayout; onSave: (layout: RowLayout) => void }) {
  const language = useLanguage()

  const dialog = useDialog()

  const [layout, setLayout] = createSignal(props.layout)

  const [dragging, setDragging] = createSignal<RowItem>()

  const [announcement, setAnnouncement] = createSignal("")

  const itemLabel = (item: RowItem) => language.t(`navigation.layout.item.${item}`)

  const laneLabel = (lane: Lane) => language.t(`navigation.layout.lane.${lane}`)

  const update = (change: (layout: RowLayout) => RowLayout) => {
    const current = layout()

    const next = change(current)

    if (next !== current) setLayout(next)
  }

  const save = () => {
    // A stored layout is a store proxy; editLayout hands back a plain copy.
    props.onSave(editLayout({ rowDetails: "custom", rowLayout: layout() }, (copy) => copy).rowLayout)
    dialog.close()
  }

  const move = (item: RowItem, change: (layout: RowLayout) => RowLayout) => {
    update(change)
    setAnnouncement(
      language.t("navigation.layout.moved", { item: itemLabel(item), lane: laneLabel(laneOf(layout(), item)) }),
    )
  }

  const now = Date.now()

  const rows = SAMPLES.map((sample): SessionRow => {
    const session: NavSession = {
      key: navigationKey(sample.server ?? LOCAL, sample.id),
      id: sample.id,
      server: sample.server ?? LOCAL,
      title: language.t(sample.pinned ? "navigation.section.pinned" : `navigation.status.${sample.status}`),
      projectID: undefined,
      directory: "/opencode",
      worktree: "worktree" in sample ? sample.worktree : undefined,
      branch: sample.branch,
      parentID: undefined,
      created: now - sample.minutes * 60_000,
      activity: now - sample.minutes * 60_000,
      archived: false,
      status: sample.status,
      requestSince: sample.status === "approval" ? now - sample.minutes * 60_000 : undefined,
      runSince: sample.status === "working" ? now : undefined,
      muted: false,
    }

    return {
      kind: "session",
      key: session.key,
      session,
      status: sample.status,
      request: sample.status === "approval" ? { key: session.key, kind: "approval", since: now } : undefined,
      depth: 0,
      pinned: !!sample.pinned,
      open: false,
      selected: false,
      group: undefined,
      surfaced: false,
      archived: false,
      runningChildren: "running" in sample ? sample.running : 0,
    }
  })

  const ctx = (): NavigationRowContext => ({
    actions: {
      onOpen: noop,
      onPin: noop,
      onAssignGroup: noop,
      onNewGroup: noop,
      onRename: noop,
      onDelete: noop,
      onCloseDraft: noop,
    },
    groups: [],
    servers: [
      { key: LOCAL, name: "local" },
      { key: REMOTE, name: "devbox" },
    ],
    now,
    layout: layout(),
    narrow: false,
    shortcut: () => undefined,
    remove: noop,
    focusRow: noop,
  })

  return (
    <Dialog size="x-large" fit containerClass="!w-[min(calc(100vw-32px),720px)]">
      <DialogHeader>
        <DialogTitleGroup
          title={language.t("navigation.layout.title")}
          description={language.t("navigation.layout.description")}
        />
      </DialogHeader>
      <DialogBody class="overflow-y-auto">
        {/* The preview gives up height first, so every line stays in view in the dialog's 680px. */}
        <div data-component="navigation-layout-editor" class="flex min-h-0 flex-1 flex-col gap-4 px-4 pb-1">
          <div
            data-slot="navigation-layout-preview"
            role="group"
            aria-label={language.t("navigation.layout.preview")}
            inert
            class="flex min-h-40 overflow-hidden border-x border-v2-border-border-muted bg-v2-background-bg-deep [mask-image:linear-gradient(to_bottom,transparent,black_24px,black_calc(100%-24px),transparent)]"
          >
            <div class="flex w-[280px] shrink-0 flex-col px-[3px] py-4">
              <For each={rows}>{(row) => <NavigationSessionRow ctx={ctx()} row={row} section={SECTION} />}</For>
            </div>
            <div
              aria-hidden="true"
              class="flex min-w-0 flex-1 flex-col gap-3 border-s border-v2-border-border-muted bg-v2-background-bg-base px-5 py-6"
            >
              <For each={TIMELINE}>
                {(block) => (
                  <Show
                    when={block !== "tool" && block !== "user" ? block : undefined}
                    fallback={
                      block === "user" ? (
                        <span class="h-7 w-2/5 self-end rounded-[8px] bg-v2-background-bg-layer-02" />
                      ) : (
                        <span class="h-8 w-full rounded-[6px] border border-v2-border-border-muted" />
                      )
                    }
                  >
                    {(width) => (
                      <span class="h-2 rounded-full bg-v2-background-bg-layer-02" style={{ width: width() }} />
                    )}
                  </Show>
                )}
              </For>
            </div>
          </div>

          <DragDropProvider
            sensors={[
              PointerSensor.configure({
                activationConstraints: [new PointerActivationConstraints.Distance({ value: 4 })],
                preventActivation: (event) =>
                  event.target instanceof Element &&
                  !!event.target.closest('[data-slot="navigation-layout-chip-menu"]'),
              }),
            ]}
            plugins={(defaults) => [
              ...defaults.filter((plugin) => plugin !== Feedback),
              Feedback.configure({ dropAnimation: null }),
            ]}
            onDragStart={(event) => {
              const id = event.operation.source?.id

              if (isRowItem(id)) setDragging(id)
            }}
            onDragEnd={(event) => {
              const item = dragging()

              setDragging(undefined)

              const target = String(event.operation.target?.id ?? "")

              if (event.canceled || !item || target === "") return

              const lane = LANES.find((entry) => `lane:${entry}` === target)

              if (lane) return move(item, (current) => moveBefore(current, item, lane, undefined))

              const before = target.slice("chip:".length)

              if (isRowItem(before)) move(item, (current) => moveBefore(current, item, laneOf(current, before), before))
            }}
          >
            <div
              data-slot="navigation-layout-lanes"
              class="flex flex-col gap-2"
              data-dragging={dragging() ? "" : undefined}
            >
              <For each={LANES}>
                {(lane) => (
                  <LaneView
                    lane={lane}
                    layout={layout()}
                    dragging={dragging()}
                    itemLabel={itemLabel}
                    laneLabel={laneLabel}
                    onMove={(item, to) => move(item, (current) => moveItem(current, item, to))}
                    onNudge={(item, offset) => update((current) => nudgeItem(current, item, offset))}
                    onForm={(item, form) => update((current) => setForm(current, item, form))}
                  />
                )}
              </For>
            </div>
          </DragDropProvider>
          <Show when={!sameLayout(layout(), DEFAULT_ROW_LAYOUT)}>
            <Button
              variant="ghost"
              size="small"
              icon="outline-reset"
              class="ms-[68px] self-start"
              data-action="navigation-layout-reset"
              onClick={() => update(() => resetLayout())}
            >
              {language.t("navigation.layout.reset")}
            </Button>
          </Show>
          <span class="sr-only" aria-live="polite">
            {announcement()}
          </span>
        </div>
      </DialogBody>
      <DialogFooter>
        <Button variant="ghost" onClick={() => dialog.close()}>
          {language.t("common.cancel")}
        </Button>
        <Button variant="contrast" data-action="navigation-layout-done" onClick={save}>
          {language.t("navigation.layout.done")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}

type ChipActions = {
  itemLabel: (item: RowItem) => string
  laneLabel: (lane: Lane) => string
  onMove: (item: RowItem, lane: Lane) => void
  onNudge: (item: RowItem, offset: -1 | 1) => void
  onForm: (item: FormItem, form: ItemForm) => void
}

function LaneView(props: ChipActions & { lane: Lane; layout: RowLayout; dragging: RowItem | undefined }) {
  const language = useLanguage()

  const droppable = useDroppable({
    get id() {
      return `lane:${props.lane}`
    },
    collisionPriority: 1,
    get disabled() {
      return props.lane === "hidden" && props.dragging === "title"
    },
  })

  const items = () => props.layout[props.lane]

  return (
    <div data-slot="navigation-layout-lane" data-lane={props.lane} class="flex items-center gap-3">
      <span class="w-14 shrink-0 text-12-medium text-v2-text-text-muted">{props.laneLabel(props.lane)}</span>
      <div
        ref={droppable.ref}
        role="list"
        aria-label={props.laneLabel(props.lane)}
        data-drop-target={droppable.isDropTarget() ? "" : undefined}
        class="flex min-h-9 min-w-0 flex-1 flex-wrap items-center gap-1.5 rounded-[8px] border border-dashed border-v2-border-border-base p-1.5 data-[drop-target]:border-v2-border-border-focus data-[drop-target]:bg-v2-overlay-simple-overlay-hover"
        classList={{ "border-solid bg-v2-background-bg-base": props.lane !== "hidden" }}
      >
        <For
          each={items()}
          fallback={
            <span class="px-1.5 text-12-regular text-v2-text-text-faint">
              {language.t(props.lane === "hidden" ? "navigation.layout.emptyLane" : "navigation.layout.emptyLine")}
            </span>
          }
        >
          {(item, index) => (
            <Chip
              {...props}
              item={item}
              first={index() === 0}
              last={index() === items().length - 1}
              form={isFormItem(item) ? props.layout.forms[item] : undefined}
            />
          )}
        </For>
      </div>
    </div>
  )
}

function Chip(
  props: ChipActions & {
    item: RowItem
    lane: Lane
    first: boolean
    last: boolean
    form: ItemForm | undefined
    dragging: RowItem | undefined
  },
) {
  const language = useLanguage()

  const draggable = useDraggable({
    get id() {
      return props.item
    },
  })

  // A chip takes drops before itself; the one being dragged follows the pointer, so it takes none. Hidden has no
  // order to show, so its chips take none either and a drop there lands on the lane.
  const droppable = useDroppable({
    get id() {
      return `chip:${props.item}`
    },
    collisionPriority: 2,
    get disabled() {
      return props.dragging === props.item || props.lane === "hidden"
    },
  })

  const label = () => props.itemLabel(props.item)

  const formItem = () => (isFormItem(props.item) ? props.item : undefined)

  return (
    <div
      ref={(element) => {
        draggable.ref(element)
        droppable.ref(element)
      }}
      role="listitem"
      data-slot="navigation-layout-chip"
      data-item={props.item}
      data-dragging={draggable.isDragSource() ? "" : undefined}
      data-drop-target={droppable.isDropTarget() ? "" : undefined}
      class="relative flex h-6 shrink-0 touch-none items-center gap-1 rounded-[6px] border border-v2-border-border-base bg-v2-background-bg-raised ps-1 pe-0.5 text-[12px] leading-4 font-medium text-v2-text-text-base shadow-xs select-none data-[dragging]:z-20 data-[dragging]:shadow-md"
    >
      <Show when={droppable.isDropTarget()}>
        <span
          aria-hidden="true"
          class="absolute -start-[5px] inset-y-0.5 w-0.5 rounded-full bg-v2-border-border-focus"
        />
      </Show>
      <span aria-hidden="true" class="grid shrink-0 grid-cols-2 gap-x-[2px] gap-y-[2.25px] px-0.5">
        <For each={Array.from({ length: 6 })}>{() => <span class="size-[2px] bg-v2-background-bg-layer-04" />}</For>
      </span>
      <span>{label()}</span>
      <Show when={props.form}>
        {(form) => <span class="text-v2-text-text-faint">· {language.t(`navigation.layout.form.${form()}`)}</span>}
      </Show>
      <Show when={props.item === "title"}>
        <span class="text-v2-text-text-faint">· {language.t("navigation.layout.required")}</span>
      </Show>
      <Menu modal={false} gutter={4} placement="bottom-start">
        <Menu.Trigger
          as={IconButton}
          data-slot="navigation-layout-chip-menu"
          variant="ghost-muted"
          size="small"
          class="size-5"
          icon={<Icon name="chevron-down" size="small" />}
          aria-label={language.t("navigation.layout.itemOptions", { item: label() })}
        />
        <Menu.Portal>
          <Menu.Content class="min-w-[180px]">
            <For each={LANES}>
              {(lane) => (
                <Menu.Item
                  data-action={`navigation-layout-move-${lane}`}
                  disabled={lane === props.lane || (lane === "hidden" && props.item === "title")}
                  onSelect={() => props.onMove(props.item, lane)}
                >
                  {language.t(`navigation.layout.moveTo.${lane}`)}
                </Menu.Item>
              )}
            </For>
            <Menu.Separator />
            <Menu.Item disabled={props.first} onSelect={() => props.onNudge(props.item, -1)}>
              {language.t("navigation.layout.moveLeft")}
            </Menu.Item>
            <Menu.Item disabled={props.last} onSelect={() => props.onNudge(props.item, 1)}>
              {language.t("navigation.layout.moveRight")}
            </Menu.Item>
            <Show when={formItem()}>
              {(item) => (
                <>
                  <Menu.Separator />
                  <Menu.RadioGroup
                    value={props.form}
                    onChange={(value) => {
                      const form = ITEM_FORMS.find((entry) => entry === value)

                      if (form) props.onForm(item(), form)
                    }}
                  >
                    <For each={item() === "projectName" ? PROJECT_FORMS : (["icon", "name"] as const)}>
                      {(form) => (
                        <Menu.RadioItem value={form}>{language.t(`navigation.layout.form.${form}`)}</Menu.RadioItem>
                      )}
                    </For>
                  </Menu.RadioGroup>
                </>
              )}
            </Show>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
    </div>
  )
}
