//! `UiArena`: PsychoScript builds `rune::El`s directly through zero-copy direct host functions,
//! with zero intermediate VNode tree. `view.Memo` wraps `rune::memo::memo_with_hash`,
//! `ui.virtualList` wraps `El::virtual_rows`, and frozen style objects (`Object.freeze`) are
//! decoded once per VM via [`Templates`].

pub(crate) mod host;
pub(crate) mod motion;
pub(crate) mod nodes;
pub(crate) mod props;
pub(crate) mod rows;
pub(crate) mod values;
pub(crate) mod view;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::bridge::{FnHandle, HostCtx, Key, Val};
use rune::{Color, El};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::handle::{PinGuard, Record};
use crate::script::Inner;

/// Maps a colour token name to a `Color` for the current light or dark appearance.
pub type Palette = Rc<dyn Fn(&str, bool) -> Option<Color>>;

/// Rune's built-in `tok::theme` colours under kebab-case token names.
pub fn default_palette() -> Palette {
    let themes = [rune::tok::theme(false), rune::tok::theme(true)];
    Rc::new(move |name, dark| {
        let t = &themes[usize::from(dark)];
        Some(match name {
            "bg" => t.bg,
            "card" => t.card,
            "card-border" => t.card_border,
            "text" => t.text,
            "text-secondary" => t.text_secondary,
            "separator" => t.separator,
            "hover" => t.hover,
            "press" => t.press,
            "control-off" => t.control_off,
            "control-track" => t.control_track,
            "indicator" => t.indicator,
            _ => return None,
        })
    })
}

/// A pinned JS callback held by a rendered element (`onPress`, `onHover`, `renderRow`, etc.).
pub(crate) struct Callback {
    pub(crate) func: FnHandle,
    _guard: Rc<PinGuard>,
    pub(crate) vm: u64,
    pub(crate) script: Weak<Inner>,
}

/// Reports an unknown prop: hard error in debug builds, one-time warning in release.
pub(crate) fn unknown_prop(env: &Env, node: Option<&str>, name: &str) -> Result<(), String> {
    let escaped;
    let name = if name.contains('\0') {
        escaped = name.replace('\0', "\\0");
        escaped.as_str()
    } else {
        name
    };
    let message = match node {
        Some(node) => format!("ui.{node}: unknown prop `{name}`"),
        None => format!("unknown prop `{name}`"),
    };
    if cfg!(debug_assertions) {
        return Err(message);
    }
    env.warn_once(format!("{message} (ignored)"));
    Ok(())
}

pub(crate) type Resolved = Vec<(Box<str>, Color)>;

/// Per-render environment shared across all `ui.*` calls in one render pass.
pub(crate) struct Env {
    pub(crate) script: Weak<Inner>,
    pub(crate) vm: u64,
    pub(crate) render: u64,
    pub(crate) salt: u64,
    pub(crate) version: u64,
    pub(crate) dark: bool,
    pub(crate) reduced_motion: bool,
    pub(crate) memo_failed: Cell<bool>,
    pub(crate) palette: Palette,
    pub(crate) shadows: Option<crate::options::Shadows>,
    pub(crate) text: rune::TextStyle,
    pub(crate) weights: [f32; 4],
    pub(crate) garbage: Weak<RefCell<Vec<u64>>>,
    pub(crate) prefix: Rc<str>,
    pub(crate) surface: Rc<str>,
    pub(crate) list_seq: Cell<u32>,
    pub(crate) each_seq: Cell<u32>,
    pub(crate) nodes: Rc<[host::HostNode]>,
    pub(crate) warned: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) keys: Rc<props::PropKeys>,
    pub(crate) colors: RefCell<Resolved>,
    pub(crate) templates: Rc<RefCell<Templates>>,
    pub(crate) recording: RefCell<Option<Resolved>>,
}

/// Cache of nodes decoded from `Object.freeze(...)` style objects, keyed by `(obj_id, kind)`.
#[derive(Default)]
pub(crate) struct Templates(FxHashMap<(u32, u8), Template>);

const TEMPLATES_CAP: usize = 1024;

