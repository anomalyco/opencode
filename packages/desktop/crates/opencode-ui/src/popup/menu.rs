//! Pure, host-independent menu data types ([`Menu`], [`Item`]) and native [`PopupMenu`]
//! conversion.

use rune::{Align, Icon, PopupEntry, PopupItem, PopupMenu, Side, TextStyle};
use crate::popover::MENU;
use crate::virtual_key::{format_u64, with_prefixed_key, with_u64_key};

use super::{GROUP, MIN_W, SELECT_MAX_H, SELECT_MIN_W};

/// The status mark a server menu row shows (`ServerHealthIndicator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Indicator {
    /// 6×6 dot, `icon-success-base`.
    Healthy,
    /// 6×6 dot, `icon-critical-base`.
    Unreachable,
    /// 6×6 dot, `v2-icon-icon-faint`.
    Unknown,
    /// 12 px `lock`, `v2-icon-icon-muted`.
    Auth,
    /// 12 px spinner.
    Connecting,
    /// `warning`, `icon-warning-base`.
    Incompatible,
}

/// One choice. Enabled, unchecked and in the text colour unless set.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) enabled: bool,
    pub(super) checked: bool,
    /// One of a radio group's rows (`Menu.RadioItem`): a `menuitemradio` checked when it's the value.
    pub(super) radio: bool,
    pub(super) danger: bool,
    /// The folder whose project avatar leads the row (drawn menus only).
    pub(super) project: Option<String>,
    pub(super) shortcut: Option<String>,
    /// The keys that do the same as keycap chips at the row's end, instead of `shortcut`'s text
    /// (drawn menus only; native ones show `shortcut`).
    pub(super) keycaps: Vec<String>,
    /// The glyph before the title (drawn menus only).
    pub(super) glyph: Option<Glyph>,
    /// A row that only tells (`SessionLocationDetail`): never lit or picked, in the base ink.
    pub(super) detail: bool,
    /// Lines added and removed after the title, in the diff's inks (drawn menus only).
    pub(super) diff: Option<(u32, u32)>,
    /// A muted "· hint" after the title (`ServerLabel`'s "This computer"; drawn menus only).
    pub(super) hint: Option<String>,
    /// A faint word at the row's end (the server switcher's "Unreachable"; drawn menus only).
    pub(super) note: Option<String>,
    /// Medium-weight (530) label, as the session location card's project title uses.
    pub(super) medium: bool,
    /// Picking it leaves the menu open, its rows built again ([`open_drawn_live`](super::open_drawn_live)).
    pub(super) keep_open: bool,
}

