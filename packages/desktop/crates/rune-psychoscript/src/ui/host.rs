//! Host-defined `ui.<name>` nodes built directly from JS props and children via [`NodeArgs`].

use std::cell::Cell;
use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Key, Val};
use rune::{Color, El};

use super::nodes::{is_props_obj, take_children};
use super::props::{self, Atom, Props, Value};
use super::{Callback, Env, Frame, top, unwrap_handle, wrap_handle};
use crate::Data;

type BuildNode = dyn Fn(&mut NodeArgs) -> Result<El, String>;
type KnownProps = dyn Fn(&str) -> bool;

/// A node an app adds to `@rune/ui`: `ui.<name>(props?, children?)` or `ui.<name>(content, props?, children?)`.
#[derive(Clone)]
pub struct HostNode {
    pub(crate) name: String,
    pub(crate) build: Rc<BuildNode>,
    known: Option<Rc<KnownProps>>,
}

impl HostNode {
    pub fn new(
        name: impl Into<String>,
        build: impl Fn(&mut NodeArgs) -> Result<El, String> + 'static,
    ) -> Self {
        HostNode {
            name: name.into(),
            build: Rc::new(build),
            known: None,
        }
    }

    /// Declares known props for unknown-prop validation (error in debug, warn once in release).
    pub fn props(mut self, known: impl Fn(&str) -> bool + 'static) -> Self {
        self.known = Some(Rc::new(known));
        self
    }
}

/// Arguments received by a [`HostNode`]'s builder callback.
pub struct NodeArgs {
    content: Option<String>,
    props: Vec<(String, Prop)>,
    pub children: Vec<El>,
    attach: &'static super::Attach,
    env: Rc<Env>,
    used: Cell<u64>,
}

/// One prop passed to a host node.
#[derive(Clone)]
pub enum Prop {
    Bool(bool),
    Number(f64),
    String(String),
    Data(Data),
    Function(Handler),
}

/// A JS function prop a host node can attach to an element.
#[derive(Clone)]
pub struct Handler(Rc<Callback>);

/// A JS callback kept past the host node's build so elements built later can invoke it on press.
#[derive(Clone)]
pub struct Press {
    cb: Rc<Callback>,
    attach: &'static super::Attach,
    key: Option<Rc<str>>,
}

impl Press {
    pub fn attach(&self, el: El, fields: Vec<(&'static str, Data)>) -> El {
        let mut el = el;
        (self.attach.press)(&mut el, self.cb.clone(), self.key.clone(), fields.into());
        el
    }

    pub fn run<S: 'static>(&self, s: &mut S, tx: &mut rune::Tx, fields: Vec<(&'static str, Data)>) {
        super::run_press(s, tx, &self.cb, self.key.as_deref(), &fields.into());
    }
}

impl NodeArgs {
    fn key(&self) -> Option<Rc<str>> {
        self.props.iter().rev().find_map(|(k, v)| match v {
            Prop::String(s) if k == "key" => Some(s.as_str().into()),
            _ => None,
        })
    }

    pub fn content(&self) -> Option<&str> {
        self.content.as_deref()
    }

    pub fn get(&self, name: &str) -> Option<&Prop> {
        let i = self.props.iter().rposition(|(k, _)| k == name)?;
        if i < 64 {
            self.used.set(self.used.get() | (1 << i));
        }
        Some(&self.props[i].1)
    }

