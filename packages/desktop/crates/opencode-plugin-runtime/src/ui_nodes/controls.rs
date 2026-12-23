//! Control `ui.*` host nodes split from `ui_nodes.rs`: `segmented`, `tabs`, `collapsible`, and `slider`.

use opencode_ui::palette::{Pal, kit};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, Spring, TextStyle, el, icon as rune_icon, row, text};
use rune_kit::{Collapsible, ControlSize, Slider};
use rune_psychoscript::{Data, NodeArgs, Press, Prop};

use super::data_display::badge_widget;
use super::{named_icon, p};

const MAX_TAB_ITEMS: usize = 64;

/// Resolves a press handler once without calling `NodeArgs::press_later` (which allocates `key`
/// as `Rc<str>`) when the prop is absent or not a JS function.
fn press_if_present(a: &NodeArgs, name: &str) -> Option<Press> {
    if matches!(a.get(name), Some(Prop::Function(_))) { a.press_later(name) } else { None }
}

fn control_size(raw: Option<&str>) -> ControlSize {
    match raw {
        Some("small") => ControlSize::Small,
        Some("large") => ControlSize::Large,
        _ => ControlSize::Regular,
    }
}

pub(super) fn segmented(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let value = a.string("value").unwrap_or_default();
    let show_labels = a.flag("showLabels");
    let Some(Data::List(items)) = a.data("items") else {
        return Err("ui.segmented needs items".into());
    };
    let on_change = press_if_present(a, "onChange");
    let mut track = row()
        .h(28.0)
        .center_y()
        .radius(6.0)
        .fill(pal.layer1)
        .box_shadow(Pal::ring_out(pal.border));
    for item in items.into_iter().take(MAX_TAB_ITEMS) {
        let id = item.get("id").as_str().unwrap_or_default();
        let help = item.get("label").as_str().unwrap_or_default();
        let icon_name = item.get("icon").as_str().filter(|s| !s.is_empty());
        let key = item.get("key").as_str().unwrap_or(id);
        let on = id == value;
        let show_text = show_labels || icon_name.is_none();
        let mut b = if show_text {
            row().key(key).h(28.0).px(10.0).gap(6.0).center_y().center()
        } else {
            el().key(key).size(40.0, 28.0).center()
        };
        b = b
            .radius(6.0)
            .motion(Spring::NONE)
            .fill(if on { pal.bg_base } else { Color::TRANSPARENT })
            .box_shadow(Pal::ring_out(if on { pal.q.border_strong } else { Color::TRANSPARENT }))
            .role("button")
            .checked(on)
            .label(help)
            .help(help)
            .hover_group();
        if let Some(name) = icon_name {
            b = b.child(
                rune_icon(named_icon(name), 16.0)
                    .color(if on { pal.icon } else { pal.icon_muted })
                    .group_color(pal.icon),
            );
        }
        if show_text && !help.is_empty() {
            b = b.child(
                text(help)
                    .font(TextStyle::new(12.0, if on { 530.0 } else { 440.0 }).lh(16.0))
                    .color(if on { pal.text } else { pal.muted }),
            );
        }
        track = track.child(if !on && let Some(cb) = &on_change {
            cb.attach(b, vec![("value", Data::String(id.to_owned()))])
        } else {
            b
        });
    }
    Ok(track)
}

