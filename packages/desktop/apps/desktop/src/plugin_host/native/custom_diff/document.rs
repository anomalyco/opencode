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
use super::with_owned_entry;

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
            Ok(with_owned_entry(app, &p_tot, id, |e| {
                let mut a = 0usize;
                let mut d = 0usize;
                for f in e.diffs.files() {
                    a = a.saturating_add(f.additions());
                    d = d.saturating_add(f.deletions());
                }
                (e.diffs.files().len(), a, d)
            })
            .unwrap_or((0, 0, 0)))
        })?;
        Ok(data_to_val(
            ctx,
            &map([
                ("files", Data::Integer(files as i64)),
                ("added", Data::Integer(added as i64)),
                ("removed", Data::Integer(removed as i64)),
            ]),
        ))
    });

    let p_files = plugin.clone();
    method(ctx, obj, "Files", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let list = with_app("DiffDocument.Files", |app| {
            Ok(with_owned_entry(app, &p_files, id, |e| {
                e.diffs
                    .files()
                    .iter()
                    .map(|f| {
                        map([
                            ("path", Data::String(f.path().to_owned())),
                            ("status", Data::String(file_status_str(f.status).into())),
                            ("added", Data::Integer(f.additions() as i64)),
                            ("removed", Data::Integer(f.deletions() as i64)),
                        ])
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default())
        })?;
        Ok(data_to_val(ctx, &Data::List(list)))
    });

    method(ctx, obj, "Source", |ctx, _| {
        Ok(ctx.new_str(spec::DiffSource::Custom.as_str()))
    });
    method(ctx, obj, "Sources", |ctx, _| Ok(ctx.new_array(0)));
    method(ctx, obj, "Status", |ctx, _| Ok(ctx.new_str("ready")));
    method(ctx, obj, "Error", |_, _| Ok(Val::NULL));
    method(ctx, obj, "Loading", |_, _| Ok(Val::bool(false)));

    let p_ver = plugin.clone();
    method(ctx, obj, "Version", move |_, _| {
        cx::read(Dep::CustomDiff(id));
        let v = with_app("DiffDocument.Version", |app| {
            Ok(with_owned_entry(app, &p_ver, id, |e| e.stamp).unwrap_or(0) as f64)
        })?;
        Ok(Val::num(v))
    });

    let p_act = plugin.clone();
    method(ctx, obj, "Active", move |ctx, _| {
        cx::read(Dep::CustomDiff(id));
        let active = with_app("DiffDocument.Active", |app| {
            Ok(with_owned_entry(app, &p_act, id, |e| e.active_path.clone()).flatten())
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
