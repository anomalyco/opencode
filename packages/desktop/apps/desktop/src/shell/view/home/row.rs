//! Memoized Home session row (`HomeSessionRow`) and shared row pieces (`Parts`, `location`,
//! `avatar`) extracted from [`super`].

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_ui::style::Dot;

use super::list::{Group, HomeStatusSnap};
use super::*;
use crate::session_menu::{Spot, Target};

/// The web app's rows are `gap-2` where Desktop's are `gap-1.5` (`view.tsx`'s `!props.desktop`),
/// and their labels `contents`, so its title and project name are 8 apart too.
pub(super) const WEB: bool = cfg!(target_arch = "wasm32");
pub(super) const ROW_GAP: f32 = if WEB { 8.0 } else { 6.0 };

/// Stable 64-bit content hash of `nav_ids` so memoized rows refresh their keyboard-prefetch
/// closures whenever the list's order or membership changes, while staying identical across
/// thread-rest cache clears and alternating windows.
pub(super) fn nav_ids_version(nav_ids: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    nav_ids.hash(&mut h);
    h.finish()
}

struct CachedNavIds {
    ids: Rc<[String]>,
    ver: u64,
}

thread_local! {
    static NAV_IDS: RefCell<Option<CachedNavIds>> = const { RefCell::new(None) };
    static NAV_IDS_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_nav_ids_on_rest() {
    NAV_IDS
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = None;
            }
        })
        .ok();
}

#[inline]
fn ensure_nav_ids_rest_hook() {
    NAV_IDS_REST_HOOK
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_nav_ids_on_rest);
            }
        })
        .ok();
}

fn shown_ids_count(groups: &[Group<'_>], open: bool) -> usize {
    groups
        .iter()
        .map(|g| {
            let folded: usize = if open {
                g.folds.iter().map(|f| f.sessions.len()).sum()
            } else {
                0
            };
            g.rows.len() + folded
        })
        .sum()
}

/// Returns the ordered visible session IDs and their 64-bit content hash, reusing the cached
/// slice with zero heap allocations and zero hashing whenever the exact ordered ID sequence
/// matches (e.g. busy, unread, or title rebuilds of `home-grid`).
pub(super) fn cached_nav_ids(groups: &[Group<'_>], open: bool) -> (Rc<[String]>, u64) {
    let len = shown_ids_count(groups, open);
    let hit = NAV_IDS
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let cached = slot.as_ref()?;
            if cached.ids.len() != len {
                return None;
            }
            let shown = groups.iter().flat_map(|g| g.shown_ids(open));
            cached
                .ids
                .iter()
                .map(String::as_str)
                .eq(shown)
                .then(|| (Rc::clone(&cached.ids), cached.ver))
        })
        .ok()
        .flatten();
    if let Some(hit) = hit {
        return hit;
    }
    let mut owned = Vec::with_capacity(len);
    for g in groups {
        owned.extend(g.shown_ids(open).map(str::to_owned));
    }
    let ids: Rc<[String]> = Rc::from(owned);
    let ver = nav_ids_version(&ids);
    ensure_nav_ids_rest_hook();
    NAV_IDS
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Some(CachedNavIds {
                    ids: Rc::clone(&ids),
                    ver,
                });
            }
        })
        .ok();
    (ids, ver)
}

/// Borrowed focus-stop key inside Home's session list, formatted to `String` only for the first
/// and last retained stops after walking the groups.
#[derive(Clone, Copy)]
pub(super) enum StopRef<'a> {
    Row(&'a str),
    Fold(&'a str, &'a str),
}

impl StopRef<'_> {
    pub(super) fn into_key(self) -> String {
        match self {
            Self::Row(id) => format!("r-{id}"),
            Self::Fold(title, name) => ["fold-", title, "-", name].concat(),
        }
    }
}

/// Borrowed equivalent of [`project_or_dir`], matching its exact logic without allocating a
/// `String` before the [`rune::memo`] hit check.
fn project_or_dir_cow<'a>(project: Option<&'a model::Project>, dir: &'a str) -> Cow<'a, str> {
    if opencode_kit::path::is_scratch(dir) {
        return Cow::Borrowed(opencode_i18n::t!("navigation.section.noProject"));
    }
    Cow::Borrowed(project.map_or_else(|| opencode_kit::path::basename(dir), |p| p.name.as_str()))
}