pub(crate) struct Template {
    el: El,
    under: El,
    props: props::Props,
    dark: bool,
    reduced_motion: bool,
    colors: Vec<(Box<str>, Color)>,
    checked: Cell<u64>,
    _pinned: Rc<PinGuard>,
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum Reuse {
    Whole(El),
    Under(El, props::Props),
}

impl Templates {
    pub(crate) fn get(&self, key: (u32, u8), env: &Env, layered: bool) -> Option<Reuse> {
        let t = self.0.get(&key)?;
        if t.checked.get() != env.render {
            let holds = t.dark == env.dark
                && t.reduced_motion == env.reduced_motion
                && t.colors.iter().all(|(n, c)| env.resolve(n).ok() == Some(*c));
            if !holds {
                return None;
            }
            t.checked.set(env.render);
        }
        Some(if layered {
            Reuse::Under(t.under.clone(), t.props.clone())
        } else {
            Reuse::Whole(t.el.clone())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(
        &mut self,
        ctx: &mut HostCtx<'_>,
        style_val: Val,
        key: (u32, u8),
        env: &Env,
        el: El,
        under: El,
        props: props::Props,
        colors: Vec<(Box<str>, Color)>,
    ) {
        if self.0.len() >= TEMPLATES_CAP {
            self.0.clear();
        }
        let h = ctx.pin_val(style_val);
        let pinned = PinGuard::new(h.raw(), env.vm, env.garbage.clone());
        self.0.insert(
            key,
            Template {
                el,
                under,
                props,
                dark: env.dark,
                reduced_motion: env.reduced_motion,
                colors,
                checked: Cell::new(env.render),
                _pinned: pinned,
            },
        );
    }
}

/// Type-erased event attachment functions specialized for the window's state type `S`.
pub(crate) struct Attach {
    pub(crate) press: fn(&mut El, Rc<Callback>, Option<Rc<str>>, Fields),
    pub(crate) middle: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) hover: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) scroll: fn(El, Rc<Callback>, Option<Rc<str>>) -> El,
    pub(crate) rows: fn(El, rows::Spec) -> El,
    pub(crate) reload: fn(El, Weak<Inner>) -> El,
}

pub(crate) type Fields = Rc<[(&'static str, crate::Data)]>;

pub(crate) fn attach<S: 'static>() -> &'static Attach {
    const {
        &Attach {
            press: press::<S>,
            middle: middle::<S>,
            hover: hover::<S>,
            scroll,
            rows: rows::attach::<S>,
            reload: reload::<S>,
        }
    }
}

fn press<S: 'static>(el: &mut El, cb: Rc<Callback>, key: Option<Rc<str>>, fields: Fields) {
    el.set_on_press_tx(move |s: &mut S, tx| run_press(s, tx, &cb, key.as_deref(), &fields));
}

pub(crate) fn run_press<S: 'static>(
    s: &mut S,
    tx: &mut rune::Tx,
    cb: &Rc<Callback>,
    key: Option<&str>,
    fields: &Fields,
) {
    if let Some(script) = cb.script.upgrade() {
        let mods = tx.mods();
        let event = Event {
            fields: fields.clone(),
            ..Event::press(key, mods.shift, mods.alt, mods.cmd)
        };
        script.around_write(s, Some(tx), |tx| script.handle(cb, event, tx));
    }
}

fn middle<S: 'static>(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.on_middle_press(move |s: &mut S, tx: &mut rune::Tx| {
        if let Some(script) = cb.script.upgrade() {
            let mods = tx.mods();
            let event = Event {
                kind: "middle-press",
                ..Event::press(key.as_deref(), mods.shift, mods.alt, mods.cmd)
            };
            script.around_write(s, Some(tx), |tx| script.handle(&cb, event, tx));
        }
    })
}

fn hover<S: 'static>(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.on_hover_change(move |s: &mut S, on: bool, tx: &mut rune::Tx| {
        if let Some(script) = cb.script.upgrade() {
            let event = Event {
                kind: "hover",
                key: key.as_deref(),
                mods: None,
                rows: None,
                entered: Some(on),
                scroll: None,
                fields: Rc::new([]),
            };
            script.around_write(s, Some(tx), |tx| script.handle(&cb, event, tx));
        }
    })
}

fn scroll(el: El, cb: Rc<Callback>, key: Option<Rc<str>>) -> El {
    el.bind_path(move |path, patch| {
        let path: Rc<str> = path.into();
        let cb = cb.clone();
        let key = key.clone();
        patch.on_scroll_offset(move |at| {
            if let Some(script) = cb.script.upgrade() {
                script.queue_scroll(&path, &cb, key.as_ref(), at);
            }
        });
    })
}

fn reload<S: 'static>(el: El, script: Weak<Inner>) -> El {
    el.on_press_tx(move |s: &mut S, tx| {
        if let Some(script) = script.upgrade() {
            script.around_write(s, Some(tx), |tx| {
                if let Some(tx) = tx {
                    script.reload_from_card(tx);
                }
            });
        }
    })
}

