//! `Shaders` host service & per-window WGSL shader / `ColorMatrix` filter registry (`W9`, `#71573`).
//!
//! State lives in `PLUGIN_SHADERS: Slot<RefCell<ShaderStore>>` (zero `struct App` fields).
//! - Custom WGSL fragment shaders (`Create`, `Load`, `Release`, `Status`, `SetWindowShader`) require
//!   the high-impact `shaders` capability and run on desktop targets (`#[cfg(not(target_arch = "wasm32"))]`).
//! - `ColorMatrix` filters (`SetWindowFilter`, `ui.shader({ filter })`) require no extra capability
//!   and work identically on native desktop and `wasm32`.
//! - Active window shaders/filters survive dormant VM sleep so a CRT shader stays on at 0 MB VM
//!   heap, and are reaped on `Withdraw()`, `Release()`, plugin reload, disable, or window close.

#![forbid(unsafe_code)]
#![cfg_attr(target_arch = "wasm32", allow(dead_code, unused_imports))]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use opencode_kernel::Slot;
use opencode_plugin_runtime::bindings::services as svc_bindings;
use crate::plugin_host::images::load::Load;
use opencode_plugin_runtime::sources::Origin;
use opencode_plugin_spec as spec;
use rune::{
    ColorMatrix, El, ElementShader, Live, MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_FLOATS, Pixels,
    ShaderPending, ShaderSpec, ShaderStatus, ShaderUniforms, SurfaceFit,
};
use rune_psychoscript::Data;
use rustc_hash::FxHashMap;

use super::{HostCtx, JsError, JsResult, Val, arg_opt_f64, arg_val, method, with_app};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::vm::Vmx;

const MAX_WGSL_BYTES: usize = 65_536;
const MAX_ENTRY_LEN: usize = 128;
const MAX_SHADERS_PER_PLUGIN: usize = 16;
const MAX_UNIFORMS_PER_PLUGIN: usize = 64;
const UNIFORM_LANES: usize = MAX_SHADER_UNIFORM_FLOATS / 4; // 16 vec4<f32> = 64 floats

/// Kernel slot owning all per-window plugin shaders, live uniform blocks, and target overrides.
pub(crate) static PLUGIN_SHADERS: Slot<RefCell<ShaderStore>> = Slot::new();

#[derive(Clone)]
pub(crate) struct ShaderEntry {
    pub plugin: String,
    pub vm: Option<u64>,
    pub spec: Arc<ShaderSpec>,
}