pub(super) fn tabs(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let k = kit(&pal);
    let value = a.string("value").unwrap_or_default();
    let underline = a.string("variant") == Some("underline");
    let small = a.string("size") == Some("small");
    let h = if small { 26.0 } else { 32.0 };
    let px = if small { 8.0 } else { 10.0 };
    let font_size = if small { 12.0 } else { 13.0 };
    let Some(Data::List(items)) = a.data("items") else {
        return Err("ui.tabs needs items".into());
    };
    let on_change = press_if_present(a, "onChange");
    let mut bar = row().role("tablist").center_y().gap(if underline { 4.0 } else { 2.0 });
    if underline {
        bar = bar.border_sides([0.0, 0.0, 1.0, 0.0], pal.border_muted).border_layout();
    } else {
        bar = bar.p_all_or_pad(2.0, pal.layer1, pal.border);
    }
    for item in items.into_iter().take(MAX_TAB_ITEMS) {
        let id = item.get("id").as_str().unwrap_or_default();
        let label = item.get("label").as_str().unwrap_or_default();
        let icon_name = item.get("icon").as_str().filter(|s| !s.is_empty());
        let badge = item.get("badge").as_str().filter(|s| !s.is_empty());
        let disabled = item.get("disabled").as_bool() == Some(true);
        let active = id == value;
        let mut tab = with_prefixed_key("tab-", id, |key| row().key(key))
            .role("tab")
            .label(label)
            .focus_selected(active)
            .h(h)
            .px(px)
            .gap(6.0)
            .center_y()
            .motion(Spring::NONE)
            .disabled(disabled);
        if underline {
            let line = if active { pal.v2.icon_accent } else { Color::TRANSPARENT };
            tab = tab.border_sides([0.0, 0.0, 2.0, 0.0], line).border_layout();
            if !disabled && !active {
                tab = tab.hover(pal.hover);
            }
        } else {
            tab = tab
                .radius(5.0)
                .fill(if active { pal.bg_base } else { Color::TRANSPARENT })
                .box_shadow(Pal::ring_out(if active { pal.q.border_strong } else { Color::TRANSPARENT }));
            if !disabled && !active {
                tab = tab.hover(pal.hover);
            }
        }
        if let Some(name) = icon_name {
            tab = tab.child(
                rune_icon(named_icon(name), if small { 14.0 } else { 15.0 })
                    .color(if active { pal.icon } else { pal.icon_muted }),
            );
        }
        tab = tab.child(
            text(label)
                .font(TextStyle::new(font_size, if active { 530.0 } else { 440.0 }).lh(16.0))
                .color(if disabled {
                    pal.faint
                } else if active {
                    pal.text
                } else {
                    pal.muted
                })
                .truncate(),
        );
        if let Some(b) = badge {
            tab = tab.child(badge_widget(&k, b));
        }
        if disabled {
            tab = tab.layer_opacity(0.5);
        } else if !active && let Some(cb) = &on_change {
            tab = cb.attach(tab, vec![("value", Data::String(id.to_owned()))]);
        }
        bar = bar.child(tab);
    }
    Ok(bar)
}

trait PillBarExt {
    fn p_all_or_pad(self, pad: f32, fill: Color, border: Color) -> Self;
}

impl PillBarExt for El {
    fn p_all_or_pad(self, pad: f32, fill: Color, border: Color) -> Self {
        self.padding(pad).radius(7.0).fill(fill).box_shadow(Pal::ring_out(border))
    }
}

pub(super) mod wire_ops {
    use std::marker::PhantomData;
    #[cfg(not(target_arch = "wasm32"))]
    use std::path::PathBuf;

    use rune::{Chord, El, KeyEvent, PointerPress, Tx};
    use rune_kit::{Collapsible, Slider};
    use rune_psychoscript::{Data, Press};

    use super::super::{LayoutHost, LayoutObserver};

    pub(in super::super) struct Wire<S>(PhantomData<fn(&mut S)>);

    pub(in super::super) const fn wire<S: LayoutHost>() -> Wire<S> {
        Wire(PhantomData)
    }

    pub(in super::super) trait NodeWireOps: 'static {
        fn layout(&self, el: El, observer: LayoutObserver) -> El;
        fn context_menu(&self, el: El, press: Press) -> El;
        #[cfg(not(target_arch = "wasm32"))]
        fn file_drop(&self, el: El, press: Press) -> El;
        fn key(&self, el: El, keys: Vec<(Chord, String)>, press: Press) -> El;
        fn toggle(&self, c: Collapsible, press: Press, next: bool) -> Collapsible;
        fn slider_change(&self, s: Slider, press: Press) -> Slider;
    }

    const _: Option<&dyn NodeWireOps> = None;

    impl<S: LayoutHost> NodeWireOps for Wire<S> {
        fn layout(&self, el: El, observer: LayoutObserver) -> El {
            S::observe_layout(el, observer)
        }

        fn context_menu(&self, el: El, press: Press) -> El {
            el.on_secondary_press(move |s: &mut S, at: PointerPress, tx: &mut Tx| {
                press.run(
                    s,
                    tx,
                    vec![
                        ("x", Data::Number(f64::from(at.x))),
                        ("y", Data::Number(f64::from(at.y))),
                    ],
                );
            })
        }

        #[cfg(not(target_arch = "wasm32"))]
        fn file_drop(&self, el: El, press: Press) -> El {
            el.on_drop_files(move |s: &mut S, files: &[PathBuf], tx: &mut Tx| {
                let paths = files
                    .iter()
                    .map(|p| Data::String(p.to_string_lossy().into_owned()))
                    .collect();
                let (x, y) = tx
                    .drop_point()
                    .map_or((0.0, 0.0), |pt| (f64::from(pt.x), f64::from(pt.y)));
                press.run(
                    s,
                    tx,
                    vec![
                        ("paths", Data::List(paths)),
                        ("x", Data::Number(x)),
                        ("y", Data::Number(y)),
                    ],
                );
            })
        }

        fn key(&self, el: El, keys: Vec<(Chord, String)>, press: Press) -> El {
            el.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                let Some((_, name)) = keys.iter().find(|(chord, _)| chord.matches_tx(ev, tx)) else {
                    return false;
                };
                press.run(s, tx, vec![("keyName", Data::String(name.clone()))]);
                true
            })
        }

        fn toggle(&self, c: Collapsible, press: Press, next: bool) -> Collapsible {
            c.on_toggle_tx(move |s: &mut S, tx: &mut Tx| {
                press.run(s, tx, vec![("open", Data::Bool(next))]);
            })
        }

        fn slider_change(&self, s: Slider, press: Press) -> Slider {
            s.on_change_tx(move |state: &mut S, v: f32, committed: bool, tx: &mut Tx| {
                press.run(
                    state,
                    tx,
                    vec![
                        ("numberValue", Data::Number(f64::from(v))),
                        ("committed", Data::Bool(committed)),
                    ],
                );
            })
        }
    }
}

