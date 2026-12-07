import type { HomeScrollController } from "../scroll"
import type { HomeSessionSearchController } from "./search"
import type { HomeSessionsController } from "./controller"
import { HomeSessionsView } from "./view"
import { Show, type JSX } from "solid-js"

export function HomeSessions(props: {
  sessions: HomeSessionsController
  search: HomeSessionSearchController
  scroll: HomeScrollController
  searchScope?: JSX.Element
  searchInline?: boolean
}) {
  return (
    <Show when={props.sessions.session.server()}>
      {(server) => (
        <HomeSessionsView
          language={props.sessions.copy.language}
          groups={props.search.result.groups()}
          listView={props.sessions.data.listView()}
          onRetry={props.sessions.data.retry}
          desktop={props.sessions.platform.desktop}
          location={props.sessions.location.value}
          onRevealLocations={props.sessions.location.sync}
          showProjectName={props.sessions.session.showProjectName()}
          server={server()}
          canCreateSession={props.sessions.session.canCreate()}
          searchValue={props.search.query.value()}
          searchPlaceholder={props.search.query.placeholder()}
          searchOpen={props.search.query.open()}
          searchInline={props.searchInline}
          searchLoading={props.search.result.loading()}
          searchResults={props.search.result.list()}
          searchActive={props.search.result.active()}
          searchNoResultsLabel={props.search.result.noResultsLabel()}
          titleOpacity={props.scroll.header.titleOpacity}
          isOpenTab={props.sessions.tab.isOpen}
          onCreateSession={props.sessions.session.create}
          onOpenSession={props.sessions.session.open}
          onArchiveSession={props.sessions.session.archive}
          onRenameSession={props.sessions.session.rename}
          onRegenerateSessionTitle={props.sessions.session.regenerateTitle}
          isRegeneratingSessionTitle={props.sessions.session.regeneratingTitle}
          onExportSession={props.sessions.session.export}
          isExportingSession={props.sessions.session.exporting}
          onDeleteSession={props.sessions.session.showDelete}
          onSetHoverTarget={props.scroll.viewport.setHoverTarget}
          onSetThumbTrack={props.scroll.viewport.setThumbTrack}
          onSetContent={props.scroll.header.setContent}
          onSetHeader={props.scroll.header.setHeader}
          onWheel={props.scroll.viewport.containWheel}
          onSetSearchRoot={props.search.element.setRoot}
          onSetSearchInput={props.search.element.setInput}
          onSetSearchList={props.search.element.setList}
          onSearchFocus={props.search.query.focus}
          onSearchBlur={props.search.query.blur}
          onSearchInput={props.search.query.input}
          onSearchClose={props.search.query.close}
          onSearchMove={props.search.result.move}
          onSearchSelectActive={props.search.result.selectActive}
          onSearchHighlight={props.search.result.highlight}
          onSearchSelect={props.search.result.select}
          searchScope={props.searchScope}
        />
      )}
    </Show>
  )
}
