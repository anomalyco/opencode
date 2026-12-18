//! The `DiffDocument` handle a plugin gets back from `Diff.FromFiles` / `Diff.FromPatch`.

use std::rc::Rc;

use opencode_plugin_runtime::js::{
    Data, HostCtx, JsResult, Val, arg_opt_str, arg_str, data_to_val, map, method,
};
use opencode_plugin_spec as spec;
use rune_kit::diff::FileStatus;

use super::super::opt_str_val;
use super::super::tree::{TreeKind, make_model};
use super::super::super::cx::{self, Dep, Request};
use super::super::super::services::{signal, with_app};
use super::super::super::vm::Vmx;
// Custom diff lookups dispatch through `crate::files::split`.

fn file_status_str(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "added",
        FileStatus::Deleted => "deleted",
        FileStatus::Renamed => "renamed",
        _ => "modified",
    }
}

pub(super) fn document(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, id: u64) -> JsResult<Val> {
    let obj = ctx.new_object(16);
    let k_id = ctx.key("customDiffId");
    ctx.obj_set(obj, k_id, Val::from(id as i64));

    let plugin = vmx.half.id.clone();
    let p_tot = plugin.clone();
    method(ctx, obj, "Totals", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let (files, added, removed) = with_app("DiffDocument.Totals", |app| {
            Ok(crate::files::split::ready_module(app)
                .map(|m| (m.custom_diff_totals)(app, &p_tot, id))
                .or_else(|| crate::files::split::pending_custom_diff_totals(app, &p_tot, id))
                .unwrap_or((0, 0, 0)))
        })?;
        Ok(data_to_val(ctx, &map([("files", Data::Integer(files as i64)), ("added", Data::Integer(added as i64)), ("removed", Data::Integer(removed as i64))])))
    });

    let p_files = plugin.clone();
    method(ctx, obj, "Files", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let list = with_app("DiffDocument.Files", |app| {
            Ok(crate::files::split::ready_module(app)
                .map(|m| (m.custom_diff_files)(app, &p_files, id))
                .or_else(|| crate::files::split::pending_custom_diff_files(app, &p_files, id))
                .unwrap_or_default()
                .into_iter()
                .map(|f| map([("path", Data::String(f.path)), ("status", Data::String(file_status_str(f.status).into())), ("added", Data::Integer(f.additions as i64)), ("removed", Data::Integer(f.deletions as i64))]))
                .collect::<Vec<_>>())
        })?;
        Ok(data_to_val(ctx, &Data::List(list)))
    });

    method(ctx, obj, "Source", |ctx, _| Ok(ctx.new_str(spec::DiffSource::Custom.as_str())));
    method(ctx, obj, "Sources", |ctx, _| Ok(ctx.new_array(0)));
    let p_st = plugin.clone();
    method(ctx, obj, "Status", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let st = with_app("DiffDocument.Status", |app| {
            if crate::files::split::is_failed_custom_diff(app, &p_st, id) { return Ok("error"); }
            if let Some(m) = crate::files::split::ready_module(app) {
                return Ok(if (m.custom_diff_is_owned)(app, &p_st, id) { "ready" } else { "error" });
            }
            if crate::files::split::has_pending_custom_diff(app, &p_st, id) { return Ok("loading"); }
            Ok("error")
        })?;
        Ok(ctx.new_str(st))
    });
    let p_err = plugin.clone();
    method(ctx, obj, "Error", move |ctx, _| {
        let err = with_app("DiffDocument.Error", |app| {
            let failed = crate::files::split::is_failed_custom_diff(app, &p_err, id) || crate::files::split::is_failed(app);
            Ok(failed.then_some("Diff viewer failed to load"))
        })?;
        Ok(opt_str_val(ctx, err))
    });
    let p_load = plugin.clone();
    method(ctx, obj, "Loading", move |_, _| {
        cx::read(Dep::CustomDiff(id));
        let loading = with_app("DiffDocument.Loading", |app| {
            Ok(crate::files::split::ready_module(app).is_none()
                && !crate::files::split::is_failed(app)
                && crate::files::split::has_pending_custom_diff(app, &p_load, id))
        })?;
        Ok(Val::bool(loading))
    });

    let p_ver = plugin.clone();
    method(ctx, obj, "Version", move |_, _| {
        cx::read(Dep::CustomDiff(id));
        let v = with_app("DiffDocument.Version", |app| {
            Ok(crate::files::split::ready_module(app)
                .map(|m| (m.custom_diff_stamp)(app, &p_ver, id))
                .or_else(|| crate::files::split::pending_custom_diff_stamp(app, &p_ver, id))
                .unwrap_or(0) as f64)
        })?;
        Ok(Val::num(v))
    });

    let p_act = plugin.clone();
    method(ctx, obj, "Active", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let active = with_app("DiffDocument.Active", |app| {
            Ok(crate::files::split::ready_module(app)
                .map(|m| (m.custom_diff_active)(app, &p_act, id))
                .or_else(|| crate::files::split::pending_custom_diff_active(app, &p_act, id))
                .flatten())
        })?;
        Ok(opt_str_val(ctx, active.as_deref()))
    });

    let p_foc = plugin.clone();
    method(ctx, obj, "Focus", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        cx::ask(&p_foc, Request::CustomDiffFocus { id, path });
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "SetSource", |ctx, args| {
        let _source = arg_str(ctx, args, 0)?;
        let _message = arg_opt_str(ctx, args, 1)?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Retry", |_, _| Ok(Val::UNDEFINED));

    method(ctx, obj, "Tree", move |ctx, _| {
        Ok(make_model(ctx, TreeKind::CustomDiff { id }, None))
    });

    let p_close = plugin;
    method(ctx, obj, "Close", move |_, _| {
        cx::ask(&p_close, Request::CustomDiffClose(id));
        Ok(Val::UNDEFINED)
    });

    let changed = signal(ctx, vmx, &format!("Diff.custom.{id}.Changed"))?;
    let k_changed = ctx.key("Changed");
    ctx.obj_set(obj, k_changed, changed);
    Ok(obj)
}