#[inline(never)]
fn collapsible_inner(wire: &dyn wire_ops::NodeWireOps, a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let k = kit(&pal);
    let title = a.string("title").unwrap_or_default().to_owned();
    let open = a.flag("open");
    let mut c = Collapsible::new(title, open).control_size(control_size(a.string("size")));
    if let Some(key) = a.string("key") {
        c = c.key(key);
    }
    if a.flag("ghost") {
        c = c.ghost();
    }
    match a.string("arrow") {
        Some("start") => c = c.arrow_start(),
        Some("end") => c = c.arrow_end(),
        _ => {}
    }
    if let Some(name) = a.string("icon").filter(|s| !s.is_empty()) {
        c = c.leading(rune_icon(named_icon(name), 15.0).color(pal.icon_muted));
    }
    if let Some(b) = a.string("badge").filter(|s| !s.is_empty()) {
        c = c.inline_trailing(badge_widget(&k, b));
    }
    for child in std::mem::take(&mut a.children) {
        c = c.child(child);
    }
    if let Some(cb) = press_if_present(a, "onToggle") {
        c = wire.toggle(c, cb, !open);
    }
    Ok(c.build(&k))
}

#[inline]
pub(super) fn collapsible<S: super::LayoutHost>(a: &mut NodeArgs) -> Result<El, String> {
    collapsible_inner(&wire_ops::wire::<S>(), a)
}

#[inline(never)]
fn slider_inner(wire: &dyn wire_ops::NodeWireOps, a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let k = kit(&pal);
    let finite_f32 = |v: f64| { let f = v as f32; f.is_finite().then_some(f) };
    let min_raw = a.number("min").and_then(finite_f32).unwrap_or(0.0);
    let max_raw = a.number("max").and_then(finite_f32).unwrap_or(100.0);
    let (min, max) = if max_raw > min_raw {
        (min_raw, max_raw)
    } else if (min_raw + 1.0).is_finite() && min_raw + 1.0 > min_raw {
        (min_raw, min_raw + 1.0)
    } else {
        (0.0, 1.0)
    };
    let value = a.number("value").and_then(finite_f32).unwrap_or(min).clamp(min, max);
    let step = a.number("step").and_then(finite_f32).filter(|s| *s > 0.0);
    let disabled = a.flag("disabled");
    let key = a.string("key").unwrap_or("slider").to_owned();
    let label = a.string("label");
    let show_value = a.flag("showValue");
    let mut s = Slider::new(key, value)
        .range(min..=max)
        .control_size(control_size(a.string("size")))
        .disabled(disabled)
        .fill();
    if let Some(st) = step {
        s = s.step(st);
    }
    if let Some(l) = label {
        s = s.label(l);
    } else if !show_value {
        s = s.hide_label();
    }
    if let Some(cb) = press_if_present(a, "onChange") {
        s = wire.slider_change(s, cb);
    }
    let built = s.build(&k);
    if !show_value {
        return Ok(built);
    }
    let readout = if step.is_some_and(|st| st.fract() == 0.0) {
        rune::el::text_fmt(format_args!("{}", value.round() as i64))
    } else {
        rune::el::text_fmt(format_args!("{value:.2}"))
    };
    Ok(row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(built.grow(1.0).shrink().min_w(0.0))
        .child(
            readout
                .font(TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\""))
                .color(pal.muted),
        ))
}

#[inline]
pub(super) fn slider<S: super::LayoutHost>(a: &mut NodeArgs) -> Result<El, String> {
    slider_inner(&wire_ops::wire::<S>(), a)
}