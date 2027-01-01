//! Home route, prompt and footer.

use opencode_store::{Catalog, Location, Parts};
use opencode_tui_ui::theme::tint;

use super::RouteView;

use crate::prelude::*;

const TIP_READS: Parts = Parts::catalogs(&[Catalog::Integration, Catalog::Provider, Catalog::Model]);

pub(crate) const LOGO_LEFT: [&str; 4] =
    ["                   ", "█▀▀█ █▀▀█ █▀▀█ █▀▀▄", "█__█ █__█ █^^^ █__█", "▀▀▀▀ █▀▀▀ ▀▀▀▀ ▀~~▀"];
pub(crate) const LOGO_RIGHT: [&str; 4] =
    ["             ▄     ", "█▀▀▀ █▀▀█ █▀▀█ █▀▀█", "█___ █__█ █__█ █^^^", "▀▀▀▀ ▀▀▀▀ ▀▀▀▀ ▀▀▀▀"];
pub(crate) const GO_RIGHT: [&str; 4] = ["    ", "█▀▀█", "█__█", "▀▀▀▀"];

pub struct Home {
    root: View,
    logo: View,
    prompt: crate::prompt::editor::Prompt,
    tip: Rc<ConnectTip>,
    /// A global form owns input while visible; the prompt must not take focus.
    forms: crate::features::home_forms::HomeForms,
    slot: Rc<RefCell<Rc<opencode_plugin::SlotMount>>>,
    footer: View,
}

impl Home {
    pub fn new(tui: &Tui) -> Self {
        let app = &tui.app;
        let theme = tui.page();
        let (width, height) = app.size();
        let logo = View::new(app).column().shrink(0.0);
        paint_logo(app, &logo, &theme, width, height);
        let update = View::new(app).column().shrink(0.0);
        crate::features::update_notification::mount(tui, &update);
        let prompt = crate::prompt::editor::mount(tui, None);
        let composer = View::new(app)
            .column()
            .width(Length::percent(100.0))
            .max_width(75)
            .z_index(1000)
            .padding_edge(Edge::Top, 1)
            .shrink(0.0)
            .child(prompt.root());
        let tip = Rc::new(ConnectTip::new(tui, &theme));
        tip.sync(tui, height, None);
        let spacer = || View::new(app).grow(1.0).min_height(0);
        let center = View::new(app)
            .column()
            .grow(1.0)
            .basis(Length::Auto)
            .align_items(Align::Center)
            .padding_x(padding(width))
            .child(&spacer())
            .child(&View::new(app).height(3).min_height(0).shrink(1.0))
            .child(&logo)
            .child(&View::new(app).height(1).shrink(0.0))
            .child(&update)
            .child(&composer)
            .child(&tip.root)
            .child(&spacer());
        let footer = View::new(app).column().width(Length::percent(100.0)).shrink(0.0);
        let slot = Rc::new(RefCell::new(Rc::new(footer_slot(tui, &footer))));
        let root = View::new(app).column().grow(1.0).basis(Length::Auto).min_height(0).child(&center).child(&footer);
        let forms = crate::features::home_forms::mount(tui, &root);
        let size = std::cell::Cell::new((width, height));
        let (footer_slot, painted, resized_tip) = (slot.clone(), logo.clone(), tip.clone());
        root.on_resize(bind!(tui, |tui, cx, _| {
            let (width, height) = cx.app().size();
            if size.replace((width, height)) == (width, height) {
                return;
            }
            center.padding_x(padding(width));
            paint_logo(&tui.app, &painted, &tui.page(), width, height);
            resized_tip.sync(&tui, height, None);
            let slot = footer_slot.borrow().clone();
            crate::plugins::host::changed(&tui, &Changes::everything(&tui.data), |changed| slot.sync(&*tui, changed));
            tui.app.request_redraw();
        }));
        Self { root, logo, prompt, tip, forms, slot, footer }
    }
}

struct ConnectTip {
    root: View,
    dot: Text,
    text: Text,
    location: RefCell<Option<Location>>,
}

impl ConnectTip {
    fn new(tui: &Tui, theme: &Theme) -> Self {
        let app = &tui.app;
        let dot = Text::new(app, "● ").shrink(0.0).fg(theme.text.feedback.warning.base);
        let text = Text::new(app, tip_spans(theme)).shrink(1.0).fg(theme.text.muted).wrap(WrapMode::Word);
        let row = View::new(app)
            .row()
            .max_width(Length::percent(100.0))
            .mouse_pointer(MousePointer::POINTER)
            .child(&dot)
            .child(&text);
        row.on_mouse(bind!(tui, |tui, _, event| {
            if event.kind == MouseEventKind::Up(MouseButton::Left) {
                tui.keymap.dispatch("provider.connect", None);
            }
        }));
        let root = View::new(app)
            .column()
            .width(Length::percent(100.0))
            .max_width(75)
            .align_items(Align::Center)
            .shrink(1.0)
            .min_height(0)
            .visible(false)
            .child(&row);
        Self { root, dot, text, location: RefCell::new(None) }
    }