#[derive(Clone)]
pub(crate) struct UniformBlock {
    pub plugin: String,
    pub vm: Option<u64>,
    pub slots: [Live<[f32; 4]>; UNIFORM_LANES],
    pub len: u8,
}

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
                for lane in 0..4 {
                    let idx = base + lane;
                    if idx >= offset && idx < end {
                        let v = values[idx - offset];
                        cur[lane] = if v.is_finite() { v } else { 0.0 };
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

#[derive(Clone)]
pub(crate) struct ResolvedTexture {
    pub pixels: Pixels,
    pub fit: Option<SurfaceFit>,
}

#[derive(Clone)]
struct WindowShaderEntry {
    handle: u64,
    plugin: String,
    vm: Option<u64>,
    target: spec::ShaderTarget,
    shader_id: String,
    uniforms: Option<Vec<f32>>,
    uniform_id: Option<String>,
    textures: Vec<ResolvedTexture>,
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
    pub(crate) shaders: FxHashMap<String, ShaderEntry>,
    pub(crate) uniforms: FxHashMap<String, UniformBlock>,
    statuses: FxHashMap<u64, ShaderStatus>,
    window_shaders: Vec<WindowShaderEntry>,
    window_filters: Vec<WindowFilterEntry>,
}

impl ShaderStore {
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

    fn count_shaders(&self, plugin: &str) -> usize {
        self.shaders.values().filter(|e| e.plugin == plugin).count()
    }

    fn count_uniforms(&self, plugin: &str) -> usize {
        self.uniforms.values().filter(|e| e.plugin == plugin).count()
    }
}

#[inline]
pub(crate) fn sanitize_f32(v: f64) -> f32 {
    if v.is_finite() { v as f32 } else { 0.0 }
}

fn valid_entry_point(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ENTRY_LEN
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.strip_prefix("./").unwrap_or(&trimmed);
    if stripped.is_empty() || stripped.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|&p| p == "." || p == "..") {
        return None;
    }
    Some(parts.join("/"))
}

fn read_plugin_file(app: &App, plugin_id: &str, rel_path: &str) -> Option<String> {
    let norm = normalize_rel_path(rel_path)?;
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

/// Refreshes cached GPU compilation statuses from `cx` during the root window view.
/// Zero-cost when no plugin has registered a shader.
pub(crate) fn sync_statuses(app: &App, cx: &rune::Cx<App>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, cx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(cell) = app.kernel.slots.try_untracked(&PLUGIN_SHADERS) else { return };
        let specs: Vec<(u64, Arc<ShaderSpec>)> = {
            let store = cell.borrow();
            if store.shaders.is_empty() {
                return;
            }
            store
                .shaders
                .values()
                .map(|e| (e.spec.content_hash(), Arc::clone(&e.spec)))
                .collect()
        };
        let mut changed = false;
        {
            let mut store = cell.borrow_mut();
            for (hash, spec) in specs {
                let status = cx.shader_status(&spec);
                let prev = store.statuses.insert(hash, status);
                if prev != Some(status) {
                    changed = true;
                }
            }
            if changed {
                store.bump();
            }
        }
        if changed {
            schedule_slot_touch(app);
        }
    }
}

/// Applies active plugin window shader (highest `order` wins) and composed `ColorMatrix` filters
/// directly onto `el` via cold visual storage (zero tree-path shifts).
pub(crate) fn apply(app: &App, target: spec::ShaderTarget, mut el: El) -> El {
    let Some(cell) = app.kernel.slots.try_get(&PLUGIN_SHADERS) else {
        return el;
    };
    let store = cell.borrow();
    if store.window_shaders.is_empty() && store.window_filters.is_empty() {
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
        if let Some(entry) = best
            && let Some(shader) = build_element_shader(
                &store,
                &entry.plugin,
                &entry.shader_id,
                entry.uniforms.as_deref(),
                entry.uniform_id.as_deref(),
                &entry.textures,
                entry.clock,
                entry.pending,
            )
        {
            el = el.shader(shader);
        }
    }

    let mut filters: Vec<(f64, u64, ColorMatrix)> = store
        .window_filters
        .iter()
        .filter(|e| e.target == target)
        .map(|e| (e.order, e.handle, e.matrix))
        .collect();
    if !filters.is_empty() {
        filters.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut combined = ColorMatrix::IDENTITY;
        for (_, _, m) in filters {
            combined = combined.then(m);
        }
        if !combined.is_identity() {
            el = el.color_matrix(combined.canonicalize());
        }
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
    let mut shader = ElementShader::new(entry.spec.as_ref().clone())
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
    if before != after {
        store.bump();
        crate::plugin_host::bump();
    }
}

pub(crate) fn parse_color_filter(d: &Data) -> Option<ColorMatrix> {
    if !matches!(d, Data::Map(_)) {
        return None;
    }
    let f = |key: &str| {
        d.get(key)
            .as_f64()
            .or_else(|| d.get(key).as_i64().map(|n| n as f64))
            .filter(|n| n.is_finite())
            .map(|n| n as f32)
    };
    let mut m = ColorMatrix::IDENTITY;
    if let Some(v) = f("grayscale") {
        m = m.then(ColorMatrix::grayscale(v.clamp(0.0, 1.0)));
    }
    if let Some(v) = f("sepia") {
        m = m.then(ColorMatrix::sepia(v.clamp(0.0, 1.0)));
    }
    if let Some(v) = f("saturate") {
        m = m.then(ColorMatrix::saturate(v.max(0.0)));
    }
    if let Some(v) = f("contrast") {
        m = m.then(ColorMatrix::contrast(v.max(0.0)));
    }
    if let Some(v) = f("brightness") {
        m = m.then(ColorMatrix::brightness(v.max(0.0)));
    }
    if let Some(v) = f("invert") {
        m = m.then(ColorMatrix::invert(v.clamp(0.0, 1.0)));
    }
    if let Some(v) = f("hueRotate") {
        m = m.then(ColorMatrix::hue_rotate_deg(v));
    }
    if let Some(v) = f("opacity") {
        m = m.then(ColorMatrix::opacity(v.clamp(0.0, 1.0)));
    }
    if let Data::List(arr) = d.get("matrix")
        && arr.len() >= 20
    {
        let mut raw = [0.0_f32; 20];
        let mut ok = true;
        for (dst, item) in raw.iter_mut().zip(arr.iter().take(20)) {
            if let Some(n) = item.as_f64().or_else(|| item.as_i64().map(|x| x as f64)).filter(|x| x.is_finite()) {
                *dst = n as f32;
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            let mat = ColorMatrix::from_array(raw);
            if mat.is_finite() {
                m = m.then(mat);
            }
        }
    }
    (!m.is_identity()).then_some(m.canonicalize())
}

pub(crate) fn parse_pending(d: &Data) -> ShaderPending {
    if d.as_str() == Some("hidden") {
        ShaderPending::Hidden
    } else {
        ShaderPending::Unshaded
    }
}

pub(crate) fn parse_uniform_vec(d: &Data) -> Option<Vec<f32>> {
    let Data::List(items) = d else { return None };
    let out: Vec<f32> = items
        .iter()
        .take(MAX_SHADER_UNIFORM_FLOATS)
        .map(|v| {
            v.as_f64()
                .or_else(|| v.as_i64().map(|n| n as f64))
                .map_or(0.0, sanitize_f32)
        })
        .collect();
    Some(out)
}

fn parse_image_id(d: &Data) -> Option<u32> {
    d.as_i64()
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| {
            d.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u32)
        })
        .or_else(|| d.as_str().and_then(|s| s.parse::<u32>().ok()))
}

pub(crate) fn resolve_textures(app: &App, plugin: &str, d: &Data, track_dep: bool) -> Vec<ResolvedTexture> {
    let Data::List(items) = d else { return Vec::new() };
    let mut out = Vec::with_capacity(items.len().min(MAX_SHADER_TEXTURES));
    let mut images = app.plugins.shared.images.borrow_mut();
    for item in items.iter().take(MAX_SHADER_TEXTURES) {
        let (img_id, fit) = match item {
            Data::Map(_) => {
                let id = parse_image_id(item.get("image"));
                let fit = match item.get("fit").as_str() {
                    Some("fit") => Some(SurfaceFit::Fit),
                    Some("fill") => Some(SurfaceFit::Fill),
                    Some("stretch") => Some(SurfaceFit::Stretch),
                    _ => None,
                };
                (id, fit)
            }
            other => (parse_image_id(other), None),
        };
        let Some(id) = img_id else { continue };
        if track_dep {
            cx::read(Dep::Image(Rc::from(plugin), id));
        }
        if let Some(pixels) = images.get(plugin, id).and_then(Load::pixels).cloned() {
            out.push(ResolvedTexture { pixels, fit });
        }
    }
    out
}

fn parse_target(raw: &str) -> JsResult<spec::ShaderTarget> {
    match raw {
        "window" => Ok(spec::ShaderTarget::Window),
        "content" => Ok(spec::ShaderTarget::Content),
        "sidebar" => Ok(spec::ShaderTarget::Sidebar),
        "timeline" => Ok(spec::ShaderTarget::Timeline),
        other => Err(JsError::runtime(format!("Shaders: invalid target {other:?}"))),
    }
}

fn make_contribution(ctx: &mut HostCtx<'_>, handle: u64, is_shader: bool) -> JsResult<Val> {
    let obj = ctx.new_object(2);
    method(ctx, obj, "Withdraw", move |_, _| {
        let _ = with_app("Shaders.Withdraw", |app| {
            let cell = app.kernel.slots.untracked(&PLUGIN_SHADERS);
            let mut store = cell.borrow_mut();
            let removed = if is_shader {
                let n = store.window_shaders.len();
                store.window_shaders.retain(|e| e.handle != handle);
                store.window_shaders.len() != n
            } else {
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

fn create_shader(app: &App, plugin: &str, vm: Option<u64>, source: String, entry_point: Option<String>) -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, plugin, vm, source, entry_point);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if source.is_empty() || source.len() > MAX_WGSL_BYTES {
            return None;
        }
        let entry = entry_point.unwrap_or_else(|| "fs_main".to_owned());
        if !valid_entry_point(&entry) {
            return None;
        }
        let cell = app.kernel.slots.untracked(&PLUGIN_SHADERS);
        let mut store = cell.borrow_mut();
        if store.count_shaders(plugin) >= MAX_SHADERS_PER_PLUGIN {
            return None;
        }
        let spec = Arc::new(ShaderSpec::with_entry_point(source, entry));
        let id = store.alloc_id("sh");
        store.shaders.insert(id.clone(), ShaderEntry { plugin: plugin.to_owned(), vm, spec });
        store.bump();
        drop(store);
        schedule_slot_touch(app);
        Some(id)
    }
}

struct ShadersHost(Rc<Vmx>);

impl ShadersHost {
    fn vm(&self) -> Option<u64> {
        let id = self.0.vm.get();
        (id != 0).then_some(id)
    }
}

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
            let cell = app.kernel.slots.untracked(&PLUGIN_SHADERS);
            let mut store = cell.borrow_mut();
            let owned = store.shaders.get(&id).is_some_and(|e| e.plugin == plugin);
            if !owned {
                return Ok(false);
            }
            store.shaders.remove(&id);
            store.window_shaders.retain(|e| !(e.plugin == plugin && e.shader_id == id));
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
            let cell = app.kernel.slots.untracked(&PLUGIN_SHADERS);
            let store = cell.borrow();
            let Some(entry) = store.shaders.get(&id).filter(|e| e.plugin == plugin) else {
                return Ok(spec::ShaderStatus::Missing);
            };
            let st = match store.statuses.get(&entry.spec.content_hash()).copied() {
                Some(ShaderStatus::Ready) => spec::ShaderStatus::Ready,
                Some(ShaderStatus::Failed) => spec::ShaderStatus::Failed,
                _ => spec::ShaderStatus::Pending,
            };
            Ok(st)
        })
    }

    fn release_uniforms(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        let plugin = self.0.half.id.as_ref();
        with_app("Shaders.ReleaseUniforms", |app| {
            let cell = app.kernel.slots.untracked(&PLUGIN_SHADERS);
            let mut store = cell.borrow_mut();
            let owned = store.uniforms.get(&id).is_some_and(|b| b.plugin == plugin);
            if !owned {
                return Ok(false);
            }
            store.uniforms.remove(&id);
            Ok(true)
        })
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    svc_bindings::shaders::register(ctx, obj, super::spec_half(vmx.half.kind), Rc::new(ShadersHost(vmx.clone())))?;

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
        let clock = spec_data.get("clock").as_bool() == Some(true);
        let pending = parse_pending(spec_data.get("pending"));
        let order = spec_data.get("order").as_f64().or_else(|| spec_data.get("order").as_i64().map(|n| n as f64)).filter(|n| n.is_finite()).unwrap_or(0.0);
        let plugin = v_ws.half.id.to_string();
        let vm = (v_ws.vm.get() != 0).then(|| v_ws.vm.get());
        let handle = with_app("Shaders.SetWindowShader", |app| {
            let textures = resolve_textures(app, &plugin, spec_data.get("textures"), false);
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
            let h = store.alloc_handle();
            #[cfg(not(target_arch = "wasm32"))]
            if store.shaders.get(&shader_id).is_some_and(|e| e.plugin == plugin) {
                store.window_shaders.push(WindowShaderEntry {
                    handle: h, plugin, vm, target, shader_id, uniforms, uniform_id, textures, clock, pending, order,
                });
                store.bump();
                drop(store);
                schedule_slot_touch(app);
            }
            #[cfg(target_arch = "wasm32")]
            let _ = (textures, target, shader_id, uniforms, uniform_id, clock, pending, order, plugin, vm);
            Ok(h)
        })?;
        make_contribution(ctx, handle, true)
    });

    let v_wf = vmx.clone();
    method(ctx, obj, "SetWindowFilter", move |ctx, args| {
        let target = parse_target(&super::arg_str(ctx, args, 0)?)?;
        let filter_data = super::val_to_data(ctx, arg_val(args, 1))?;
        let order = arg_opt_f64(args, 2)?.filter(|n| n.is_finite()).unwrap_or(0.0);
        let matrix = parse_color_filter(&filter_data);
        let plugin = v_wf.half.id.to_string();
        let vm = (v_wf.vm.get() != 0).then(|| v_wf.vm.get());
        let handle = with_app("Shaders.SetWindowFilter", |app| {
            let mut store = app.kernel.slots.untracked(&PLUGIN_SHADERS).borrow_mut();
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
