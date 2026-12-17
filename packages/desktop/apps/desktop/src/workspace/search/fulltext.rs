//! Desktop host adapter for `opencode-feature-workspace-tools::fulltext`
//! (`features/workspace-tools`).

pub use opencode_feature_workspace_tools::fulltext::*;

use std::borrow::Cow;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_storage::Storage;

use crate::App;
use crate::servers::runtime::same_peer_key;

pub(crate) static FULLTEXT: opencode_kernel::Slot<Surfaces> = opencode_kernel::Slot::new();

/// Approximate heap bytes retained by [`FULLTEXT`] across the palette and Home surfaces
/// (`Shown::Rows`), deduplicating shared `Arc<[Row]>` buffers and session interner handles via
/// `seen_bytes`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(
    app: &App,
    seen_bytes: &mut HashSet<usize>,
    session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    let Some(surfaces) = app.kernel.slots.try_untracked(&FULLTEXT) else {
        return 0;
    };
    let mut total = 0usize;
    for which in [Surface::Palette, Surface::Home] {
        if let Shown::Rows(rows) = surfaces.shown(which)
            && !rows.is_empty()
            && seen_bytes.insert(Arc::as_ptr(&rows).cast::<()>().addr())
        {
            total = total.saturating_add(rows.len().saturating_mul(size_of::<Row>()));
            for row in rows.iter() {
                total = total
                    .saturating_add(row.session.capacity())
                    .saturating_add(row.message.as_ref().map_or(0, String::capacity))
                    .saturating_add(row.snippet.text.capacity())
                    .saturating_add(
                        row.snippet
                            .marks
                            .capacity()
                            .saturating_mul(size_of::<std::ops::Range<usize>>()),
                    )
                    .saturating_add(
                        row.fallback.as_ref().map_or(0, |s| session_bytes(s, seen_bytes)),
                    );
            }
        }
    }
    total
}

impl FulltextHost for App {
    fn fulltext(&self) -> &Surfaces {
        self.kernel.slots.get(&FULLTEXT)
    }

    fn fulltext_mut(&mut self) -> &mut Surfaces {
        self.kernel.slots.get_mut(&FULLTEXT)
    }

    fn surface_query(&self, which: Surface) -> &str {
        match which {
            Surface::Palette if self.kernel.slots.get(&crate::switcher::SWITCHER).is_open() && self.kernel.slots.get(&crate::switcher::SWITCHER).mode != crate::switcher::SwitcherMode::Commands => {
                self.kernel.slots.get(&crate::switcher::SWITCHER).query()
            }
            Surface::Home if self.home_search_open() => self.search.text.as_str(),
            _ => "",
        }
    }

    fn active_server_key(&self) -> &str {
        crate::servers::runtime::active(self).as_str()
    }

    fn surface_server_key(&self, which: Surface) -> Cow<'_, str> {
        match which {
            Surface::Palette => Cow::Borrowed(FulltextHost::active_server_key(self)),
            Surface::Home => Cow::Owned(crate::projects::home::server(self).as_str().to_owned()),
        }
    }

    fn palette_archived(&self) -> bool {
        self.kernel.slots.get(&crate::switcher::SWITCHER).mode == crate::switcher::SwitcherMode::Archived
    }

    fn surface_archived(&self, which: Surface) -> bool {
        match which {
            Surface::Palette => FulltextHost::palette_archived(self),
            Surface::Home => self.settings.new_navigation_enabled() && self.settings.new_navigation.archived,
        }
    }

    fn home_selected_id(&self) -> Option<String> {
        App::home_selected_id(self)
    }

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        App::root_of(self, id)
    }

    fn session(&self, id: &str) -> Option<&SessionInfo> {
        App::session(self, id)
    }

    fn search_session(&self, id: &str) -> Option<&SessionInfo> {
        App::search_session(self, id)
    }

    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project> {
        App::project_for_session(self, session)
    }

    fn tab_title_and_dir(&self, session_id: &str) -> Option<(&str, &str)> {
        FulltextHost::tab_title_and_dir_for(self, FulltextHost::active_server_key(self), session_id)
    }

    fn tab_title_and_dir_for(&self, server: &str, session_id: &str) -> Option<(&str, &str)> {
        let target = ServerKey::new(server);
        self.tabs
            .iter()
            .find(|t| {
                !t.is_draft()
                    && t.id == session_id
                    && !t.title.is_empty()
                    && same_peer_key(&t.server, &target)
            })
            .map(|t| (t.title.as_str(), t.directory.as_str()))
    }

    fn with_storage(&self, op: Box<dyn FnOnce(&Storage) + Send>) {
        crate::storage::with_storage(op);
    }
}

impl App {
    pub(crate) fn indexing_history(&self, which: Surface) -> bool {
        opencode_feature_workspace_tools::fulltext::indexing_history(self, which)
    }

    pub(crate) fn poll_fulltext(&mut self) -> bool {
        opencode_feature_workspace_tools::fulltext::poll_fulltext(self)
    }

    pub(crate) fn fulltext_rows(&self, which: Surface) -> &[Row] {
        opencode_feature_workspace_tools::fulltext::fulltext_rows(self, which)
    }

    pub(crate) fn fulltext_row(&self, which: Surface, id: &str) -> Option<(Arc<[Row]>, usize)> {
        opencode_feature_workspace_tools::fulltext::fulltext_row(self, which, id)
    }
}
