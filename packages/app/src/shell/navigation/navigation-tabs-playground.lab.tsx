import { createEffect, createMemo, createSignal, For, Show } from "solid-js"
import { LAB_DIRECTORY } from "@/lab/dialog-runtime"
import type { LabArgs } from "@/lab/catalog"
import { ServerConnection } from "@/runtime/server/registry"
import { useLanguage } from "@/runtime/i18n/language"
import { useSettings } from "@/settings/model"
import { useCommand } from "@/shell/commands/command"
import { useLayout } from "@/shell/state/layout"
import { useTabs, type Tab } from "@/shell/tabs/tabs"
import { PinsProvider } from "@/shell/titlebar/pinned-area"
import { RecentlyClosedTabsMenu } from "@/shell/titlebar/recently-closed-tabs-menu"
import { createRouteTabSync } from "@/shell/titlebar/route-sync"
import { SidebarAction, useSidebarHomeLabel } from "@/shell/titlebar/sidebar-action"
import { createNavigationGroups } from "./groups"
import { DEFAULT_NAVIGATION, type NavigationSettings } from "./model"
import {
  arg,
  BUILD_SERVER,
  changedKnobs,
  choiceArg,
  FIXTURES,
  flag,
  HEADERS,
  knobArgs,
  knobArgTypes,
  knobCss,
  knobReport,
  local,
  pick,
  PlaygroundWindow,
  PREVIEW_ARG_TYPES,
  PREVIEW_ARGS,
  PROJECT_COLOR_KEYS,
  PROJECT_COLOR_LABELS,
  readFrame,
  SELECTED,
  SIDEBAR_KNOBS,
  SidebarFrame,
  Toolbar,
  type Frame,
  type Header,
  type Knob,
  type ProjectColors,
} from "./playground-kit"
import { createNavigationGroupsPrune, createNavigationWindow, NavigationAnnouncer } from "./sidebar"
import { NavigationTabs } from "./tabs"

/*
 * A workbench for the New navigation sidebar in Tabs mode, beside the Sidebar playground for Sessions mode. Each
 * preview is its own app runtime rendering the production sidebar: the shell's sidebar markup, the header and actions
 * `titlebar.tsx` shows in Tabs mode, and `NavigationTabs` over the window's open tabs, pins and groups. Only the
 * servers are fixtures (see `playground-kit.tsx`). "Copy for agent" writes what changed, with where each value lives.
 */

const ACTION = ['[data-slot="vertical-tabs-mount"] [data-titlebar-tab-action]']

const PINNED = '[data-component="pinned-area"][data-orientation="vertical"]'

const PINNED_HEADING = [`${PINNED} > div:first-child`]

const GROUP = '[data-tab-group][data-orientation="vertical"]'

const GROUP_NAME = ['[data-slot="tab-group-name"]']

const TAB = ['[data-slot="vertical-tabs"] [data-titlebar-tab]']

const TITLE = ['[data-slot="vertical-tabs"] [data-slot="tab-link"]']