    fn read(&self) -> impl Iterator<Item = &str> {
        let used = self.used.get();
        self.props
            .iter()
            .enumerate()
            .filter(move |(i, _)| *i >= 64 || used & (1 << i) != 0)
            .map(|(_, (k, _))| k.as_str())
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        match self.get(name) {
            Some(Prop::Number(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn string(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Some(Prop::String(s)) => Some(s),
            _ => None,
        }
    }

    pub fn flag(&self, name: &str) -> bool {
        matches!(self.get(name), Some(Prop::Bool(true)))
    }

    pub fn data(&self, name: &str) -> Option<Data> {
        match self.get(name)? {
            Prop::Data(d) => Some(d.clone()),
            Prop::String(s) => Some(Data::String(s.clone())),
            Prop::Number(n) => Some(Data::Number(*n)),
            Prop::Bool(b) => Some(Data::Bool(*b)),
            Prop::Function(_) => None,
        }
    }

    pub fn color(&self, name: &str) -> Option<Color> {
        self.string(name).and_then(|c| self.env.resolve(c).ok())
    }

    pub fn palette(&self, name: &str) -> Option<Color> {
        self.env.color(name)
    }

    pub fn dark(&self) -> bool {
        self.env.dark
    }

    pub fn reduced_motion(&self) -> bool {
        self.env.reduced_motion
    }

    pub fn handler(&self, name: &str) -> Option<Handler> {
        match self.get(name) {
            Some(Prop::Function(h)) => Some(h.clone()),
            _ => None,
        }
    }

    pub fn on_press(&self, el: El, name: &str) -> El {
        let el = self.on_press_with(el, name, Vec::new());
        if self.flag("menuTrigger") && self.handler(name).is_some() {
            el.press_on_down()
        } else {
            el
        }
    }

    pub fn on_press_with(&self, el: El, name: &str, fields: Vec<(&'static str, Data)>) -> El {
        let key = self.key();
        match self.handler(name) {
            Some(h) => {
                let mut el = el;
                (self.attach.press)(&mut el, h.0, key, fields.into());
                el
            }
            None => el,
        }
    }

    pub fn press_later(&self, name: &str) -> Option<Press> {
        let key = self.key();
        self.handler(name).map(|h| Press { cb: h.0, attach: self.attach, key })
    }

    pub fn on_hover(&self, el: El, name: &str) -> El {
        let key = self.key();
        match self.handler(name) {
            Some(h) => (self.attach.hover)(el, h.0, key),
            None => el,
        }
    }
}

/// Registers every host node on the `@rune/ui` object.
pub(crate) fn install_host_nodes(ctx: &mut HostCtx<'_>, ui: Val, nodes: &[HostNode]) {
    for (index, node) in nodes.iter().enumerate() {
        let k = ctx.key(&node.name);
        let fn_val = ctx.new_local_fn(&node.name, move |ctx, args| ui_host(ctx, args, index));
        ctx.obj_set(ui, k, fn_val);
    }
}

fn ui_host(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> Result<Val, Val> {
    let lead = args.get(0).is_str();
    let content = lead.then(|| ctx.to_string_lossy(args.get(0)).unwrap_or_default());
    let first = usize::from(lead);

    let Some(el_handle_key) = top(|f| f.env.keys.el_handle) else {
        return Err(ctx.error("ui nodes can only be built while rendering"));
    };

    let is_el = |ctx: &HostCtx<'_>, v: Val| unwrap_handle(ctx, el_handle_key, v).is_some();
    let is_plain_props = |ctx: &HostCtx<'_>, v: Val| is_props_obj(ctx, v) && !is_el(ctx, v);

    let a_first = args.get(first);
    let props_val = is_plain_props(ctx, a_first).then_some(a_first);
    let over_val = if props_val.is_some() && is_plain_props(ctx, args.get(first + 1)) {
        Some(args.get(first + 1))
    } else {
        None
    };
    let next = if over_val.is_some() {
        first + 2
    } else if props_val.is_some() {
        first + 1
    } else {
        first
    };
    let a_next = args.get(next);
    let children_val = if ctx.is_array(a_next) || is_el(ctx, a_next) {
        Some(a_next)
    } else {
        None
    };

    let built = (|| -> Result<(u64, Key), String> {
        let (env, attach, node) = top(|frame| {
            let node = frame.env.nodes.get(index).cloned();
            (frame.env.clone(), frame.attach, node)
        })
        .ok_or("ui nodes can only be built while rendering")?;
        let node = node.ok_or("unknown host node")?;

        let mut budget = crate::data::MAX_VALUES;
        let mut props = Vec::new();
        if let Some(p) = props_val {
            collect_host_props(ctx, p, &env, &mut budget, &mut props);
        }
        if let Some(p) = over_val {
            collect_host_props(ctx, p, &env, &mut budget, &mut props);
        }

        let children = top(|frame| -> Result<Vec<El>, String> {
            match children_val {
                None => Ok(Vec::new()),
                Some(v) if is_el(ctx, v) => {
                    let h = unwrap_handle(ctx, el_handle_key, v).ok_or("not a ui node")?;
                    Ok(vec![frame.take(h)?])
                }
                Some(arr) => take_children(ctx, arr, frame),
            }
        })
        .ok_or("ui nodes can only be built while rendering")??;

        let mut node_args = NodeArgs {
            content,
            props,
            children,
            attach,
            env,
            used: Cell::new(0),
        };
        let el = (node.build)(&mut node_args).map_err(|e| format!("ui.{}: {e}", node.name))?;
        build_from(ctx, el, [props_val, over_val], &node_args, &node)
    })();

    let (handle, handle_key) = built.map_err(|msg| ctx.error(&msg))?;
    Ok(wrap_handle(ctx, handle_key, handle))
}

fn collect_host_props(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    env: &Env,
    budget: &mut usize,
    out: &mut Vec<(String, Prop)>,
) {
    let mut fn_entries: Vec<(usize, Val)> = Vec::new();
    ctx.obj_for_each(obj, |k, v| {
        let prop = match props::read(ctx, v).as_ref() {
            Value::Bool(b) => Some(Prop::Bool(b)),
            Value::Num(n) => Some(Prop::Number(n)),
            Value::Str(s) => Some(Prop::String(s.to_owned())),
            Value::Func => {
                fn_entries.push((out.len(), v));
                Some(Prop::Bool(false)) // placeholder replaced below once ctx borrow ends
            }
            Value::Nil => None,
            Value::Other(_) => Some(Prop::Data(Data::from_val_budget(ctx, v, budget))),
        };
        if let Some(p) = prop {
            out.push((k.to_owned(), p));
        }
    });
    for (idx, fv) in fn_entries {
        if let Some(cb) = env.reference(ctx, fv) {
            out[idx].1 = Prop::Function(Handler(cb));
        }
    }
}

fn build_from(
    ctx: &HostCtx<'_>,
    el: El,
    tables: [Option<Val>; 2],
    args: &NodeArgs,
    node: &HostNode,
) -> Result<(u64, Key), String> {
    top(|frame| {
        let Frame { arena, attach, env } = frame;
        let slot = arena.alloc(el)?;
        let mut p = Props::new(env);
        let mut err: Option<String> = None;
        for table in tables.into_iter().flatten() {
            let el = arena.get_mut(slot);
            ctx.obj_for_each_key(table, |key, name, val| {
                if err.is_some() {
                    return;
                }
                let own = args.read().any(|u| u == name);
                let is_unknown = |n: &str| !own && node.known.as_ref().is_some_and(|known| !known(n));
                match key.and_then(|k| env.keys.atom(k)) {
                    Some(Atom::OnPress | Atom::OnHover | Atom::OnMiddlePress | Atom::OnScroll) => {
                        if is_unknown(name)
                            && let Err(e) = super::unknown_prop(env, Some(&node.name), name)
                        {
                            err = Some(e);
                        }
                    }
                    Some(atom) if !own => {
                        if let Err(e) = p.decode_val(el, ctx, atom, val, env, false) {
                            err = Some(e);
                        }
                    }
                    None if is_unknown(name) => {
                        if let Err(e) = super::unknown_prop(env, Some(&node.name), name) {
                            err = Some(e);
                        }
                    }
                    _ => {}
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
        }
        p.finish(arena.get_mut(slot), env, false, None, attach);
        Ok((arena.handle(slot), env.keys.el_handle))
    })
    .unwrap_or_else(|| Err("ui nodes can only be built while rendering".into()))
}