/// A row's icon, the same when it's the same icon.
#[derive(Clone, Debug)]
pub(super) enum Glyph {
    /// 14 pt, in the title's ink.
    Ink(rune::IconSource),
    /// 14 pt, in `icon-weak` (`text-icon-weak`).
    Weak(&'static Icon),
    /// An app's 16 pt mark in its own colours (`AppIcon`), by its id, in the appearance's variant.
    App(&'static str),
    /// 16 pt in a 16 pt slot, in `icon-muted` (the server switcher's Manage servers).
    Slot(&'static Icon),
    /// A server's health mark (`ServerHealthIndicator`) in a 16 pt slot.
    Status(Indicator),
    /// A tab group's 10 pt square, its fill and edge in light and in dark (`GroupSquare`).
    Swatch([rune::Color; 2], [rune::Color; 2]),
}

impl Glyph {
    /// A one-colour glyph's icon; None for an app's mark or status indicator.
    pub(super) fn mono(&self) -> Option<rune::IconSource> {
        match self {
            Glyph::Ink(g) => Some(g.clone()),
            Glyph::Weak(g) | Glyph::Slot(g) => Some((*g).into()),
            Glyph::App(_) | Glyph::Status(_) | Glyph::Swatch(..) => None,
        }
    }
}

impl PartialEq for Glyph {
    fn eq(&self, other: &Glyph) -> bool {
        match (self, other) {
            (Glyph::Ink(a), Glyph::Ink(b)) => a == b,
            (Glyph::Weak(a), Glyph::Weak(b)) | (Glyph::Slot(a), Glyph::Slot(b)) => std::ptr::eq(*a, *b),
            (Glyph::App(a), Glyph::App(b)) => a == b,
            (Glyph::Status(a), Glyph::Status(b)) => a == b,
            (Glyph::Swatch(a, x), Glyph::Swatch(b, y)) => a == b && x == y,
            _ => false,
        }
    }
}

impl Item {
    #[inline]
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Item {
        Self::new_inner(id.into(), title.into())
    }

    #[inline(never)]
    fn new_inner(id: String, title: String) -> Item {
        Item {
            id,
            title,
            enabled: true,
            checked: false,
            radio: false,
            danger: false,
            project: None,
            shortcut: None,
            keycaps: Vec::new(),
            glyph: None,
            detail: false,
            diff: None,
            hint: None,
            note: None,
            medium: false,
            keep_open: false,
        }
    }

    /// Medium-weight (530) label (`session-identity-header.tsx:278`, drawn menus only).
    pub fn medium(mut self) -> Item {
        self.medium = true;
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// A 16 pt icon in a 16 pt slot, in the muted icon ink (`settings-server-switcher-icon`).
    pub fn slot_icon(mut self, glyph: &'static Icon) -> Item {
        self.glyph = Some(Glyph::Slot(glyph));
        self
    }

    /// A tab group's square before the title (`GroupSquare`): `[fill, edge]` in light and in dark.
    pub fn swatch(mut self, light: [rune::Color; 2], dark: [rune::Color; 2]) -> Item {
        self.glyph = Some(Glyph::Swatch(light, dark));
        self
    }

    /// A server's health mark in a 16 pt slot before the title.
    pub fn status(mut self, indicator: Indicator) -> Item {
        self.glyph = Some(Glyph::Status(indicator));
        self
    }

    /// A muted "· hint" after the title, as a server's "This computer".
    #[inline] pub fn hint(self, hint: impl Into<String>) -> Item { self.hint_in(hint.into()) }
    #[inline(never)] fn hint_in(mut self, hint: String) -> Item { self.hint = Some(hint); self }

    /// A faint word at the row's end, as a server's "Unreachable".
    #[inline] pub fn note(self, note: impl Into<String>) -> Item { self.note_in(note.into()) }
    #[inline(never)] fn note_in(mut self, note: String) -> Item { self.note = Some(note); self }

    pub fn enabled(mut self, on: bool) -> Item {
        self.enabled = on;
        self
    }

    /// A check at the row's end, as a picker marks its current value.
    /// A radio group's row (`Menu.RadioItem`), checked when `on`: read as a `menuitemradio`.
    pub fn radio(mut self, on: bool) -> Item {
        self.radio = true;
        self.checked = on;
        self
    }

    pub fn checked(mut self, on: bool) -> Item {
        self.checked = on;
        self
    }

    /// A toggle in a menu opened with [`open_drawn_live`](super::open_drawn_live): picking it
    /// leaves the menu open, so several can be flipped in a row.
    pub fn keep_open(mut self) -> Item {
        self.keep_open = true;
        self
    }

    /// A destructive action, in Desktop's critical ink (drawn menus only).
    pub fn danger(mut self, on: bool) -> Item {
        self.danger = on;
        self
    }

    /// The 16 pt project avatar for folder `dir` before the title, as a session row has it.
    #[inline] pub fn project(self, dir: impl Into<String>) -> Item { self.project_in(dir.into()) }
    #[inline(never)] fn project_in(mut self, dir: String) -> Item { self.project = Some(dir); self }

    /// A 14 pt icon before the title, as menu-v2's items lead with one (`menu.tsx`).
    #[inline] pub fn icon(self, glyph: impl Into<rune::IconSource>) -> Item { self.icon_in(glyph.into()) }
    #[inline(never)] fn icon_in(mut self, glyph: rune::IconSource) -> Item { self.glyph = Some(Glyph::Ink(glyph)); self }

    /// A 14 pt icon in Desktop's weak icon ink, as Open in's Copy path has.
    pub fn weak_icon(mut self, glyph: &'static Icon) -> Item {
        self.glyph = Some(Glyph::Weak(glyph));
        self
    }

    /// App `id`'s 16 pt mark (`AppIcon`) before the title, as Open in's apps have.
    pub fn app_icon(mut self, id: &'static str) -> Item {
        self.glyph = Some(Glyph::App(id));
        self
    }

    /// A row that only tells, as the location card's server and its branch-less line do.
    pub fn detail(mut self) -> Item {
        self.detail = true;
        self.enabled = false;
        self
    }

    /// A change count's lines after the title, as Desktop's `DiffChanges` reads them.
    pub fn diff(mut self, added: u32, removed: u32) -> Item {
        self.diff = Some((added, removed));
        self
    }

    /// The keys that do the same as Desktop's neutral `Keybind` chips (`CTRL` `＋`), and as the native
    /// menu's text.
    pub fn keycaps(mut self, caps: Vec<String>) -> Item {
        self.shortcut = (!caps.is_empty()).then(|| caps.join("+"));
        self.keycaps = caps;
        self
    }

    /// The keys that do the same, at the row's end ("Ctrl+Shift+N"); none when empty.
    #[inline] pub fn shortcut(self, keys: impl Into<String>) -> Item { self.shortcut_in(keys.into()) }
    #[inline(never)]
    fn shortcut_in(mut self, keys: String) -> Item {
        if self.keycaps.is_empty() {
            self.keycaps = crate::keycap::split_label(&keys);
        }
        self.shortcut = (!keys.is_empty()).then_some(keys);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Entry {
    Item(Item),
    Separator,
    /// A group's title (`Menu.GroupLabel`).
    Group(String),
    /// A row that opens another menu beside it.
    Sub(Box<Sub>),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sub {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) menu: Menu,
    /// The glyph before the title (drawn menus only).
    pub(super) glyph: Option<Glyph>,
    pub(super) enabled: bool,
    /// Optional byte offset splitting `title` into shrinking parent + fixed tail (`submenu_path`).
    pub(super) split_at: Option<usize>,
    /// Optional muted trailing value before the chevron (drawn menus only; e.g. `Menu.SubTrigger shortcut`).
    pub(super) note: Option<String>,
}

/// Height ceiling for a drawn menu's scroll viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MaxHeight {
    /// Unbounded (`f32::MAX`) so `popover::place` (`anchored_fit`) shows every item and clamps to
    /// viewport bounds.
    Unbounded,
    /// Grow up to `rows` rows at the active pointer's `MENU` row height.
    Rows(f32),
    /// Fixed ceiling in points (e.g. `SELECT_MAX_H`).
    Fixed(f32),
}

impl MaxHeight {
    pub(super) fn resolve(self) -> f32 {
        match self {
            Self::Unbounded => f32::MAX,
            Self::Rows(rows) => super::menu_max_h(rows),
            Self::Fixed(h) => h,
        }
    }
}

/// How a drawn menu looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Look {
    /// `menu-v2`'s own: [`crate::popover::MENU`].
    #[default]
    Menu,
    /// `menu-v2`'s `appearance="standard"`, which Desktop's app menu takes.
    Standard,
}

/// Memoized `hug_width` on [`Menu`] so open-spring and hover frames never re-shape row text.
#[derive(Clone, Debug, Default)]
pub(super) struct CachedWidth(std::cell::Cell<Option<f32>>);

impl PartialEq for CachedWidth {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl CachedWidth {
    fn clear(&self) {
        self.0.set(None);
    }
}

/// A menu's rows, where it opens beside an element, and how narrow it may be.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub(super) label: String,
    pub(super) entries: Vec<Entry>,
    /// A picker's current value: checked, lit as the menu opens, and over the anchor natively.
    pub(super) selected: Option<String>,
    pub(super) align: Align,
    pub(super) min_w: f32,
    /// A fixed width, as a menu with `w-56` has.
    pub(super) width: Option<f32>,
    /// Optional height cap before rows scroll; `MaxHeight::Unbounded` (`f32::MAX`) lets
    /// `popover::place` (`anchored_fit`) show every item (including separators and optional
    /// actions) and clamp to viewport bounds.
    pub(super) max_h: MaxHeight,
    pub(super) look: Look,
    /// Which side of an element it opens on, flipping when it doesn't fit.
    pub(super) side: Side,
    /// Remembers the field focused as it opens, for its Edit items (`windows-menu.tsx`).
    pub(super) remembers_focus: bool,
    /// Leaves focus on the active field while open (touch text-field menus keep the soft keyboard).
    pub(super) keep_focus: bool,
    /// Its distance from the element it opens beside (Kobalte's `gutter`), when not the default.
    pub(super) gap: Option<f32>,
    /// Its rows' start padding, when not the look's (`.settings-server-switcher-menu`'s 8).
    pub(super) item_inset: Option<f32>,
    /// Its rows' end padding, when not the look's (`.session-options-menu`'s 30).
    pub(super) item_end: Option<f32>,
    /// The location card's rows (`session-location-card`): 2 apart, 8 in on both sides, and the
    /// card 4 to the start of its trigger (`shift={-4}`).
    pub(super) card: bool,
    /// A select's list (`select-v2-content`): its rows' look, height cap and narrowest.
    pub(super) select: bool,
    /// Home's row uses a 1 pt dropdown trigger at the pointer, not ContextMenu's virtual point.
    pub(super) pointer_trigger: bool,
    /// Optional host-defined tag (e.g. `session.message:<sid>:<mid>`) so [`PopupHost::menu_footer`]
    /// can append contextual plugin slot rows to drawn menus.
    pub(super) tag: Option<String>,
    pub(super) hug_w: CachedWidth,
}

impl Menu {
    /// `label` names the menu for assistive technology ("Session", "Theme").
    #[inline]
    /// Whether item `id`, at any depth, leaves the menu open when picked.
    pub(super) fn keeps_open(&self, id: &str) -> bool {
        self.entries.iter().any(|e| match e {
            Entry::Item(i) => i.id == id && i.keep_open,
            Entry::Sub(sub) => sub.menu.keeps_open(id),
            Entry::Separator | Entry::Group(_) => false,
        })
    }

    #[inline]
    pub fn new(label: impl Into<String>) -> Menu {
        Self::new_inner(label.into())
    }

    #[inline(never)]
    fn new_inner(label: String) -> Menu {
        Menu {
            label,
            entries: Vec::new(),
            selected: None,
            align: Align::Start,
            min_w: MIN_W,
            width: None,
            max_h: MaxHeight::Unbounded,
            look: Look::Menu,
            side: Side::Bottom,
            remembers_focus: false,
            keep_focus: false,
            gap: None,
            item_inset: None,
            item_end: None,
            card: false,
            select: false,
            pointer_trigger: false,
            tag: None,
            hug_w: CachedWidth::default(),
        }
    }

    pub(super) fn list_look(&self) -> crate::popover::Look {
        if self.card { super::CARD } else if self.select { super::SELECT } else { MENU }
    }

    pub(super) fn item_look(&self) -> crate::popover::Look {
        if self.card {
            super::CARD
        } else if self.select {
            super::SELECT
        } else {
            crate::popover::Look { pad_l: self.item_inset.unwrap_or(MENU.pad_l), pad_r: self.item_end.unwrap_or(MENU.pad_r), ..MENU }
        }
    }

    pub(super) fn sub_look(&self) -> crate::popover::Look {
        if self.card {
            super::CARD
        } else if self.select {
            super::SELECT
        } else {
            crate::popover::Look { pad_r: self.item_end.unwrap_or(MENU.pad_r), ..MENU }
        }
    }

    /// Attaches an opaque host tag read by [`PopupHost::menu_footer`].
    #[inline] pub fn tag(self, tag: impl Into<String>) -> Menu { self.tag_in(tag.into()) }
    #[inline(never)] fn tag_in(mut self, tag: String) -> Menu { self.tag = Some(tag); self }

    pub fn tag_str(&self) -> Option<&str> {
        self.tag.as_deref()
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// A picker: one checked-when-current row per `(id, title)`, lined up with the end of the
    /// select that opens it.
    #[inline]
    pub fn picker<I: Into<String>, T: Into<String>>(label: impl Into<String>, options: impl IntoIterator<Item = (I, T)>, selected: &str) -> Menu {
        let mut iter = options.into_iter();
        Self::picker_inner(label.into(), selected, iter.size_hint().0, &mut || {
            iter.next().map(|(id, title)| (id.into(), title.into(), true))
        })
    }

    /// [`Menu::picker`] whose rows can be disabled (`(id, title, enabled)`).
    #[inline]
    pub fn picker_some<I: Into<String>, T: Into<String>>(label: impl Into<String>, options: impl IntoIterator<Item = (I, T, bool)>, selected: &str) -> Menu {
        let mut iter = options.into_iter();
        Self::picker_inner(label.into(), selected, iter.size_hint().0, &mut || {
            iter.next().map(|(id, title, enabled)| (id.into(), title.into(), enabled))
        })
    }

    #[inline(never)]
    fn picker_inner(
        label: String,
        selected: &str,
        reserve: usize,
        next: &mut dyn FnMut() -> Option<(String, String, bool)>,
    ) -> Menu {
        let mut menu = Menu {
            selected: Some(selected.to_owned()),
            min_w: SELECT_MIN_W,
            max_h: MaxHeight::Fixed(SELECT_MAX_H),
            select: true,
            align: Align::End,
            ..Menu::new_inner(label)
        };
        menu.entries.reserve(reserve);
        while let Some((id, title, enabled)) = next() {
            let on = id == selected;
            menu.entries.push(Entry::Item(Item::new_inner(id, title).checked(on).enabled(enabled)));
        }
        menu
    }

    pub fn item(mut self, item: Item) -> Menu {
        self.hug_w.clear();
        self.entries.push(Entry::Item(item));
        self
    }

    #[inline] pub fn items(self, items: impl IntoIterator<Item = Item>) -> Menu { self.items_in(&mut items.into_iter()) }
    #[inline(never)]
    fn items_in(mut self, items: &mut dyn Iterator<Item = Item>) -> Menu {
        self.hug_w.clear();
        self.entries.extend(items.map(Entry::Item));
        self
    }

    pub fn separator(mut self) -> Menu {
        self.hug_w.clear();
        self.entries.push(Entry::Separator);
        self
    }

    /// A group's title above the rows that follow.
    #[inline] pub fn group(self, title: impl Into<String>) -> Menu { self.group_in(title.into()) }
    #[inline(never)]
    fn group_in(mut self, title: String) -> Menu {
        self.hug_w.clear();
        self.entries.push(Entry::Group(title));
        self
    }

    /// Draws the menu this wide, whatever its rows.
    pub fn width(mut self, w: f32) -> Menu {
        self.width = Some(w);
        self
    }

    /// Lets the menu grow to `rows` rows before they scroll.
    pub fn rows_before_scroll(mut self, rows: f32) -> Menu {
        self.max_h = MaxHeight::Rows(rows);
        self
    }

    /// A row titled `title` that opens `menu` beside it; its items answer the same `pick`.
    #[inline] pub fn submenu(self, id: impl Into<String>, title: impl Into<String>, menu: Menu) -> Menu { self.push_sub(id.into(), title.into(), menu, None, true, None) }

    /// [`Menu::submenu`] with a muted trailing value label before the chevron (`Menu.SubTrigger shortcut`).
    #[inline] pub fn submenu_value(self, id: impl Into<String>, title: impl Into<String>, value: impl Into<String>, menu: Menu) -> Menu { self.push_sub(id.into(), title.into(), menu, None, true, Some(value.into())) }

    /// [`Menu::submenu`] that may be disabled (stays visible at disabled opacity and never opens).
    #[inline] pub fn submenu_enabled(self, id: impl Into<String>, title: impl Into<String>, enabled: bool, menu: Menu) -> Menu { self.push_sub(id.into(), title.into(), menu, None, enabled, None) }

    /// [`Menu::submenu`] led by `glyph`, as the location card's branch and folder rows are.
    #[inline] pub fn submenu_icon(self, id: impl Into<String>, title: impl Into<String>, glyph: &'static Icon, menu: Menu) -> Menu { self.push_sub(id.into(), title.into(), menu, Some(Glyph::Ink(glyph.into())), true, None) }

    /// [`Menu::submenu_icon`] for a filesystem path that truncates parent folders while keeping
    /// the final separator + segment whole (`session-identity-header.tsx:404-407`).
    #[inline] pub fn submenu_path(self, id: impl Into<String>, path: impl Into<String>, glyph: &'static Icon, menu: Menu) -> Menu { let title = path.into(); self.push_sub_path(id.into(), title, glyph, menu) }

    #[inline(never)]
    fn push_sub(mut self, id: String, title: String, menu: Menu, glyph: Option<Glyph>, enabled: bool, note: Option<String>) -> Menu {
        self.hug_w.clear();
        self.entries.push(Entry::Sub(Box::new(Sub { id, title, menu, glyph, enabled, split_at: None, note })));
        self
    }

    #[inline(never)]
    fn push_sub_path(mut self, id: String, title: String, glyph: &'static Icon, menu: Menu) -> Menu {
        self.hug_w.clear();
        let split_at = title.rfind(['/', '\\']).filter(|&i| i > 0);
        self.entries.push(Entry::Sub(Box::new(Sub { id, title, menu, glyph: Some(Glyph::Ink(glyph.into())), enabled: true, split_at, note: None })));
        self
    }

    /// Opens above the element, or below it when there's no room (`placement="top-*"`).
    pub fn above(mut self) -> Menu {
        self.side = Side::Top;
        self
    }

    /// At least `w` wide, as menu-v2's content is 160 pt (`menu.css:12`).
    pub fn min_width(mut self, w: f32) -> Menu {
        self.min_w = w;
        self
    }

    /// As wide as its widest row (`menu-v2`'s `w-max`), its entries added, and at least its
    /// [`Menu::min_width`].
    pub fn hug(mut self) -> Menu {
        self.width = Some(hug_width(&self).max(self.min_w));
        self
    }

    /// Beside an element, which of its edges the drawn menu lines up with (its start by default).
    pub fn align(mut self, align: Align) -> Menu {
        self.align = align;
        self
    }

    /// Opens `gap` from its element rather than 4 (`gutter={6}`).
    pub fn gap(mut self, gap: f32) -> Menu {
        self.gap = Some(gap);
        self
    }

    /// Its rows start `pad` in rather than the look's 12.
    pub fn item_inset(mut self, pad: f32) -> Menu {
        self.hug_w.clear();
        self.item_inset = Some(pad);
        self
    }

    /// Its rows end `pad` in rather than the look's 6.
    pub fn item_end(mut self, pad: f32) -> Menu {
        self.hug_w.clear();
        self.item_end = Some(pad);
        self
    }

    /// The location card's look (`session-location-card`).
    pub fn card(mut self) -> Menu {
        self.hug_w.clear();
        self.card = true;
        self
    }

    pub fn pointer_trigger(mut self) -> Menu {
        self.pointer_trigger = true;
        self
    }

    /// Drawn in menu-v2's standard look, at least `min_w` wide, as Desktop's app menu is.
    pub fn standard(mut self, min_w: f32) -> Menu {
        self.look = Look::Standard;
        self.min_w = min_w;
        self
    }

    /// Remembers the field focused as it opens ([`super::Popup::remembered`]), so its Edit items
    /// reach it, as Desktop's app menu puts focus back before it runs them (`windows-menu.tsx:50-70`).
    pub fn remembers_focus(mut self) -> Menu {
        self.remembers_focus = true;
        self
    }

    /// Opens without moving focus away from the active text field, keeping the soft keyboard and
    /// selection intact on touch devices.
    pub fn keep_focus(mut self) -> Menu {
        self.keep_focus = true;
        self
    }

    /// Converts this menu into a native [`PopupMenu`] for `Tx::popup_menu`.
    pub fn native(&self) -> PopupMenu {
        let menu = self.entries.iter().fold(PopupMenu::new(), |m, e| match e {
            Entry::Item(i) => m.item(PopupItem::new(i.id.clone(), i.title.clone()).enabled(i.enabled).checked(i.checked)),
            Entry::Separator => m.separator(),
            Entry::Group(title) => m.item(PopupItem::new(["group-", title.as_str()].concat(), title.clone()).enabled(false)),
            Entry::Sub(sub) if sub.enabled => m.submenu(sub.title.clone(), sub.menu.native()),
            Entry::Sub(sub) => m.item(PopupItem::new(sub.id.clone(), sub.title.clone()).enabled(false)),
        });
        match &self.selected {
            Some(id) => menu.selected(id.clone()),
            None => menu,
        }
    }

    /// Converts a Rune [`PopupMenu`] (such as a text-field context menu delivered via
    /// `App::on_field_menu` or a selection/link/pop-up menu delivered via `App::on_popup_menu`)
    /// into a drawn [`Menu`], preserving item enablement, checks, localized shortcut labels,
    /// separators, and nested submenus.
    #[inline] pub fn from_popup_menu(label: impl Into<String>, popup: &PopupMenu) -> Menu { Self::from_popup_menu_in(label.into(), popup) }
    #[inline(never)]
    fn from_popup_menu_in(label: String, popup: &PopupMenu) -> Menu {
        let mut menu = convert_popup_entries(Menu::new_inner(label), popup.entries(), "");
        menu.selected = popup.selected_id().map(str::to_owned);
        menu
    }

    pub(super) fn item_at(&self, n: usize) -> Option<&Item> {
        match self.entries.get(n)? {
            Entry::Item(i) => Some(i),
            _ => None,
        }
    }

    pub(super) fn sub_at(&self, n: usize) -> Option<&Menu> {
        match self.entries.get(n)? {
            Entry::Sub(sub) if sub.enabled => Some(&sub.menu),
            _ => None,
        }
    }

    /// Row `n`'s title, for a letter that lights it: an item's or a submenu's.
    pub(super) fn title_at(&self, n: usize) -> Option<&str> {
        match self.entries.get(n)? {
            Entry::Item(i) => Some(&i.title),
            Entry::Sub(sub) => Some(&sub.title),
            _ => None,
        }
    }

    /// The enabled rows' indices, in order: items and submenus.
    pub(super) fn offered(&self) -> Vec<usize> {
        (0..self.entries.len()).filter(|&n| self.item_at(n).is_some_and(|i| i.enabled) || self.sub_at(n).is_some()).collect()
    }
}

pub(super) fn row_key(id: &str) -> String {
    ["popup-item-", id].concat()
}

/// The key of row `n` of `menu`: an item's or a submenu's.
pub(super) fn key_at(menu: &Menu, n: usize) -> Option<String> {
    match menu.entries.get(n)? {
        Entry::Item(i) => Some(row_key(&i.id)),
        Entry::Sub(sub) => Some(row_key(&sub.id)),
        _ => None,
    }
}

/// The widest row of `menu`, its glyph, label and shortcut with the row's padding and the
/// surface's inset.
pub(super) fn hug_width(menu: &Menu) -> f32 {
    if let Some(cached) = menu.hug_w.0.get() {
        return cached;
    }
    let list_look = menu.list_look();
    let item_look = menu.item_look();
    let sub_look = menu.sub_look();
    let ui = crate::style::UI;
    let ui_med = crate::style::UI_MED;
    let diff_count = TextStyle::new(14.0, 440.0).mono().lh(21.0);
    let w = |s: &str, st| rune::text::measure(s, &[], st, None).0;
    let rows = menu.entries.iter().map(|e| match e {
        Entry::Item(i) => {
            let font = if i.medium { ui_med } else { ui };
            let lead = if i.glyph.is_some() || i.project.is_some() { 16.0 + item_look.gap } else { 0.0 };
            let check = if i.checked || matches!(i.glyph, Some(Glyph::Status(_))) { item_look.gap + 16.0 } else { 0.0 };
            let keycaps = if i.keycaps.is_empty() { 0.0 } else { item_look.gap + crate::keycap::chord_width(&i.keycaps, crate::keycap::Size::Md) };
            let hint = i.hint.as_deref().map_or(0.0, |t| 4.0 + with_prefixed_key("· ", t, |s| w(s, ui)));
            let note = i.note.as_deref().map_or(0.0, |t| 2.0 * item_look.gap + w(t, ui));
            let diff = i.diff.map_or(0.0, |(a, d)| item_look.gap + w("·", ui) + 8.0 + with_u64_key("+", u64::from(a), |s| w(s, diff_count)) + 8.0 + with_u64_key("-", u64::from(d), |s| w(s, diff_count)));
            item_look.pad_l + lead + w(&i.title, font) + hint + note + diff + check + keycaps + item_look.pad_r
        }
        Entry::Group(t) => MENU.pad_l + w(t, GROUP) + MENU.pad_r,
        Entry::Sub(sub) => {
            let lead = sub.glyph.as_ref().and_then(Glyph::mono).map_or(0.0, |_| 16.0 + sub_look.gap);
            let note = sub.note.as_deref().map_or(0.0, |t| 2.0 * sub_look.gap + w(t, ui));
            sub_look.pad_l + lead + w(&sub.title, ui) + note + sub_look.gap + 16.0 + sub_look.pad_r
        }
        Entry::Separator => 0.0,
    });
    // `w-max` with no border (`menu.css:6-18`: the ring is the box shadow, outside the box);
    // round up so sub-pixel glyph advances never trigger `truncate_fade` in tight layouts.
    let total = (rows.fold(0.0, f32::max) + 2.0 * list_look.inset).ceil();
    menu.hug_w.0.set(Some(total));
    total
}

fn convert_popup_entries(mut menu: Menu, entries: &[PopupEntry], prefix: &str) -> Menu {
    for (idx, entry) in entries.iter().enumerate() {
        match entry {
            PopupEntry::Item(item) => {
                let mut row = Item::new(item.id(), item.title()).enabled(item.is_enabled()).checked(item.is_checked());
                if let Some(shortcut) = item.key_equivalent_shortcut() {
                    let raw = shortcut.to_string();
                    if let Ok(chord) = raw.parse::<rune::Chord>() {
                        row = row.keycaps(crate::keymap::base::caps(chord)).shortcut(crate::keymap::base::label(chord));
                    } else {
                        row = row.shortcut(raw);
                    }
                }
                menu = menu.item(row);
            }
            PopupEntry::Separator => menu = menu.separator(),
            PopupEntry::Submenu { title, menu: sub, enabled } => {
                let mut idx_buf = [0u8; 20];
                let sub_id = [prefix, "sub-", format_u64(idx as u64, &mut idx_buf)].concat();
                let sub_prefix = [sub_id.as_str(), "-"].concat();
                let converted = convert_popup_entries(Menu::new(title.clone()), sub.entries(), &sub_prefix);
                menu = menu.submenu_enabled(sub_id, title.clone(), *enabled, converted);
            }
            _ => {}
        }
    }
    menu
}