export const TABS_KNOBS: Knob[] = [
  ...SIDEBAR_KNOBS,
  {
    id: "actionHeight",
    group: "Top actions",
    label: "Height",
    scale: "space",
    ships: "7",
    source: "sidebar-action.tsx `SidebarAction` and recently-closed-tabs-menu.tsx `vertical-tabs-new-session` `h-7`",
    selectors: ACTION,
    declare: (v) => ({ height: v }),
  },
  {
    id: "actionPadX",
    group: "Top actions",
    label: "Padding inline",
    scale: "space",
    ships: "2",
    source: "sidebar-action.tsx `SidebarAction` and recently-closed-tabs-menu.tsx `vertical-tabs-new-session` `px-2`",
    selectors: ACTION,
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "actionIconGap",
    group: "Top actions",
    label: "Icon to label",
    scale: "space",
    ships: "2",
    source: "sidebar-action.tsx `SidebarAction` and recently-closed-tabs-menu.tsx `vertical-tabs-new-session` `gap-2`",
    selectors: ACTION,
    declare: (v) => ({ gap: v }),
  },
  {
    id: "actionSize",
    group: "Top actions",
    label: "Font size",
    scale: "font",
    ships: "13px",
    source:
      "sidebar-action.tsx `SidebarAction` and recently-closed-tabs-menu.tsx `vertical-tabs-new-session` `text-[13px]`",
    selectors: ACTION,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "actionColor",
    group: "Top actions",
    label: "Color",
    scale: "color",
    ships: "faint",
    source:
      "sidebar-action.tsx `SidebarAction` and recently-closed-tabs-menu.tsx `vertical-tabs-new-session` `text-v2-text-text-faint`",
    selectors: ACTION.map((selector) => `${selector}:not(:hover, [data-state="pressed"])`),
    declare: (v) => ({ color: v }),
  },
  {
    id: "actionGap",
    group: "Top actions",
    label: "Gap between",
    scale: "space",
    ships: "3px",
    source: "titlebar.tsx actions column `flex w-full shrink-0 flex-col gap-[3px]`",
    selectors: ['[data-slot="sidebar-header"] + div'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "listTop",
    group: "Top actions",
    label: "Space below",
    scale: "space",
    ships: "4",
    source: "titlebar.tsx spacer under the actions `h-4 w-full shrink-0`",
    selectors: ['[data-slot="sidebar-header"] + div + div[aria-hidden="true"]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "pinnedGap",
    group: "Pinned",
    label: "Gap between rows",
    scale: "space",
    ships: "3px",
    source: "pinned-area.tsx `PinnedArea` `w-full flex-col gap-[3px]`",
    selectors: [PINNED],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "pinnedHeadingHeight",
    group: "Pinned",
    label: "Heading height",
    scale: "space",
    ships: "6",
    source: "pinned-area.tsx `SectionLabel` `flex h-6 shrink-0`",
    selectors: PINNED_HEADING,
    declare: (v) => ({ height: v }),
  },
  {
    id: "pinnedHeadingStart",
    group: "Pinned",
    label: "Heading padding inline",
    scale: "space",
    ships: "2",
    source: "pinned-area.tsx `SectionLabel` `px-2`",
    selectors: PINNED_HEADING,
    declare: (v) => ({ "padding-inline": v }),
  },
  {
    id: "pinnedHeadingSize",
    group: "Pinned",
    label: "Heading font size",
    scale: "font",
    ships: "13px",
    source: "pinned-area.tsx `SectionLabel` `text-[13px]`",
    selectors: PINNED_HEADING,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "pinnedHeadingWeight",
    group: "Pinned",
    label: "Heading weight",
    scale: "weight",
    ships: "medium",
    source: "pinned-area.tsx `SectionLabel` `font-medium`",
    selectors: PINNED_HEADING,
    declare: (v) => ({ "font-weight": v }),
  },
  {
    id: "pinnedHeadingColor",
    group: "Pinned",
    label: "Heading color",
    scale: "color",
    ships: "muted",
    source: "pinned-area.tsx `SectionLabel` `text-v2-text-text-muted`",
    selectors: PINNED_HEADING,
    declare: (v) => ({ color: v }),
  },
  {
    id: "pinnedDivider",
    group: "Pinned",
    label: "Space around the divider",
    scale: "space",
    ships: "3",
    source: "pinned-area.tsx divider before the tabs `mx-2 my-3 h-px`",
    selectors: [`${PINNED} > [role="separator"]`],
    declare: (v) => ({ "margin-block": v }),
  },
  {
    id: "groupHeight",
    group: "Groups",
    label: "Heading height",
    scale: "space",
    ships: "26px",
    source: 'tab-groups.css `[data-tab-group-header][data-orientation="vertical"]` `height: 26px`',
    selectors: ['[data-tab-group-header][data-orientation="vertical"]'],
    declare: (v) => ({ height: v }),
  },
  {
    id: "groupIconGap",
    group: "Groups",
    label: "Square to name",
    scale: "space",
    ships: "1.5",
    source: "tabs.tsx `GroupHeader` `flex h-full min-w-0 flex-1 items-center gap-1.5`",
    selectors: ['[data-tab-group-header][data-orientation="vertical"] > button:first-child'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "groupSquare",
    group: "Groups",
    label: "Square size",
    scale: "space",
    ships: "2.5",
    source: 'pinned-area.css `[data-slot="pinned-group-rect"]` `width: 10px`',
    selectors: ['[data-tab-group-header] [data-slot="pinned-group-rect"]'],
    declare: (v) => ({ width: v, height: v }),
  },
  {
    id: "groupNameSize",
    group: "Groups",
    label: "Name font size",
    scale: "font",
    ships: "13px",
    source: "tabs.tsx `tab-group-name` `text-[13px]`",
    selectors: GROUP_NAME,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "groupNameWeight",
    group: "Groups",
    label: "Name weight",
    scale: "weight",
    ships: "medium",
    source: "tabs.tsx `tab-group-name` `font-medium`",
    selectors: GROUP_NAME,
    declare: (v) => ({ "font-weight": v }),
  },
  {
    id: "groupNameColor",
    group: "Groups",
    label: "Name color",
    scale: "color",
    ships: "muted",
    source: "tabs.tsx `tab-group-name` `text-v2-text-text-muted`",
    selectors: GROUP_NAME,
    declare: (v) => ({ color: v }),
  },
  {
    id: "groupBefore",
    group: "Groups",
    label: "Space before a group",
    scale: "space",
    ships: "0.5",
    source: 'tab-groups.css `[data-tab-group][data-orientation="vertical"]` `margin-block: 2px`',
    selectors: [`${GROUP}:not(:first-child)`],
    declare: (v) => ({ "margin-block-start": v }),
  },
  {
    id: "groupAfter",
    group: "Groups",
    label: "Space after a group",
    scale: "space",
    ships: "0.5",
    source: 'tab-groups.css `[data-tab-group][data-orientation="vertical"]` `margin-block: 2px`',
    selectors: [`${GROUP}:not(:last-child)`],
    declare: (v) => ({ "margin-block-end": v }),
  },
  {
    id: "groupItemsGap",
    group: "Groups",
    label: "Gap between tabs",
    scale: "space",
    ships: "0.5",
    source: "tab-groups.css `> [data-tab-group-items]` `gap: 2px`",
    selectors: [`${GROUP} > [data-tab-group-items]`],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "groupIndent",
    group: "Groups",
    label: "Tab indent",
    scale: "space",
    ships: "4",
    source: "tab-groups.css `> [data-tab-group-items]` `padding-inline-start: 16px`",
    selectors: [`${GROUP} > [data-tab-group-items]`],
    declare: (v) => ({ "padding-inline-start": v }),
  },
  {
    id: "groupRail",
    group: "Groups",
    label: "Rail inset",
    scale: "space",
    ships: "2",
    source: "tab-groups.css `> [data-tab-group-items]::before` `inset-inline-start: 8px`",
    selectors: [`${GROUP} > [data-tab-group-items]::before`],
    declare: (v) => ({ "inset-inline-start": v }),
  },
  {
    id: "rowGap",
    group: "Tabs",
    label: "Gap between tabs",
    scale: "space",
    ships: "3px",
    source:
      'tab-nav.css `[data-slot="vertical-tabs-sidebar"] [data-titlebar-tab-list][data-orientation="vertical"]` `gap: 3px`',
    selectors: ['[data-titlebar-tab-list][data-orientation="vertical"]'],
    declare: (v) => ({ gap: v }),
  },
  {
    id: "rowHeight",
    group: "Tabs",
    label: "Height",
    scale: "space",
    ships: "7",
    source: "tab-nav.tsx `TabNavItem` and `DraftTabItem` `h-7`",
    selectors: TAB,
    declare: (v) => ({ height: v }),
  },
  {
    id: "rowPadX",
    group: "Tabs",
    label: "Padding inline",
    scale: "space",
    ships: "2",
    source: "tab-nav.css `--tab-link-inset: 8px`",
    selectors: TAB,
    declare: (v) => ({ "--tab-link-inset": v }),
  },
  {
    id: "rowIconGap",
    group: "Tabs",
    label: "Icon to title",
    scale: "space",
    ships: "2",
    source: 'tab-nav.css `[data-slot="vertical-tabs-sidebar"] [data-titlebar-tab-link]` `column-gap: 8px`',
    selectors: ['[data-slot="vertical-tabs"] [data-titlebar-tab-link]'],
    declare: (v) => ({ "column-gap": v }),
  },
  {
    id: "rowRadius",
    group: "Tabs",
    label: "Corner radius",
    scale: "radius",
    ships: "6px",
    source: "tab-nav.tsx `TabNavItem` `rounded-[6px]`",
    selectors: TAB,
    declare: (v) => ({ "border-radius": v }),
  },
  {
    id: "titleSize",
    group: "Tabs",
    label: "Title font size",
    scale: "font",
    ships: "13px",
    source: "tab-nav.tsx `tab-link` `text-[13px]`",
    selectors: TITLE,
    declare: (v) => ({ "font-size": v }),
  },
  {
    id: "titleWeight",
    group: "Tabs",
    label: "Title weight",
    scale: "weight",
    ships: "medium",
    source: "tab-nav.tsx `tab-link` `font-medium`",
    selectors: TITLE,
    declare: (v) => ({ "font-weight": v }),
  },
  {
    id: "titleColor",
    group: "Tabs",
    label: "Title color",
    scale: "color",
    ships: "faint",
    source: "tab-nav.tsx `tab-link` `text-v2-text-text-faint`",
    selectors: ['[data-slot="vertical-tabs"] [data-titlebar-tab]:not([data-active="true"]) [data-slot="tab-link"]'],
    declare: (v) => ({ color: v }),
  },
  {
    id: "activeTitleColor",
    group: "Tabs",
    label: "Current tab title color",
    scale: "color",
    ships: "base",
    source: "tab-nav.tsx `tab-link` `group-data-[active='true']:text-v2-text-text-base`",
    selectors: ['[data-slot="vertical-tabs"] [data-titlebar-tab][data-active="true"] [data-slot="tab-link"]'],
    declare: (v) => ({ color: v }),
  },
  {
    id: "dotSize",
    group: "Tabs",
    label: "Status dot",
    scale: "space",
    ships: "7px",
    source: 'tab-nav.css `[data-slot="tab-status-dot"], [data-slot="tab-avatar-unread-dot"]` `width: 7px`',
    selectors: ['[data-titlebar-tab] :is([data-slot="tab-status-dot"], [data-slot="tab-avatar-unread-dot"])'],
    declare: (v) => ({ width: v, height: v }),
  },
  {
    id: "closeSize",
    group: "Hover actions",
    label: "Close button size",
    scale: "space",
    ships: "5",
    source: 'tab-nav.css `[data-titlebar-tab] [data-slot="tab-close"]` `height: 20px`',
    selectors: ['[data-titlebar-tab] [data-slot="tab-close"]'],
    declare: (v) => ({ width: v, height: v }),
  },
]

const COMPARES = { single: "One", header: "Web and macOS window" } as const

type Compare = keyof typeof COMPARES

const COMPARE_KEYS: Compare[] = ["single", "header"]

const OPEN_TABS = ["3", "6", "10", "all"] as const

const OPEN_TAB_LABELS = { "3": "3", "6": "6", "10": "10", all: "All" }

const ARG_TYPES = {
  compare: choiceArg("Previews", "Compare", COMPARE_KEYS, COMPARES),
  ...PREVIEW_ARG_TYPES,
  servers: arg("Data", "Two servers"),
  drafts: arg("Data", "Draft"),
  pins: arg("Data", "Pinned session"),
  groups: arg("Data", "A group you made"),
  collapsed: arg("Data", "Group collapsed", {
    description: "A collapsed group still shows the current tab when it is one of its own.",
  }),
  projectColors: choiceArg("Data", "Project colours", PROJECT_COLOR_KEYS, PROJECT_COLOR_LABELS, "none"),
  openTabs: {
    ...choiceArg("Data", "Open tabs", OPEN_TABS, OPEN_TAB_LABELS),
    description: "Sessions open as tabs, newest first, besides the draft and the selected one.",
  },
  ...knobArgTypes(TABS_KNOBS),
}

const ARGS: LabArgs = {
  compare: "single",
  ...PREVIEW_ARGS,
  servers: true,
  drafts: true,
  pins: true,
  groups: true,
  collapsed: false,
  projectColors: "none",
  openTabs: "6",
  ...knobArgs(TABS_KNOBS),
}

function report(args: LabArgs) {
  const knobs = knobReport(TABS_KNOBS, args)

  if (!knobs) return ""

  return [
    "New navigation Tabs mode sidebar changes from the Lab playground (App/Navigation/Tabs playground).",
    knobs,
  ].join("\n\n")
}

type World = {
  seed: number
  servers: boolean
  drafts: boolean
  pins: boolean
  groups: boolean
  collapsed: boolean
  colors: ProjectColors
  openTabs: (typeof OPEN_TABS)[number]
}

function Workbench(props: { args: LabArgs }) {
  const [seed, setSeed] = createSignal(0)

  const frame = createMemo(() => readFrame(props.args))

  const compare = () => pick(props.args.compare, COMPARE_KEYS, "single")

  const world = createMemo(
    (): World => ({
      seed: seed(),
      servers: flag(props.args.servers),
      drafts: flag(props.args.drafts),
      pins: flag(props.args.pins),
      groups: flag(props.args.groups),
      collapsed: flag(props.args.collapsed),
      colors: pick(props.args.projectColors, PROJECT_COLOR_KEYS, "none"),
      openTabs: pick(props.args.openTabs, OPEN_TABS, "6"),
    }),
    undefined,
    { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) },
  )

  const headers = (): Header[] => (compare() === "header" ? ["web", "mac"] : [frame().header])

  return (
    <div class="flex size-full min-h-0 flex-col overflow-auto bg-v2-background-bg-base text-[12px] leading-4 text-v2-text-text-muted">
      <style>{knobCss(TABS_KNOBS, props.args, true)}</style>
      <Toolbar
        changes={changedKnobs(TABS_KNOBS, props.args).length}
        text={report(props.args)}
        onRestart={() => setSeed((value) => value + 1)}
      />
      <Show when={world()} keyed>
        {(seeded) => (
          <div class="flex flex-wrap items-start gap-6 p-6">
            <For each={headers()}>
              {(header) => <Pane id={header} label={HEADERS[header]} frame={{ ...frame(), header }} world={seeded} />}
            </For>
          </div>
        )}
      </Show>
    </div>
  )
}

const build = ServerConnection.key(BUILD_SERVER)

const navigationSettings: NavigationSettings = { ...DEFAULT_NAVIGATION, enabled: true, seeded: true, mode: "tabs" }

/** One preview: its own window with the world's tabs open, as the app would open it. */
function Pane(props: { id: string; label: string; frame: Frame; world: World }) {
  const fixtures = FIXTURES.filter((fixture) => props.world.servers || !fixture.build)

  const roots = fixtures.filter((fixture) => !fixture.parent && !fixture.archived)

  const open = props.world.openTabs === "all" ? roots : roots.slice(0, Number(props.world.openTabs))

  const tabs = [
    ...open.map(
      (fixture): Tab => ({
        type: "session",
        server: fixture.build ? build : local,
        sessionId: `ses_${fixture.id}`,
      }),
    ),
    ...(open.some((fixture) => fixture.id === "guide") ? [] : [SELECTED]),
    // A draft left behind, newest, as New session opens it.
    ...(props.world.drafts
      ? [
          {
            type: "draft",
            server: local,
            directory: LAB_DIRECTORY,
            draftID: "navigation-tabs-playground-draft",
          } as const,
        ]
      : []),
  ]

  return (
    <PlaygroundWindow
      label={props.label}
      servers={props.world.servers}
      colors={props.world.colors}
      seed={{
        windowID: `navigation-tabs-playground-${props.id}`,
        navigation: navigationSettings,
        tabs,
        pins: props.world.pins,
        groups: props.world.groups,
        fixtures,
        collapsed: props.world.collapsed ? { launch: true } : {},
      }}
    >
      {() => <PaneWindow frame={props.frame} world={props.world} />}
    </PlaygroundWindow>
  )
}

function PaneWindow(props: { frame: Frame; world: World }) {
  const route = createRouteTabSync()

  const settings = useSettings()

  createEffect(() => settings.navigation.set(navigationSettings))

  return (
    <PinsProvider currentTab={route.currentTab}>
      <PaneSidebar frame={props.frame} world={props.world} currentTab={route.currentTab()} />
    </PinsProvider>
  )
}

/**
 * The shell's sidebar markup around what `titlebar.tsx` shows in Tabs mode: Home in the header on the web (first in
 * the actions in a macOS window), Search, Automations and New session, then `NavigationTabs`.
 */
function PaneSidebar(props: { frame: Frame; world: World; currentTab: Tab | undefined }) {
  const tabs = useTabs()

  const layout = useLayout()

  const command = useCommand()

  const language = useLanguage()

  const homeLabel = useSidebarHomeLabel()

  const groups = createNavigationGroups()
  createNavigationGroupsPrune(groups)

  const navigation = createNavigationWindow()

  const mac = () => props.frame.header === "mac"

  const openNewTab = () => void tabs.newDraft({ server: local, directory: LAB_DIRECTORY })

  const home = () => (
    <SidebarAction
      action="vertical-tabs-home"
      icon="sessions-stack"
      label={homeLabel()}
      keybind={command.keybindParts("home.toggle")}
      pressed={layout.route().type === "home"}
      onClick={() => tabs.toggleHome({ home: layout.route().type === "home", current: props.currentTab })}
    />
  )

  return (
    <SidebarFrame frame={props.frame} action={home} after={<NavigationAnnouncer navigation={navigation} />}>
      <div class="flex w-full shrink-0 flex-col gap-[3px]">
        <Show when={mac()}>{home()}</Show>
        <SidebarAction
          action="vertical-tabs-search"
          icon="magnifying-glass"
          label={language.t("command.session.search")}
          keybind={command.keybindParts("sessions.search")}
          onClick={() => command.trigger("sessions.search")}
        />
        <SidebarAction
          action="vertical-tabs-automations"
          icon="clock"
          label={language.t("automations.title")}
          keybind={command.keybindParts("automations.open")}
          pressed={layout.route().type === "automations"}
          onClick={() =>
            tabs.toggleAutomations({ automations: layout.route().type === "automations", current: props.currentTab })
          }
        />
        <RecentlyClosedTabsMenu vertical onNewTab={openNewTab} keybind={command.keybindParts("tab.new")} />
      </div>
      <div class="h-4 w-full shrink-0" aria-hidden="true" />
      <div class="flex min-h-0 flex-1 flex-col gap-1">
        <NavigationTabs position="side" currentTab={props.currentTab} groups={groups} />
      </div>
    </SidebarFrame>
  )
}

export default {
  title: "App/Navigation/Tabs playground",
  id: "app-navigation-tabs-playground",
  render: (args: LabArgs) => <Workbench args={args} />,
  args: ARGS,
  argTypes: ARG_TYPES,
  parameters: {
    layout: "fullscreen",
    motion: ["projectAvatar.style"],
    docs: {
      description: {
        component:
          "The production New navigation sidebar in Tabs mode over two fixture servers: open tabs, a pinned session and a group. The sidebar's spacing, type, colour and radius are design-token controls in the inspector. Copy for agent hands over what changed.",
      },
    },
  },
}

export const Playground = {}