/// Pre-resolved display and status inputs for one Home session row or search result, read once
/// before `rune::memo` so memo hits preserve enclosing `Tracked` subscriptions and memo misses
/// avoid redundant lookups.
pub(super) struct RowMeta<'a> {
    pub server: &'a opencode_kit::servers::ServerKey,
    pub project: Option<&'a model::Project>,
    pub name: Cow<'a, str>,
    pub open: bool,
    pub busy: bool,
    pub background: bool,
    pub dot: Option<Dot>,
    pub show_location: bool,
    pub branch: Option<&'a str>,
    pub icons_ver: (u64, u64),
}

impl<'a> RowMeta<'a> {
    pub(super) fn of(s: &'a App, ses: &'a SessionInfo, snap: &HomeStatusSnap<'_>, stacked_row: bool) -> Self {
        let server = crate::servers::runtime::active(s);
        let project = s.project_for_session(ses);
        let name = project_or_dir_cow(project, &ses.directory);
        // `HomeSessionIndicators`: a busy session shows its activity ring instead of the dot.
        let marks = snap.marks(&ses.id);
        let busy = marks.busy;
        let dot = if busy {
            None
        } else if marks.attention {
            Some(Dot::Attention)
        } else if marks.unread {
            Some(Dot::Unread)
        } else {
            None
        };
        let open = snap.is_open(&ses.id) && !s.settings.new_navigation.recent_list();
        let show_location = !WEB
            && !stacked_row
            && {
                let hs = s.kernel.slots.get(&crate::home_search::HOME_SEARCH);
                hs.alt_held || hs.hovered.as_deref() == Some(ses.id.as_str())
            };
        let branch = show_location
            .then(|| s.sidebar_inbox.branches.get(server, &ses.directory))
            .flatten();
        let _ = &*s.appearance_state.icons;
        let icons_ver = (
            rune::Tracked::id(&s.appearance_state.icons),
            rune::Tracked::version(&s.appearance_state.icons),
        );
        Self { server, project, name, open, busy, background: marks.background, dot, show_location, branch, icons_ver }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn hash_into(
        &self,
        p: &Pal,
        ses: &SessionInfo,
        show_project: bool,
        labels_w: f32,
        stacked: bool,
        gap: f32,
        h: &mut impl Hasher,
    ) {
        let project_key = self.project.map(|pr| {
            (
                pr.id.as_str(),
                pr.name.as_str(),
                pr.directory.as_str(),
                pr.icon.source(&pr.id),
                pr.icon.color.as_str(),
            )
        });
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            session_view::style::hover_none(),
            self.icons_ver,
            self.server.as_str(),
            (ses.id.as_str(), &*ses.title, ses.directory.as_str()),
            project_key,
            (&*self.name, self.open, self.busy, self.background, self.dot, self.show_location, self.branch),
            (show_project, labels_w.to_bits(), stacked, gap.to_bits()),
        )
            .hash(h);
    }
}

