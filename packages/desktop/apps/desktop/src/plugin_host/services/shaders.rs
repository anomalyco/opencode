//! `Shaders` host service & per-window WGSL shader / `ColorMatrix` filter registry (`W9`, `#71573`).
//!
//! State lives in `PLUGIN_SHADERS: Slot<RefCell<ShaderStore>>` (zero `struct App` fields).
//! Parsing and indexed texture helpers live in `shaders/parse.rs`.

#![forbid(unsafe_code)]

mod parse;

use std::cell::RefCell;
use std::rc::Rc;

use opencode_kernel::Slot;
use opencode_plugin_runtime::bindings::services as svc_bindings;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::sources::Origin;
use opencode_plugin_spec as spec;
use rune::{ColorMatrix, El};
#[cfg(not(target_arch = "wasm32"))]
use rune::{
    ElementShader, Live, MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending, ShaderSpec,
    ShaderStatus, ShaderUniforms,
};
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::Data;
#[cfg(not(target_arch = "wasm32"))]
use rustc_hash::FxHashMap;

pub(crate) use self::parse::parse_color_filter;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use self::parse::{
    ResolvedTexture, TextureSlotRef, parse_pending, parse_texture_refs, parse_uniform_vec,
    resolve_texture_refs,
};
#[cfg(not(target_arch = "wasm32"))]
use self::parse::{normalize_rel_path, valid_entry_point};
use self::parse::{parse_target, sanitize_f32};
use super::{HostCtx, JsError, JsResult, Val, arg_opt_f64, arg_val, method, with_app};
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
const MAX_WGSL_BYTES: usize = 65_536;
#[cfg(not(target_arch = "wasm32"))]
const MAX_ENTRY_LEN: usize = 128;
#[cfg(not(target_arch = "wasm32"))]
const MAX_SHADERS_PER_PLUGIN: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const MAX_UNIFORMS_PER_PLUGIN: usize = 64;
const MAX_WINDOW_EFFECTS_PER_PLUGIN: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const UNIFORM_LANES: usize = MAX_SHADER_UNIFORM_FLOATS / 4;