/// A `UiEvent` passed to JS event handlers.
pub(crate) struct Event<'a> {
    pub(crate) kind: &'static str,
    pub(crate) key: Option<&'a str>,
    pub(crate) mods: Option<(bool, bool, bool)>,
    pub(crate) rows: Option<(usize, usize)>,
    pub(crate) entered: Option<bool>,
    pub(crate) scroll: Option<rune::ScrollPos>,
    pub(crate) fields: Fields,
}

impl<'a> Event<'a> {
    pub(crate) fn press(key: Option<&'a str>, shift: bool, alt: bool, cmd: bool) -> Self {
        Event {
            kind: "press",
            key,
            mods: Some((shift, alt, cmd)),
            rows: None,
            entered: None,
            scroll: None,
            fields: Rc::new([]),
        }
    }

    pub(crate) fn to_val(&self, ctx: &mut HostCtx<'_>, keys: &props::PropKeys) -> Val {
        let cap = if self.scroll.is_some() { 7 } else { 6 } + self.fields.len();
        Record::build(ctx, cap, |r| {
            let kind_val = r.ctx().new_str(self.kind);
            r.key_val(keys.kind, kind_val);
            if let Some(key) = self.key {
                let kv = r.ctx().new_str(key);
                r.key_val(keys.key, kv);
            }
            if let Some((shift, alt, cmd)) = self.mods {
                r.key_val(keys.shift, Val::bool(shift));
                r.key_val(keys.alt, Val::bool(alt));
                r.key_val(keys.mod_key, Val::bool(cmd));
            }
            if let Some((first, last)) = self.rows {
                r.key_val(keys.first, Val::from(first));
                r.key_val(keys.last, Val::from(last));
            }
            if let Some(entered) = self.entered {
                r.key_val(keys.entered, Val::bool(entered));
            }
            if let Some(at) = self.scroll {
                r.key_val(keys.xy[0], Val::num(f64::from(at.offset[0])));
                r.key_val(keys.xy[1], Val::num(f64::from(at.offset[1])));
                r.key_val(keys.max_x, Val::num(f64::from(at.max[0])));
                r.key_val(keys.max_y, Val::num(f64::from(at.max[1])));
                let fy = if at.max[1] > 0.0 && at.offset[1].is_finite() {
                    (at.offset[1] / at.max[1]).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                r.key_val(keys.fy, Val::num(f64::from(fy)));
            }
            for (name, value) in self.fields.iter() {
                r.data(name, value);
            }
        })
    }
}

/// One render's built elements, addressed by generation-tagged numeric handles (52-bit exact f64).
pub(crate) struct Arena {
    slots: Vec<Option<El>>,
    generation: u64,
}

pub(crate) struct Frame {
    pub(crate) arena: Arena,
    pub(crate) attach: &'static Attach,
    pub(crate) env: Rc<Env>,
}

thread_local! {
    static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static POOL: RefCell<Vec<Vec<Option<El>>>> = const { RefCell::new(Vec::new()) };
    static RENDERS: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn next_render() -> u64 {
    let n = RENDERS.get().wrapping_add(1);
    RENDERS.set(n);
    n
}

const SLOT_BITS: u32 = 20;
const SLOT_MASK: u64 = (1 << SLOT_BITS) - 1;
const GEN_MASK: u64 = 0xFFFF_FFFF; // 32-bit generation + 20-bit slot = 52 bits <= 53-bit f64 mantissa

pub(crate) fn with_frame<R>(attach: &'static Attach, env: Rc<Env>, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            if let Some(frame) = FRAMES.with_borrow_mut(Vec::pop) {
                let mut slots = frame.arena.slots;
                slots.clear();
                POOL.with_borrow_mut(|p| p.push(slots));
            }
        }
    }
    let generation = GENERATION.get().wrapping_add(1) & GEN_MASK;
    GENERATION.set(generation);
    let slots = POOL.with_borrow_mut(Vec::pop).unwrap_or_default();
    FRAMES.with_borrow_mut(|f| f.push(Frame { arena: Arena { slots, generation }, attach, env }));
    let _pop = Pop;
    f()
}

pub(crate) fn top<R>(f: impl FnOnce(&mut Frame) -> R) -> Option<R> {
    FRAMES.with_borrow_mut(|frames| frames.last_mut().map(f))
}

impl Frame {
    pub(crate) fn put(&mut self, el: El) -> Result<u64, String> {
        self.arena.put(el)
    }

    pub(crate) fn take(&mut self, handle: u64) -> Result<El, String> {
        self.arena.take(handle)
    }
}

impl Arena {
    pub(crate) fn put(&mut self, el: El) -> Result<u64, String> {
        let slot = self.alloc(el)?;
        Ok(self.handle(slot))
    }