/// One session in Home's list (`HomeSessionRow`): 40 tall, `ps-3 pe-3`, the overlay hover,
/// its project avatar (the open-tab bar before it, the unread dot on it), the title, the
/// project, and its worktree and branch while the pointer is on it; the activity ring at its
/// end while it works. It opens on a click and has Desktop's right-click menu; while it's being
/// renamed the title is the field.
#[allow(clippy::too_many_arguments)]
pub(super) fn list_row(
    s: &App,
    p: &Pal,
    ses: &SessionInfo,
    snap: &HomeStatusSnap<'_>,
    nav_ids: &Rc<[String]>,
    nav_ids_ver: u64,
    index: usize,
    show_project: bool,
    labels_w: f32,
    tier: Tier,
    mb: f32,
) -> El {
    let stacked = tier == Tier::Narrow && show_project;
    let meta = RowMeta::of(s, ses, snap, stacked && show_project);
    let target = Target::on(meta.server, &ses.id, Spot::Row);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    // Home's rename field is 13 on 24 (home/sessions/view.tsx's InlineInput in its 24 pt row).
    let rename_field = crate::session_menu_view::field(s, p, &target, UI_MED.lh(24.0));
    let mut key_buf = [0u8; 96];
    let row_key_cow = stack_prefixed_key(b"r-", &ses.id, &mut key_buf);
    let row_key: &str = &row_key_cow;
    let build = |field: Option<El>| {
        let id = ses.id.clone();
        let hover_id = id.clone();
        let nav = Rc::clone(nav_ids);
        let parts = Parts::of_meta(s, p, ses, &meta, labels_w, show_project, stacked, ROW_GAP);
        let mut r = row()
            .key(row_key)
            .role("button")
            .label(title_of(ses))
            .focusable(true)
            .focus_selected(index == 0)
            .w_full()
            .h(if stacked { 48.0 } else { 40.0 })
            .pl(tier.pick(6.0, 12.0))
            .pr(12.0)
            .gap(ROW_GAP)
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            .hover_group()
            .hover(p.hover)
            .press(p.pressed)
            .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                if hover_session(s, &hover_id, inside, tx) {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            })
            .on_key(move |s: &mut App, ev, _: &mut Tx| s.prefetch_navigation(&nav, index, ev))
            .child(parts.avatar);
        if mb > 0.0 {
            r = r.mb(mb);
        }
        if marked {
            // Keep the single hover wash while the drawn menu covers its trigger. The pointer
            // can still be over the row; do not composite the translucent ink a second time.
            r = r.fill(p.hover).hover(rune::Color::TRANSPARENT);
        }
        let labels = match field {
            Some(field) => row().key("labels").grow(1.0).shrink().min_w(0.0).gap(ROW_GAP).center_y().child(field).children(parts.project),
            None => {
                r = r.pointer_buttons([rune::PointerButton::Middle]).on_press(move |s: &mut App, tx: &mut Tx| {
                    if s.session(&id).is_none()
                        && let Some(ses) = s.kernel.slots.get(&crate::home_search::HOME_SEARCH).project_sessions.session(&id).cloned()
                    {
                        s.sessions.push(ses);
                    }
                    if opens_in_background(tx) {
                        return s.open_in_background(&id);
                    }
                    s.clear_home_search(false, tx);
                    s.open(&id, tx);
                });
                parts.labels
            }
        };
        crate::session_menu::on_home(r.child(labels).children(parts.ring), target.clone())
    };
    if rename_field.is_some() {
        return build(rename_field);
    }
    let row_ver = {
        let mut h = DefaultHasher::new();
        meta.hash_into(p, ses, show_project, labels_w, stacked, ROW_GAP, &mut h);
        (nav_ids_ver, index, tier as u8, marked, mb.to_bits()).hash(&mut h);
        h.finish()
    };
    rune::memo(row_key, row_ver, || build(None))
}

pub(super) fn stack_prefixed_key<'a>(prefix: &[u8], id: &str, buf: &'a mut [u8; 96]) -> std::borrow::Cow<'a, str> {
    let total = prefix.len().saturating_add(id.len());
    if total <= buf.len() {
        buf[..prefix.len()].copy_from_slice(prefix);
        buf[prefix.len()..total].copy_from_slice(id.as_bytes());
        if let Ok(s) = std::str::from_utf8(&buf[..total]) {
            return std::borrow::Cow::Borrowed(s);
        }
    }
    let mut owned = String::with_capacity(total);
    if let Ok(p) = std::str::from_utf8(prefix) {
        owned.push_str(p);
    }
    owned.push_str(id);
    std::borrow::Cow::Owned(owned)
}

/// What a session row and a search result share.
pub(super) struct Parts {
    pub avatar: El,
    pub labels: El,
    /// The project name alone, for the rename field to sit before.
    pub project: Option<El>,
    pub ring: Option<El>,
}

