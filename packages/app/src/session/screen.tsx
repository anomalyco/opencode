import {
  batch,
  ErrorBoundary,
  For,
  Show,
  Match,
  Switch,
  createMemo,
  createEffect,
  createSignal,
  on,
  onCleanup,
  untrack,
  type Accessor,
} from "solid-js"
import { createStore } from "solid-js/store"
import { ResizeHandle } from "@opencode/ui/resize-handle"
import type { BackgroundTask, MountedSession, SessionScreen } from "@opencode/plugin/gui"
import { MessageTimeline } from "@/session/timeline/message-timeline"
import { ComposerDropzone } from "@/composer/dropzone"
import { useSettings } from "@/settings/model"
import type { SessionModel } from "@/session/model"
import { createJobo2ChatSession } from "@/session/jobo2-chat-ui"
import { SESSION_PANEL_WIDTH_MIN } from "@/session/session-panel-width"
import { useLayout } from "@/shell/state/layout"
import { SessionPanelFrame } from "@/session/session-frame"
import { createWebLinks, PluginLinks } from "@/runtime/plugin/render"
import { createPanelSidebar, createRegion, MobilePanel } from "@/runtime/plugin/panels"
import { createMobileViews, MobileViewTabs } from "@/runtime/plugin/mobile"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { createMountedSession, type ScreenPrompt } from "@/runtime/plugin/mounted-session"
import { useUsageExceededDialogs } from "./usage-exceeded-dialogs"
import { SessionErrorFallback } from "./route-error"
import { createSessionScreenLayout } from "./screen-layout"
import { PaneTabs, SideRegion } from "@/runtime/plugin/side-region"
import { createPaneDrag } from "@/runtime/plugin/pane-drag"
import { useLanguage } from "@/runtime/i18n/language"
import { IconButton } from "@opencode/ui/icon-button"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { createTimelineInteraction } from "./timeline/interaction"
import { createTimelineSearchController } from "./timeline/search-controller"
import { TimelineSearchBar } from "./timeline/search-bar"
import { createTimelineQuote, TimelineQuote } from "./timeline/quote"
import { createTimelineQuoteHighlight } from "./timeline/quote-highlight"
import { ActiveSessionComposerRegion, createActiveSessionRegion } from "./composer/region"
import { SessionIdentityHeader, SessionLocation } from "./session-identity-header"
import { SessionHeaderDrag, windowDragEnabled } from "./header/drag-area"
import { usePlatform } from "@/runtime/platform/platform"
import { useServer } from "@/runtime/server/current"
import { reviewGlyphFill, SessionReviewToggle } from "./header/session-header-actions"
import { createTimelineCache } from "./timeline/cache"
import { createPanelMotion, holdLandingWidth, panelOpacity, setPanelResizing } from "@/shell/panel-motion"

export function SessionScreenView(props: { session: SessionModel }) {
  // Link handling for the rest of the screen; each cached timeline provides its own for its session.
  const mounted = createMountedSession(props.session)
  createWebLinks(mounted.view)

  return (
    <PluginLinks session={mounted.view()}>
      <SessionScreenContent
        session={props.session}
        screen={mounted.screen}
        view={mounted.view}
        bindBackground={mounted.bindBackground}
        bindPrompt={mounted.bindPrompt}
      />
    </PluginLinks>
  )
}

function SessionScreenContent(props: {
  session: SessionModel
  /** One object per routed session; renders receive each through a reactive prop instead of remounting. */
  view: Accessor<MountedSession>
  screen: SessionScreen
  bindBackground: (tasks: () => readonly BackgroundTask[]) => void
  bindPrompt: (prompt: ScreenPrompt) => void
}) {
  const session = props.session
  const jobo2 = createJobo2ChatSession(session)
  const language = useLanguage()
  const attachment = usePluginAttachment()
  const settings = useSettings()
  const server = useServer()
  const isDesktop = session.isDesktop
  const bottomMobileTabs = () => settings.general.mobileTitlebarPosition() === "bottom"
  const sidebar = createPanelSidebar()