    pub(crate) fn alloc(&mut self, el: El) -> Result<usize, String> {
        let slot = self.slots.len();
        if (slot as u64) >= SLOT_MASK {
            return Err("more than a million nodes in one render".into());
        }
        self.slots.push(Some(el));
        Ok(slot)
    }

    pub(crate) fn handle(&self, slot: usize) -> u64 {
        (self.generation << SLOT_BITS) | ((slot as u64) + 1)
    }

    pub(crate) fn get_mut(&mut self, slot: usize) -> &mut El {
        self.slots[slot].get_or_insert_with(rune::el)
    }

    pub(crate) fn split(&mut self, slot: usize) -> (Slots<'_>, &mut El) {
        let (before, rest) = self.slots.split_at_mut(slot);
        let el = rest[0].get_or_insert_with(rune::el);
        (Slots { slots: before, generation: self.generation }, el)
    }

    pub(crate) fn all(&mut self) -> Slots<'_> {
        Slots { slots: &mut self.slots, generation: self.generation }
    }

    pub(crate) fn take(&mut self, handle: u64) -> Result<El, String> {
        self.all()
            .slot(handle)?
            .take()
            .ok_or_else(|| "a node can only be placed once".to_owned())
    }
}

pub(crate) struct Slots<'a> {
    slots: &'a mut [Option<El>],
    generation: u64,
}

impl Slots<'_> {
    pub(crate) fn slot(&mut self, handle: u64) -> Result<&mut Option<El>, String> {
        let slot = ((handle & SLOT_MASK).wrapping_sub(1)) as usize;
        if (handle >> SLOT_BITS) != self.generation {
            return Err("a node from an earlier render can't be reused; build it again or use view.Memo".into());
        }
        self.slots.get_mut(slot).ok_or_else(|| "not a ui node".to_owned())
    }
}

/// Wraps a numeric arena handle into a minimal 1-field JS handle object.
#[inline]
pub(crate) fn wrap_handle(ctx: &mut HostCtx<'_>, handle_key: Key, handle: u64) -> Val {
    ctx.new_object_with(&[(handle_key, Val::num(handle as f64))])
}

/// Extracts the numeric arena handle from a JS element handle object.
#[inline]
pub(crate) fn unwrap_handle(ctx: &HostCtx<'_>, handle_key: Key, v: Val) -> Option<u64> {
    ctx.obj_get_f64(v, handle_key).map(|n| n as u64)
}

impl Env {
    pub(crate) fn resolve(&self, name: &str) -> Result<Color, String> {
        if let Some(c) = self.cached(name) {
            self.note(name, c);
            return Ok(c);
        }
        let c = if name.starts_with('#') {
            rune::color::hex(name).ok_or_else(|| format!("{name} is not a #rrggbb or #rrggbbaa colour"))?
        } else if let Some(c) = (self.palette)(name, self.dark) {
            c
        } else {
            self.warn_once(format!("unknown colour {name}"));
            Color::TRANSPARENT
        };
        self.colors.borrow_mut().push((name.into(), c));
        self.note(name, c);
        Ok(c)
    }

    fn note(&self, name: &str, c: Color) {
        if let Some(r) = self.recording.borrow_mut().as_mut() {
            r.push((name.into(), c));
        }
    }

    fn cached(&self, name: &str) -> Option<Color> {
        self.colors.borrow().iter().find(|(n, _)| &**n == name).map(|(_, c)| *c)
    }

    pub(crate) fn color(&self, name: &str) -> Option<Color> {
        if let Some(c) = self.cached(name) {
            self.note(name, c);
            return Some(c);
        }
        let c = (self.palette)(name, self.dark)?;
        self.colors.borrow_mut().push((name.into(), c));
        self.note(name, c);
        Some(c)
    }

    pub(crate) fn text_color(&self) -> Color {
        self.color("text").unwrap_or(if self.dark { Color::WHITE } else { Color::BLACK })
    }

    pub(crate) fn warn_once(&self, message: String) {
        if self.warned.borrow_mut().insert(message.clone())
            && let Some(script) = self.script.upgrade()
        {
            script.log(crate::LogLevel::Warn, &message);
        }
    }

    /// Pins a callable JS value as an auto-unpinning [`Callback`].
    pub(crate) fn reference(&self, ctx: &mut HostCtx<'_>, val: Val) -> Option<Rc<Callback>> {
        let func = ctx.pin_fn(val)?;
        Some(Rc::new(Callback {
            func,
            _guard: PinGuard::new(func.raw(), self.vm, self.garbage.clone()),
            vm: self.vm,
            script: self.script.clone(),
        }))
    }
}