    fn sync(&self, tui: &Tui, height: u16, changes: Option<&Changes>) {
        if height < 18 {
            self.root.visible(false);
            return;
        }
        let location = crate::features::location::active(tui);
        let moved = self.location.borrow().as_ref() != Some(&location);
        if let Some(changes) = changes
            && !moved
            && !changes.all()
            && !changes.location_parts(&location, TIP_READS)
        {
            return;
        }
        *self.location.borrow_mut() = Some(location.clone());
        let show = tui.data.read(|state| {
            let Some(data) = state.location(Some(&location)) else { return false };
            let (Some(integrations), Some(providers), Some(models)) = (&data.integration, &data.provider, &data.model)
            else {
                return false;
            };
            !crate::local::has_connected_provider(integrations, providers, models)
        });
        self.root.visible(show);
        if show {
            self.root.padding_edge(Edge::Top, if height < 24 { 1 } else { 3 });
        }
    }

    fn restyle(&self, theme: &Theme) {
        self.dot.fg(theme.text.feedback.warning.base);
        self.text.fg(theme.text.muted).set_text(tip_spans(theme));
    }
}

fn tip_spans(theme: &Theme) -> Vec<Span<'static>> {
    vec![
        Span::styled("Run ", Style::new().fg(theme.text.muted)),
        Span::styled("/connect", Style::new().fg(theme.text.base)),
        Span::styled(" to add a provider and start coding", Style::new().fg(theme.text.muted)),
    ]
}

fn footer_slot(tui: &Tui, footer: &View) -> opencode_plugin::SlotMount {
    crate::plugins::host::slot(tui, footer, opencode_plugin::slot::HOME_FOOTER, &Default::default())
}

impl RouteView for Home {
    fn root(&self) -> View {
        self.root.clone()
    }

    fn sync(&self, tui: &Tui, changes: &Changes) {
        crate::features::location::follow_default(tui);
        self.prompt.sync(tui, changes);
        self.tip.sync(tui, tui.app.size().1, Some(changes));
        let slot = self.slot.borrow().clone();
        crate::plugins::host::changed(tui, changes, |changed| slot.sync(tui, changed));
        // The last form closed: the prompt takes the keys back, after any open dialog.
        let closed = self.forms.sync(tui, changes);
        self.prompt.set_disabled(self.forms.active());
        if !closed {
            return;
        }
        if tui.dialogs.is_open() {
            tui.dialogs.refocus(self.prompt.textarea());
        } else {
            self.prompt.focus(tui);
        }
    }

    fn focus_target(&self) -> Option<AnyWidget> {
        (!self.forms.active()).then(|| self.prompt.textarea().as_any())
    }

    fn restyle(&self, tui: &Tui) -> bool {
        let (width, height) = tui.app.size();
        let theme = tui.page();
        paint_logo(&tui.app, &self.logo, &theme, width, height);
        self.tip.restyle(&theme);
        crate::features::update_notification::restyle(tui);
        self.prompt.restyle(tui);
        self.forms.restyle();
        // The footer's plugin claims take the theme in place; one that cannot mounts again with the footer.
        if !self.slot.borrow().restyle(tui) {
            self.footer.clear();
            *self.slot.borrow_mut() = Rc::new(footer_slot(tui, &self.footer));
        }
        true
    }
}

fn padding(width: u16) -> u16 {
    if width < 44 { 1 } else { 2 }
}

pub(crate) fn paint_logo(app: &App, logo: &View, theme: &Theme, width: u16, height: u16) {
    logo.clear();
    let muted = theme.text.muted;
    let base = theme.text.base;
    let line = |left: Option<&str>, right: Option<&str>| {
        let row = View::new(app).row().gap(1);
        if let Some(left) = left {
            row.add(&Text::new(app, spans(theme, left, muted, false)).selectable(false));
        }
        if let Some(right) = right {
            row.add(&Text::new(app, spans(theme, right, base, true)).selectable(false));
        }
        logo.add(&row);
    };
    if height < 12 {
        return;
    }
    if width < 22 {
        GO_RIGHT[1..].iter().for_each(|right| line(None, Some(right)));
        return;
    }
    if width < 44 {
        LOGO_LEFT[1..].iter().for_each(|left| line(Some(left), None));
        LOGO_RIGHT.iter().for_each(|right| line(None, Some(right)));
        return;
    }
    LOGO_LEFT.iter().zip(LOGO_RIGHT).for_each(|(left, right)| line(Some(left), Some(right)));
}

/// `renderLine`: one span per cell, so each shadow cell gets its own colors.
fn spans(theme: &Theme, line: &str, fg: Color, bold: bool) -> Vec<Span<'static>> {
    let shadow = tint(theme.background.base, fg, 0.25);
    let attributes = if bold { Attributes::BOLD } else { Attributes::NONE };
    line.chars()
        .map(|char| {
            let (text, style) = match char {
                '_' => (' ', Style::new().fg(fg).bg(shadow)),
                '^' => ('▀', Style::new().fg(fg).bg(shadow)),
                '~' => ('▀', Style::new().fg(shadow)),
                ',' => ('▄', Style::new().fg(shadow)),
                char => (char, Style::new().fg(fg)),
            };
            Span::styled(text.to_string(), style.add(attributes))
        })
        .collect()
}