impl Parts {
    /// `ses`'s pieces for labels `labels_w` wide, using pre-resolved [`RowMeta`]. `stacked` on a
    /// narrow window: the project under the title, the row 48 tall (`view.css`'s mobile rule).
    #[allow(clippy::too_many_arguments)]
    pub fn of_meta(
        s: &App,
        p: &Pal,
        ses: &SessionInfo,
        meta: &RowMeta<'_>,
        labels_w: f32,
        show_project: bool,
        stacked: bool,
        gap: f32,
    ) -> Parts {
        let avatar = avatar(s, p, meta.project, &meta.name, meta.open, meta.dot);
        // `max-w-[min(70%,480px)] flex-[0_1_auto]` beside the project, else the whole room.
        // Each in its own direction (`view.tsx:908`, `:959`), so a Latin project name runs to the
        // row's far end right to left.
        // Stacked on a narrow window, the two labels take 16 pt lines (`view.css`'s mobile rule).
        let (title_font, project_font) = if stacked { (HOME_MED.lh(16.0), HOME.lh(16.0)) } else { (HOME_MED, HOME) };
        let title = text(title_of(ses)).font(title_font).color(p.text).truncate().shrink().min_w(0.0).dir(rune::Direction::Auto);
        // The room after the title grows; the name keeps to its start, beside the title, whichever way it
        // reads (a left-to-right name in a right-to-left row would otherwise sit at the row's far end).
        let project_el = show_project.then(|| {
            row().key("project-room").grow(1.0).shrink().min_w(0.0).child(
                text(&*meta.name)
                    .key("project-name")
                    .font(project_font)
                    .color(p.muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0)
                    .dir(rune::Direction::Auto),
            )
        });
        let labels = if stacked && show_project {
            // Official centres its 32 pt labels in the 48 pt row (`items-center`): 8 above them.
            col().key("labels").grow(1.0).shrink().min_w(0.0).self_start().mt(8.0).child(title).children(project_el.clone())
        } else {
            let title = if show_project { title.max_w((labels_w * 0.7).min(480.0)) } else { title.grow(1.0) };
            let mut labels = row().key("labels").grow(1.0).shrink().min_w(0.0).gap(gap).center_y().child(title).children(project_el.clone());
            // The web app shows no worktree and branch on a row (`HomeSessionLocation`'s `!desktop`).
            if meta.show_location {
                labels = labels.child(location(p, ses, meta.branch, labels_w));
            }
            labels
        };
        let ring = if meta.busy {
            Some(activity_ring(p).key("ring"))
        } else {
            meta.background.then(|| session_view::style::background_glyph(p, 14.0))
        };
        Parts { avatar, labels, project: project_el, ring }
    }
}

/// `HomeSessionLocation`: the worktree's folder and its branch, each after its icon, `gap-1.5`,
/// at most 60% of the labels (`view.tsx:921-938`), appearing and hiding at once on hover or Alt-hold.
fn location(p: &Pal, ses: &SessionInfo, branch: Option<&str>, labels_w: f32) -> El {
    let folder = opencode_kit::path::basename(&ses.directory);
    let worktree = if folder.is_empty() { ses.directory.clone() } else { folder.to_owned() };
    let label = |v: String| text(v).font(HOME).color(p.muted).truncate().shrink().min_w(0.0);
    let mut l = row()
        .key("location")
        .max_w(labels_w * 0.6)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .clip_x()
        .dir(rune::Direction::Ltr)
        .transition(rune::Transition::none())
        .child(icon(&ic::OUTLINE_WORKTREE, 16.0).color(p.icon_muted))
        .child(label(worktree));
    if let Some(branch) = branch {
        l = l.child(icon(&ic::BRANCH, 16.0).color(p.icon_muted)).child(label(branch.to_owned()));
    }
    l
}

/// `HomeSessionLeading`: the 16 pt project avatar; the open-tab bar 4 before it (`h-3 w-0.5
/// rounded-[2px] bg-layer-04`); and the status dot on its corner (`project-avatar.css`: the
/// avatar cut clear 4.5 around a 6 pt dot), a real cutout, so it holds over the row's hover and
/// selection.
fn avatar(s: &App, p: &Pal, project: Option<&model::Project>, name: &str, open: bool, dot: Option<Dot>) -> El {
    crate::icons::session_avatar(s, p, project, name, open, dot).key("avatar")
}
