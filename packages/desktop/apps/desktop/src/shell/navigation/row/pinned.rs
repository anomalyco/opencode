//! Show on row's details on pinned rows, which side tabs' pinned area draws in both sorts
//! (`view/sidebar/pinned_area.rs`), so they match every other row.

use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{El, col, el, row};

use super::{AgeBucket, Design, LINE_GAP, Shown};
use crate::App;

/// One pinned row's details: its design under no project or server heading, and what its second
/// line shows.
#[derive(Hash)]
pub(crate) struct PinDetails<'a> {
    pub(crate) design: Design,
    pub(crate) age: Option<AgeBucket>,
    pub(crate) project: &'a str,
    pub(crate) server: Option<String>,
}

impl<'a> PinDetails<'a> {
    pub(crate) fn of(s: &App, server: &ServerKey, id: &str, project: Option<&'a str>) -> Self {
        let shown = Shown::of(&s.settings.new_navigation, crate::servers::registry::visible(s).len());
        let design = Design::of(shown, false, false);
        Self {
            design,
            age: design.shows_time().then(|| AgeBucket::of(s.now_minute_ms(), crate::view::sidebar::sections::session_facts(s, server, id).0)),
            project: project.filter(|_| design.shows_project()).unwrap_or(""),
            server: design.shows_server().then(|| crate::servers::registry::label_of(s, server)),
        }
    }

    /// Lays out a pinned row `item` (its tile already in): one 28 pt line, or two as the list's
    /// rows (`navigation/row.rs`), the tile and status hanging from the title's line and Show on
    /// row's details below it.
    pub(crate) fn lay_out(&self, p: &Pal, item: El, title: El, draft: Option<El>, mark: Option<El>, highlighted: bool) -> El {
        let meta = if highlighted { p.muted } else { p.faint };
        let age = self.age.map(AgeBucket::format);
        match self.design.second_line(p, self.project, self.server.as_deref(), age.as_deref(), meta) {
            // Matches `TabNavItem` (`pinned-area.tsx:545-565`, `tab-nav.css:1-8`): 20×20 slot 4 pt from end.
            None => item
                .h(28.0)
                .center_y()
                .child(title)
                .children(draft)
                .children(mark.map(|m| el().key("status").size(20.0, 20.0).center().child(m))),
            Some(line2) => {
                let line1 = row()
                    .key("line1")
                    .w_full()
                    .h(16.0)
                    .gap(8.0)
                    .center_y()
                    .child(title)
                    .children(draft)
                    .children(mark.map(|m| el().key("status").size(20.0, 16.0).center().child(m)));
                item.min_h(self.design.height())
                    .pt(6.0)
                    .pb(6.0)
                    .items_start()
                    .child(col().grow(1.0).shrink().min_w(0.0).gap(LINE_GAP).child(line1).child(line2))
            }
        }
    }
}