/// Kernel slot owning all per-window plugin shaders, live uniform blocks, and target overrides.
pub(crate) static PLUGIN_SHADERS: Slot<RefCell<ShaderStore>> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct ShaderEntry {
    pub plugin: String,
    pub vm: Option<u64>,
    /// `ShaderSpec` already stores `Arc<str>` source/entry-point fields, so cloning shares WGSL bytes.
    pub spec: ShaderSpec,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(crate) struct UniformBlock {
    pub plugin: String,
    pub vm: Option<u64>,
    pub slots: [Live<[f32; 4]>; UNIFORM_LANES],
    pub len: u8,
}

#[cfg(not(target_arch = "wasm32"))]
impl UniformBlock {
    fn new(plugin: String, vm: Option<u64>, initial: &[f32]) -> Self {
        let mut flat = [0.0_f32; MAX_SHADER_UNIFORM_FLOATS];
        let count = initial.len().min(MAX_SHADER_UNIFORM_FLOATS);
        for (dst, &src) in flat.iter_mut().take(count).zip(initial) {
            *dst = if src.is_finite() { src } else { 0.0 };
        }
        let slots = std::array::from_fn(|i| {
            let b = i * 4;
            Live::new([flat[b], flat[b + 1], flat[b + 2], flat[b + 3]])
        });
        Self { plugin, vm, slots, len: count as u8 }
    }

    fn update(&mut self, values: &[f32], offset: usize) -> bool {
        if offset >= MAX_SHADER_UNIFORM_FLOATS {
            return true;
        }
        let end = offset.saturating_add(values.len()).min(MAX_SHADER_UNIFORM_FLOATS);
        let first_vec = offset / 4;
        let last_vec = end.saturating_sub(1) / 4;
        if end > offset {
            for vi in first_vec..=last_vec {
                let mut cur = self.slots[vi].get();
                let base = vi * 4;
                for (lane, slot_val) in cur.iter_mut().enumerate() {
                    let idx = base + lane;
                    if idx >= offset && idx < end {
                        let v = values[idx - offset];
                        *slot_val = if v.is_finite() { v } else { 0.0 };
                    }
                }
                self.slots[vi].set(cur);
            }
            if end as u8 > self.len {
                self.len = end as u8;
            }
        }
        true
    }

    pub(crate) fn append_to(&self, mut u: ShaderUniforms) -> ShaderUniforms {
        for slot in &self.slots {
            u = u.live_vec4(slot);
        }
        u
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct WindowShaderEntry {
    handle: u64,
    plugin: Rc<str>,
    vm: Option<u64>,
    target: spec::ShaderTarget,
    shader_id: String,
    uniforms: Option<Vec<f32>>,
    uniform_id: Option<String>,
    /// Retained indexed texture references, re-resolved on apply so pending images rebind automatically.
    texture_refs: Vec<Option<TextureSlotRef>>,
    clock: bool,
    pending: ShaderPending,
    order: f64,
}

#[derive(Clone)]
struct WindowFilterEntry {
    handle: u64,
    plugin: String,
    vm: Option<u64>,
    target: spec::ShaderTarget,
    matrix: ColorMatrix,
    order: f64,
}

#[derive(Default)]
pub(crate) struct ShaderStore {
    next_id: u64,
    version: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) shaders: FxHashMap<String, ShaderEntry>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) uniforms: FxHashMap<String, UniformBlock>,
    #[cfg(not(target_arch = "wasm32"))]
    statuses: FxHashMap<u64, ShaderStatus>,
    #[cfg(not(target_arch = "wasm32"))]
    window_shaders: Vec<WindowShaderEntry>,
    window_filters: Vec<WindowFilterEntry>,
}

impl ShaderStore {
    #[cfg(not(target_arch = "wasm32"))]
    fn alloc_id(&mut self, prefix: &str) -> String {
        self.next_id = self.next_id.saturating_add(1);
        format!("{prefix}_{}", self.next_id)
    }

    fn alloc_handle(&mut self) -> u64 {
        self.next_id = self.next_id.saturating_add(1);
        self.next_id
    }

    fn bump(&mut self) {
        self.version = self.version.saturating_add(1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn count_shaders(&self, plugin: &str) -> usize {
        self.shaders.values().filter(|e| e.plugin == plugin).count()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn count_uniforms(&self, plugin: &str) -> usize {
        self.uniforms.values().filter(|e| e.plugin == plugin).count()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn count_window_shaders(&self, plugin: &str) -> usize {
        self.window_shaders.iter().filter(|e| &*e.plugin == plugin).count()
    }

    fn count_window_filters(&self, plugin: &str) -> usize {
        self.window_filters.iter().filter(|e| e.plugin == plugin).count()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_plugin_file(app: &App, plugin_id: &str, rel_path: &str) -> Option<String> {
    let norm = normalize_rel_path(rel_path)?;
    if !norm.ends_with(".wgsl") {
        return None;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let pl = plugins.list.iter().find(|p| p.manifest.id == plugin_id)?;
    match &pl.origin {
        Origin::Dir { files, .. } => files.iter().find(|(p, _)| p == &norm).map(|(_, s)| s.clone()),
        Origin::Embedded { files, .. } => files.iter().find(|(p, _)| *p == norm).map(|(_, s)| (*s).to_owned()),
    }
}

fn schedule_slot_touch(app: &App) {
    app.later(Box::new(|s: &mut App, tx: &mut rune::Tx| {
        tx.instant();
        let _ = s.kernel.slots.try_get_mut(&PLUGIN_SHADERS);
        crate::plugin_host::bump();
    }));
}

pub(crate) fn version(app: &App) -> u64 {
    app.kernel
        .slots
        .try_untracked(&PLUGIN_SHADERS)
        .map_or(0, |c| c.borrow().version)
}

/// No-op on `wasm32`, where custom WGSL shaders cannot be registered or compiled.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn sync_statuses(_app: &App, _cx: &rune::Cx<App>) {}

/// Refreshes cached GPU compilation statuses from `cx` during the root window view.
/// Zero-cost when no plugin has registered a shader.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_statuses(app: &App, cx: &rune::Cx<App>) {
    let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_SHADERS) else { return };
    // Probe `cx.shader_status` under a shared borrow first (`Cx::shader_status` never touches
    // `PLUGIN_SHADERS`), avoiding any `Vec` allocation or `borrow_mut` on unchanged frames.
    let mut updates = Vec::new();
    {
        let store = cell.borrow();
        if store.shaders.is_empty() {
            return;
        }
        for entry in store.shaders.values() {
            let hash = entry.spec.content_hash();
            let status = cx.shader_status(&entry.spec);
            if store.statuses.get(&hash).copied() != Some(status) {
                updates.push((hash, status));
            }
        }
    }
    if !updates.is_empty() {
        let mut store = cell.borrow_mut();
        for (hash, status) in updates {
            store.statuses.insert(hash, status);
        }
        store.bump();
        drop(store);
        schedule_slot_touch(app);
    }
}

/// Applies active plugin window shader (highest `order` wins) and composed `ColorMatrix` filters
/// directly onto `el` via cold visual storage (zero tree-path shifts).
pub(crate) fn apply(app: &App, target: spec::ShaderTarget, mut el: El) -> El {
    let Some(cell) = app.kernel.slots.try_get(&PLUGIN_SHADERS) else {
        return el;
    };
    let store = cell.borrow();
    #[cfg(not(target_arch = "wasm32"))]
    if store.window_shaders.is_empty() && store.window_filters.is_empty() {
        return el;
    }
    #[cfg(target_arch = "wasm32")]
    if store.window_filters.is_empty() {
        return el;
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let best = store
            .window_shaders
            .iter()
            .filter(|e| e.target == target)
            .max_by(|a, b| {
                a.order
                    .total_cmp(&b.order)
                    .then_with(|| a.plugin.cmp(&b.plugin))
                    .then_with(|| a.handle.cmp(&b.handle))
            });
        if let Some(entry) = best {
            let textures = resolve_texture_refs(app, &entry.plugin, &entry.texture_refs, false);
            if let Some(shader) = build_element_shader(
                &store,
                &entry.plugin,
                &entry.shader_id,
                entry.uniforms.as_deref(),
                entry.uniform_id.as_deref(),
                &textures,
                entry.clock,
                entry.pending,
            ) {
                el = el.shader(shader);
            }
        }
    }

    let mut first: Option<(f64, u64, ColorMatrix)> = None;
    let mut extra: Vec<(f64, u64, ColorMatrix)> = Vec::new();
    for e in &store.window_filters {
        if e.target != target {
            continue;
        }
        let item = (e.order, e.handle, e.matrix);
        if !extra.is_empty() {
            extra.push(item);
        } else if let Some(prev) = first.take() {
            extra.push(prev);
            extra.push(item);
        } else {
            first = Some(item);
        }
    }
    let combined = if let Some((_, _, m)) = first {
        Some(m)
    } else if !extra.is_empty() {
        extra.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Some(extra.into_iter().fold(ColorMatrix::IDENTITY, |acc, (_, _, m)| acc.then(m)))
    } else {
        None
    };
    if let Some(combined) = combined
        && !combined.is_identity()
    {
        el = el.color_matrix(combined.canonicalize());
    }
    el
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_element_shader(
    store: &ShaderStore,
    plugin: &str,
    shader_id: &str,
    static_uniforms: Option<&[f32]>,
    uniform_id: Option<&str>,
    textures: &[ResolvedTexture],
    clock: bool,
    pending: ShaderPending,
) -> Option<ElementShader> {
    let entry = store.shaders.get(shader_id).filter(|e| e.plugin == plugin)?;
    let mut shader = ElementShader::new(&entry.spec)
        .clock(clock)
        .pending(pending);
    if let Some(uid) = uniform_id
        && let Some(block) = store.uniforms.get(uid).filter(|b| b.plugin == plugin)
    {
        shader = shader.uniforms(block.append_to(ShaderUniforms::new()));
    } else if let Some(vals) = static_uniforms {
        let mut u = ShaderUniforms::new();
        for &v in vals.iter().take(MAX_SHADER_UNIFORM_FLOATS) {
            u = u.f32(if v.is_finite() { v } else { 0.0 });
        }
        shader = shader.uniforms(u);
    }
    for tex in textures.iter().take(MAX_SHADER_TEXTURES) {
        shader = match tex.fit {
            Some(fit) => shader.texture_fit(&tex.pixels, fit),
            None => shader.texture(&tex.pixels),
        };
    }
    Some(shader)
}

pub(crate) fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    let Some(cell) = app.kernel.slots.try_get_mut(&PLUGIN_SHADERS) else { return };
    let mut store = cell.borrow_mut();
    let keep = |p: &str, vm: Option<u64>| p != plugin || (keep_vm.is_some() && vm == keep_vm);
    #[cfg(not(target_arch = "wasm32"))]
    let changed = {
        let before = (
            store.shaders.len(),
            store.uniforms.len(),
            store.window_shaders.len(),
            store.window_filters.len(),
        );
        store.shaders.retain(|_, v| keep(&v.plugin, v.vm));
        store.uniforms.retain(|_, v| keep(&v.plugin, v.vm));
        store.window_shaders.retain(|v| keep(&v.plugin, v.vm));
        store.window_filters.retain(|v| keep(&v.plugin, v.vm));
        let active_hashes: rustc_hash::FxHashSet<u64> =
            store.shaders.values().map(|e| e.spec.content_hash()).collect();
        store.statuses.retain(|h, _| active_hashes.contains(h));
        let after = (
            store.shaders.len(),
            store.uniforms.len(),
            store.window_shaders.len(),
            store.window_filters.len(),
        );
        before != after
    };
    #[cfg(target_arch = "wasm32")]
    let changed = {
        let before = store.window_filters.len();
        store.window_filters.retain(|v| keep(&v.plugin, v.vm));
        before != store.window_filters.len()
    };
    if changed {
        store.bump();
        crate::plugin_host::bump();
    }
}

#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(app: &App) -> usize {
    let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_SHADERS) else { return 0 };
    let store = cell.borrow();
    let filter_bytes = store.window_filters.capacity().saturating_mul(std::mem::size_of::<WindowFilterEntry>());
    #[cfg(target_arch = "wasm32")]
    {
        filter_bytes
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut total = store.shaders.capacity().saturating_mul(std::mem::size_of::<(String, ShaderEntry)>() + 1)
            + store.uniforms.capacity().saturating_mul(std::mem::size_of::<(String, UniformBlock)>() + 1)
            + store.window_shaders.capacity().saturating_mul(std::mem::size_of::<WindowShaderEntry>())
            + filter_bytes;
        for (k, e) in &store.shaders {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(e.plugin.capacity())
                .saturating_add(e.spec.source().len())
                .saturating_add(e.spec.entry_point().len());
        }
        for (k, u) in &store.uniforms {
            total = total.saturating_add(k.capacity()).saturating_add(u.plugin.capacity());
        }
        total
    }
}

fn make_contribution(ctx: &mut HostCtx<'_>, handle: u64, is_shader: bool) -> JsResult<Val> {
    let obj = ctx.new_object(2);
    method(ctx, obj, "Withdraw", move |_, _| {
        #[cfg(target_arch = "wasm32")]
        if is_shader {
            return Ok(Val::UNDEFINED);
        }
        let _ok = with_app("Shaders.Withdraw", |app| {
            let cell = app.kernel.slots.untracked(&PLUGIN_SHADERS);
            let mut store = cell.borrow_mut();
            #[cfg(not(target_arch = "wasm32"))]
            let removed = if is_shader {
                let n = store.window_shaders.len();
                store.window_shaders.retain(|e| e.handle != handle);
                store.window_shaders.len() != n
            } else {
                let n = store.window_filters.len();
                store.window_filters.retain(|e| e.handle != handle);
                store.window_filters.len() != n
            };
            #[cfg(target_arch = "wasm32")]
            let removed = {
                let n = store.window_filters.len();
                store.window_filters.retain(|e| e.handle != handle);
                store.window_filters.len() != n
            };
            if removed {
                store.bump();
                drop(store);
                schedule_slot_touch(app);
            }
            Ok(())
        });
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Refresh", |_, _| Ok(Val::UNDEFINED));
    Ok(obj)
}

#[cfg(not(target_arch = "wasm32"))]
fn create_shader(app: &App, plugin: &str, vm: Option<u64>, source: String, entry_point: Option<String>) -> Option<String> {
    if source.is_empty() || source.len() > MAX_WGSL_BYTES {
        return None;
    }
    let entry = entry_point.unwrap_or_else(|| "fs_main".to_owned());
    if !valid_entry_point(&entry, MAX_ENTRY_LEN) {
        return None;
    }
    let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
    if store.count_shaders(plugin) >= MAX_SHADERS_PER_PLUGIN {
        return None;
    }
    let spec = ShaderSpec::with_entry_point(source, entry);
    let id = store.alloc_id("sh");
    store.shaders.insert(id.clone(), ShaderEntry { plugin: plugin.to_owned(), vm, spec });
    store.bump();
    drop(store);
    schedule_slot_touch(app);
    Some(id)
}

struct ShadersHost(Rc<Vmx>);

#[cfg(not(target_arch = "wasm32"))]
impl ShadersHost {
    fn vm(&self) -> Option<u64> {
        let id = self.0.vm.get();
        (id != 0).then_some(id)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl svc_bindings::shaders::Service for ShadersHost {
    fn create(&self, _ctx: &mut HostCtx<'_>, source: String, entry_point: Option<String>) -> JsResult<Option<String>> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Create")?;
        let plugin = self.0.half.id.as_ref();
        let vm = self.vm();
        with_app("Shaders.Create", |app| Ok(create_shader(app, plugin, vm, source, entry_point)))
    }

    fn load(&self, _ctx: &mut HostCtx<'_>, rel_path: String, entry_point: Option<String>) -> JsResult<Option<String>> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Load")?;
        let plugin = self.0.half.id.as_ref();
        let vm = self.vm();
        with_app("Shaders.Load", |app| {
            let Some(source) = read_plugin_file(app, plugin, &rel_path) else {
                return Ok(None);
            };
            Ok(create_shader(app, plugin, vm, source, entry_point))
        })
    }

    fn release(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Release")?;
        let plugin = self.0.half.id.as_ref();
        with_app("Shaders.Release", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            if !store.shaders.get(&id).is_some_and(|e| e.plugin == plugin) {
                return Ok(false);
            }
            store.shaders.remove(&id);
            store.window_shaders.retain(|e| !(&*e.plugin == plugin && e.shader_id == id));
            let active: rustc_hash::FxHashSet<u64> =
                store.shaders.values().map(|e| e.spec.content_hash()).collect();
            store.statuses.retain(|h, _| active.contains(h));
            store.bump();
            drop(store);
            schedule_slot_touch(app);
            Ok(true)
        })
    }

    fn status(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<spec::ShaderStatus> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Status")?;
        cx::read(Dep::Shaders);
        let plugin = self.0.half.id.as_ref();
        with_app("Shaders.Status", |app| {
            let store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow();
            let Some(entry) = store.shaders.get(&id).filter(|e| e.plugin == plugin) else {
                return Ok(spec::ShaderStatus::Missing);
            };
            Ok(match store.statuses.get(&entry.spec.content_hash()).copied() {
                Some(ShaderStatus::Ready) => spec::ShaderStatus::Ready,
                Some(ShaderStatus::Failed) => spec::ShaderStatus::Failed,
                _ => spec::ShaderStatus::Pending,
            })
        })
    }

    fn release_uniforms(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        let plugin = self.0.half.id.as_ref();
        with_app("Shaders.ReleaseUniforms", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            if !store.uniforms.get(&id).is_some_and(|b| b.plugin == plugin) {
                return Ok(false);
            }
            store.uniforms.remove(&id);
            store.bump();
            drop(store);
            schedule_slot_touch(app);
            Ok(true)
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl svc_bindings::shaders::Service for ShadersHost {
    fn create(&self, _ctx: &mut HostCtx<'_>, _source: String, _entry_point: Option<String>) -> JsResult<Option<String>> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Create")?;
        with_app("Shaders.Create", |_| Ok(None))
    }

    fn load(&self, _ctx: &mut HostCtx<'_>, _rel_path: String, _entry_point: Option<String>) -> JsResult<Option<String>> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Load")?;
        with_app("Shaders.Load", |_| Ok(None))
    }

    fn release(&self, _ctx: &mut HostCtx<'_>, _id: String) -> JsResult<bool> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Release")?;
        with_app("Shaders.Release", |_| Ok(false))
    }

    fn status(&self, _ctx: &mut HostCtx<'_>, _id: String) -> JsResult<spec::ShaderStatus> {
        self.0.half.require(spec::Capability::Shaders, "Shaders.Status")?;
        with_app("Shaders.Status", |_| Ok(spec::ShaderStatus::Missing))
    }

    fn release_uniforms(&self, _ctx: &mut HostCtx<'_>, _id: String) -> JsResult<bool> {
        with_app("Shaders.ReleaseUniforms", |_| Ok(false))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn register_wgsl_methods(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) {
    let v_u = vmx.clone();
    method(ctx, obj, "Uniforms", move |ctx, args| {
        let data = super::val_to_data(ctx, arg_val(args, 0)).unwrap_or(Data::Nil);
        let vals = parse_uniform_vec(&data).unwrap_or_default();
        let plugin = v_u.half.id.to_string();
        let vm = (v_u.vm.get() != 0).then(|| v_u.vm.get());
        let id = with_app("Shaders.Uniforms", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            if store.count_uniforms(&plugin) >= MAX_UNIFORMS_PER_PLUGIN {
                return Ok(None);
            }
            let id = store.alloc_id("uf");
            store.uniforms.insert(id.clone(), UniformBlock::new(plugin, vm, &vals));
            Ok(Some(id))
        })?;
        Ok(id.map_or(Val::NULL, |s| ctx.new_str(&s)))
    });

    let v_su = vmx.clone();
    method(ctx, obj, "SetUniforms", move |ctx, args| {
        let id = super::arg_str(ctx, args, 0)?;
        let data = super::val_to_data(ctx, arg_val(args, 1))?;
        let vals = parse_uniform_vec(&data).unwrap_or_default();
        let off = super::arg_opt_i64(args, 2)?
            .and_then(|n| usize::try_from(n.max(0)).ok())
            .unwrap_or(0);
        let plugin = v_su.half.id.as_ref();
        let ok = with_app("Shaders.SetUniforms", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            Ok(store.uniforms.get_mut(&id).filter(|b| b.plugin == plugin).is_some_and(|b| b.update(&vals, off)))
        })?;
        Ok(Val::bool(ok))
    });

    let v_ws = vmx.clone();
    method(ctx, obj, "SetWindowShader", move |ctx, args| {
        v_ws.half.require(spec::Capability::Shaders, "Shaders.SetWindowShader")?;
        let target = parse_target(&super::arg_str(ctx, args, 0)?)?;
        let spec_data = super::val_to_data(ctx, arg_val(args, 1))?;
        let shader_id = spec_data.get("shader").as_str().unwrap_or_default().to_owned();
        if shader_id.is_empty() {
            return Err(JsError::runtime("Shaders.SetWindowShader requires spec.shader"));
        }
        let uniforms = parse_uniform_vec(spec_data.get("uniforms"));
        let uniform_id = spec_data.get("uniformId").as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let texture_refs = parse_texture_refs(spec_data.get("textures"));
        let clock = spec_data.get("clock").as_bool() == Some(true);
        let pending = parse_pending(spec_data.get("pending"));
        let order = spec_data
            .get("order")
            .as_f64()
            .or_else(|| spec_data.get("order").as_i64().map(|n| n as f64))
            .map_or(0.0, |n| f64::from(sanitize_f32(n)));
        let plugin = Rc::clone(&v_ws.half.id);
        let vm = (v_ws.vm.get() != 0).then(|| v_ws.vm.get());
        let handle = with_app("Shaders.SetWindowShader", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            if store.count_window_shaders(&plugin) >= MAX_WINDOW_EFFECTS_PER_PLUGIN {
                return Err(JsError::runtime(format!(
                    "Shaders.SetWindowShader: per-plugin cap ({MAX_WINDOW_EFFECTS_PER_PLUGIN}) exceeded"
                )));
            }
            let h = store.alloc_handle();
            if store.shaders.get(&shader_id).is_some_and(|e| e.plugin.as_str() == &*plugin) {
                store.window_shaders.push(WindowShaderEntry {
                    handle: h, plugin, vm, target, shader_id, uniforms, uniform_id, texture_refs, clock, pending, order,
                });
                store.bump();
                drop(store);
                schedule_slot_touch(app);
            }
            Ok(h)
        })?;
        make_contribution(ctx, handle, true)
    });
}

#[cfg(target_arch = "wasm32")]
fn register_wgsl_methods(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) {
    method(ctx, obj, "Uniforms", |_, _| {
        with_app("Shaders.Uniforms", |_| Ok(()))?;
        Ok(Val::NULL)
    });

    method(ctx, obj, "SetUniforms", |ctx, args| {
        let _id = super::arg_str(ctx, args, 0)?;
        let _data = super::val_to_data(ctx, arg_val(args, 1))?;
        let _off = super::arg_opt_i64(args, 2)?;
        with_app("Shaders.SetUniforms", |_| Ok(()))?;
        Ok(Val::bool(false))
    });

    let v_ws = vmx.clone();
    method(ctx, obj, "SetWindowShader", move |ctx, args| {
        v_ws.half.require(spec::Capability::Shaders, "Shaders.SetWindowShader")?;
        let _target = parse_target(&super::arg_str(ctx, args, 0)?)?;
        let spec_data = super::val_to_data(ctx, arg_val(args, 1))?;
        if spec_data.get("shader").as_str().is_none_or(str::is_empty) {
            return Err(JsError::runtime("Shaders.SetWindowShader requires spec.shader"));
        }
        with_app("Shaders.SetWindowShader", |_| Ok(()))?;
        make_contribution(ctx, 0, true)
    });
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    svc_bindings::shaders::register(ctx, obj, super::spec_half(vmx.half.kind), Rc::new(ShadersHost(vmx.clone())))?;
    register_wgsl_methods(ctx, vmx, obj);

    let v_wf = vmx.clone();
    method(ctx, obj, "SetWindowFilter", move |ctx, args| {
        let target = parse_target(&super::arg_str(ctx, args, 0)?)?;
        if target == spec::ShaderTarget::Window {
            v_wf.half.require(spec::Capability::Shaders, "Shaders.SetWindowFilter(\"window\")")?;
        }
        let filter_data = super::val_to_data(ctx, arg_val(args, 1))?;
        let order = arg_opt_f64(args, 2)?.map_or(0.0, |n| f64::from(sanitize_f32(n)));
        let matrix = parse_color_filter(&filter_data).map_err(JsError::runtime)?;
        let plugin = v_wf.half.id.to_string();
        let vm = (v_wf.vm.get() != 0).then(|| v_wf.vm.get());
        let handle = with_app("Shaders.SetWindowFilter", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            if store.count_window_filters(&plugin) >= MAX_WINDOW_EFFECTS_PER_PLUGIN {
                return Err(JsError::runtime(format!(
                    "Shaders.SetWindowFilter: per-plugin cap ({MAX_WINDOW_EFFECTS_PER_PLUGIN}) exceeded"
                )));
            }
            let h = store.alloc_handle();
            if let Some(matrix) = matrix {
                store.window_filters.push(WindowFilterEntry { handle: h, plugin, vm, target, matrix, order });
                store.bump();
                drop(store);
                schedule_slot_touch(app);
            }
            Ok(h)
        })?;
        make_contribution(ctx, handle, false)
    });

    Ok(())
}