//! Sandboxed `require(specifier)`: resolves built-in/host modules (`@rune/ui`, `@rune/signal`,
//! and host-registered modules), `@self/...`, and relative `./...` / `../...`
//! paths strictly confined inside the script's folder, with module caching and cycle detection.

use std::cell::RefCell;
use std::rc::Rc;

use crate::bridge::{HostCtx, Val, ValHandle};
use rustc_hash::FxHashMap;

use crate::sources::Compiled;

#[derive(Clone)]
enum CachedModule {
    Loaded(ValHandle),
    Failed(String),
}

/// Per-VM module registry, cache (including failed loads), and cycle-detection stack.
pub(crate) struct ModuleLoader {
    compiled: Rc<Compiled>,
    builtins: Rc<RefCell<FxHashMap<String, ValHandle>>>,
    cache: RefCell<FxHashMap<String, CachedModule>>,
    loading: RefCell<Vec<String>>,
}

impl ModuleLoader {
    pub(crate) fn new(
        compiled: Rc<Compiled>,
        builtins: Rc<RefCell<FxHashMap<String, ValHandle>>>,
    ) -> Rc<Self> {
        Rc::new(ModuleLoader {
            compiled,
            builtins,
            cache: RefCell::new(FxHashMap::default()),
            loading: RefCell::new(Vec::new()),
        })
    }

    /// Creates a `require(specifier)` function scoped to `from_file` (e.g. `"views/row.js"`).
    pub(crate) fn make_require(self: &Rc<Self>, ctx: &mut HostCtx<'_>, from_file: String) -> Val {
        let loader = self.clone();
        ctx.new_local_fn("require", move |ctx, args| {
            let Some(spec) = ctx.to_string_lossy(args.get(0)) else {
                return Err(ctx.type_error("require needs a string module specifier"));
            };
            loader.resolve_and_load(ctx, &from_file, &spec)
        })
    }

    /// Evaluates the script's entry module and returns its exports.
    pub(crate) fn load_entry(self: &Rc<Self>, ctx: &mut HostCtx<'_>) -> Result<Val, Val> {
        let entry = self.compiled.entry.clone();
        self.load_file(ctx, &entry)
    }

    fn resolve_and_load(
        self: &Rc<Self>,
        ctx: &mut HostCtx<'_>,
        from_file: &str,
        spec: &str,
    ) -> Result<Val, Val> {
        // 1. Registered built-in or host modules (@rune/ui, @rune/signal, host-registered modules)
        let builtin = self.builtins.borrow().get(spec).copied();
        if let Some(handle) = builtin {
            return Ok(ctx.get_val(handle));
        }

        // 2. Confined script-relative paths: @self/..., ./..., ../...
        let resolved = if let Some(rest) = spec.strip_prefix("@self/") {
            resolve_confined("", rest)
        } else if spec.starts_with("./") || spec.starts_with("../") {
            let dir = parent_dir(from_file);
            resolve_confined(dir, spec)
        } else {
            return Err(ctx.error(&format!("module not found: {spec:?}")));
        };

        let Some(base) = resolved else {
            return Err(ctx.error(&format!("require path escapes script folder: {spec:?}")));
        };

        let Some(path) = self.find_file(&base) else {
            return Err(ctx.error(&format!("module not found: {spec:?}")));
        };

        self.load_file(ctx, &path)
    }

    fn find_file(&self, base: &str) -> Option<String> {
        let candidates = if base.ends_with(".js") || base.ends_with(".json") {
            vec![base.to_owned()]
        } else {
            vec![
                format!("{base}.js"),
                format!("{base}/index.js"),
                format!("{base}/init.js"),
                format!("{base}.json"),
            ]
        };
        candidates
            .into_iter()
            .find(|p| self.compiled.module(p).is_some() || self.compiled.json(p).is_some())
    }

    fn load_file(self: &Rc<Self>, ctx: &mut HostCtx<'_>, path: &str) -> Result<Val, Val> {
        if let Some(cached) = self.cache.borrow().get(path).cloned() {
            return match cached {
                CachedModule::Loaded(handle) => Ok(ctx.get_val(handle)),
                CachedModule::Failed(msg) => Err(ctx.error(&msg)),
            };
        }

        if let Some(json_text) = self.compiled.json(path) {
            return match eval_json(ctx, json_text, path) {
                Ok(val) => {
                    let handle = ctx.pin_val(val);
                    self.cache
                        .borrow_mut()
                        .insert(path.to_owned(), CachedModule::Loaded(handle));
                    Ok(val)
                }
                Err(err_val) => {
                    if !ctx.is_fatal() {
                        let msg = ctx.format_val(err_val);
                        self.cache
                            .borrow_mut()
                            .insert(path.to_owned(), CachedModule::Failed(msg));
                    }
                    Err(err_val)
                }
            };
        }

        let Some(module) = self.compiled.module(path) else {
            return Err(ctx.error(&format!("no module {path}")));
        };

        if self.loading.borrow().iter().any(|p| p == path) {
            let mut chain = self.loading.borrow().clone();
            chain.push(path.to_owned());
            return Err(ctx.error(&format!("require cycle: {}", chain.join(" -> "))));
        }

        self.loading.borrow_mut().push(path.to_owned());
        let compiled_mod = module.compiled.clone();
        let outcome = (|| -> Result<Val, Val> {
            let factory = ctx.eval_compiled(&compiled_mod)?;
            let req = self.make_require(ctx, path.to_owned());
            let exports_obj = ctx.new_object(4);
            let exports_key = ctx.key("exports");
            let module_obj = ctx.new_object_with(&[(exports_key, exports_obj)]);
            let returned = ctx.call_fn_val(factory, Val::UNDEFINED, &[req, module_obj, exports_obj])?;
            let result = if !returned.is_undefined() {
                returned
            } else {
                ctx.obj_get(module_obj, exports_key).unwrap_or(exports_obj)
            };
            Ok(result)
        })();
        self.loading.borrow_mut().pop();

        match outcome {
            Ok(result) => {
                let handle = ctx.pin_val(result);
                self.cache
                    .borrow_mut()
                    .insert(path.to_owned(), CachedModule::Loaded(handle));
                Ok(result)
            }
            Err(err_val) => {
                if !ctx.is_fatal() {
                    let msg = ctx.format_val(err_val);
                    self.cache
                        .borrow_mut()
                        .insert(path.to_owned(), CachedModule::Failed(msg));
                }
                Err(err_val)
            }
        }
    }
}

fn eval_json(ctx: &mut HostCtx<'_>, json_text: &str, path: &str) -> Result<Val, Val> {
    let json_global = ctx
        .get_global("JSON")
        .ok_or_else(|| ctx.error("JSON global unavailable"))?;
    let parse_key = ctx.key("parse");
    let parse_fn = ctx
        .obj_get(json_global, parse_key)
        .ok_or_else(|| ctx.error("JSON.parse unavailable"))?;
    let text = ctx.new_str(json_text);
    ctx.call_fn_val(parse_fn, json_global, &[text]).map_err(|e| {
        let msg = ctx.format_val(e);
        ctx.error(&format!("{path}: {msg}"))
    })
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(idx) => &path[..idx],
        None => "",
    }
}

/// Resolves `spec` relative to `base_dir`, returning `None` if `..` escapes the script root.
fn resolve_confined(base_dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = base_dir
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}
