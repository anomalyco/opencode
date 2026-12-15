use std::borrow::Cow;

use opencode_kit::model::ModelInputs;
use serde_json::{Number, Value};

use super::{ArrWriter, JsonResult, ObjWriter, non_empty, write_arr, write_obj};

/// Shared slim-model cost tier entry written identically from `&Value` and zero-DOM streams.
#[derive(Default)]
pub(crate) struct RawCostEntry {
    pub(crate) has_tier: bool,
    pub(crate) input: Option<Number>,
    pub(crate) output: Option<Number>,
    pub(crate) cache_read: Option<Number>,
    pub(crate) cache_write: Option<Number>,
}

/// Shared slim-model cost shape (`[...]` or `{...}`).
pub(crate) enum RawCost {
    Array(Vec<RawCostEntry>),
    Object(RawCostEntry),
}

/// Shared slim-model speed metadata (`experimental.speed` or top-level `speed`).
pub(crate) struct RawSpeed<'a> {
    pub(crate) base: Cow<'a, str>,
    pub(crate) id: Cow<'a, str>,
    pub(crate) faster: bool,
}

/// Shared slim-model promotion metadata (`experimental.promotion` or top-level `promotion`).
pub(crate) struct RawPromotion<'a> {
    pub(crate) factor: Number,
    pub(crate) until: Cow<'a, str>,
}

/// Shared slim-model variant entry preserving `settings.acpModelID` when present.
pub(crate) struct RawVariant<'a> {
    pub(crate) id: Cow<'a, str>,
    pub(crate) acp_model_id: Option<Cow<'a, str>>,
}

/// Shared slim-model record written identically from `&Value` and zero-DOM streams.
pub(crate) struct RawModel<'a> {
    pub(crate) enabled: bool,
    pub(crate) deprecated: bool,
    pub(crate) id: Option<Cow<'a, str>>,
    pub(crate) provider_id: Option<Cow<'a, str>>,
    pub(crate) provider: Option<Cow<'a, str>>,
    pub(crate) name: Option<Cow<'a, str>>,
    pub(crate) family: Option<Cow<'a, str>>,
    pub(crate) context: Option<u64>,
    pub(crate) released: Option<Number>,
    pub(crate) cost: Option<RawCost>,
    pub(crate) tools: bool,
    pub(crate) inputs: ModelInputs,
    pub(crate) package: Option<Cow<'a, str>>,
    pub(crate) variants: Vec<RawVariant<'a>>,
    pub(crate) speed: Option<RawSpeed<'a>>,
    pub(crate) promotion: Option<RawPromotion<'a>>,
}

impl Default for RawModel<'_> {
    fn default() -> Self {
        Self {
            enabled: true, deprecated: false, id: None, provider_id: None, provider: None,
            name: None, family: None, context: None, released: None, cost: None,
            tools: false, inputs: ModelInputs::EMPTY, package: None, variants: Vec::new(), speed: None, promotion: None,
        }
    }
}

fn cost_entry_from_value(c: &Value) -> RawCostEntry {
    let Some(obj) = c.as_object() else { return RawCostEntry::default() };
    let num = |v: Option<&Value>| v.and_then(Value::as_number).cloned();
    let cache = obj.get("cache").and_then(Value::as_object);
    RawCostEntry {
        // Consumers only test key presence (`c.get("tier").is_none()`), never the tier value.
        has_tier: obj.contains_key("tier"),
        input: num(obj.get("input")),
        output: num(obj.get("output")),
        cache_read: cache.and_then(|c| num(c.get("read"))),
        cache_write: cache.and_then(|c| num(c.get("write"))),
    }
}

fn cost_from_value(v: &Value) -> Option<RawCost> {
    match v {
        Value::Array(items) => Some(RawCost::Array(items.iter().map(cost_entry_from_value).collect())),
        Value::Object(_) => Some(RawCost::Object(cost_entry_from_value(v))),
        _ => None,
    }
}

fn write_raw_provider(m: &mut ObjWriter<'_>, raw: &RawModel<'_>) -> JsonResult {
    if let Some(pid) = raw.provider_id.as_deref() {
        m.str("providerID", pid)?;
    } else if let Some(p) = raw.provider.as_deref() {
        m.str("provider", p)?;
    }
    Ok(())
}

fn write_raw_cost_entry(c: &RawCostEntry, out: &mut Vec<u8>) -> JsonResult {
    write_obj(out, |m| {
        if c.has_tier {
            m.bool("tier", true);
        }
        m.opt_number("input", c.input.as_ref())?;
        m.opt_number("output", c.output.as_ref())?;
        if c.cache_read.is_none() && c.cache_write.is_none() {
            return Ok(());
        }
        m.obj("cache", |cm| {
            cm.opt_number("read", c.cache_read.as_ref())?;
            cm.opt_number("write", c.cache_write.as_ref())
        })
    })
}

fn write_raw_limit_cost(m: &mut ObjWriter<'_>, context: Option<u64>, cost: Option<&RawCost>) -> JsonResult {
    if let Some(ctx) = context {
        m.obj("limit", |lm| lm.u64("context", ctx))?;
    }
    let Some(cost) = cost else { return Ok(()) };
    m.field("cost", |cbuf| match cost {
        RawCost::Array(items) => write_arr(cbuf, |arr| {
            items.iter().try_for_each(|item| arr.item(|buf| write_raw_cost_entry(item, buf)))
        }),
        RawCost::Object(entry) => write_raw_cost_entry(entry, cbuf),
    })
}

fn write_raw_experimental(m: &mut ObjWriter<'_>, speed: Option<&RawSpeed<'_>>, promo: Option<&RawPromotion<'_>>) -> JsonResult {
    if speed.is_none() && promo.is_none() {
        return Ok(());
    }
    m.obj("experimental", |em| {
        if let Some(sp) = speed {
            em.obj("speed", |sm| {
                sm.str("base", sp.base.as_ref())?;
                sm.str("id", sp.id.as_ref())?;
                if sp.faster { sm.bool("faster", true); }
                Ok(())
            })?;
        }
        if let Some(pr) = promo {
            em.obj("promotion", |pm| {
                pm.number("factor", &pr.factor)?;
                pm.str("until", pr.until.as_ref())
            })?;
        }
        Ok(())
    })
}

/// Writes one slimmed model entry in fixed key order, shared by `&Value` and zero-DOM encoders.
pub(crate) fn write_slim_model_item(arr: &mut ArrWriter<'_>, raw: &RawModel<'_>) -> JsonResult {
    let family = raw.family.as_deref().filter(|s| !s.is_empty());
    if !raw.enabled || raw.deprecated {
        let Some(id) = raw.id.as_deref() else { return Ok(()) };
        if raw.context.is_none() && raw.cost.is_none() && family.is_none() && raw.speed.is_none() && raw.promotion.is_none() {
            return Ok(());
        }
        return arr.item(|buf| {
            write_obj(buf, |m| {
                m.str("id", id)?;
                write_raw_provider(m, raw)?;
                m.opt_str("family", family)?;
                if !raw.enabled { m.bool("enabled", false); }
                if raw.deprecated { m.str("status", "deprecated")?; }
                write_raw_limit_cost(m, raw.context, raw.cost.as_ref())?;
                write_raw_experimental(m, raw.speed.as_ref(), raw.promotion.as_ref())
            })
        });
    }
    arr.item(|buf| {
        write_obj(buf, |m| {
            m.opt_str("id", raw.id.as_deref())?;
            write_raw_provider(m, raw)?;
            m.opt_str("name", raw.name.as_deref().filter(|s| !s.is_empty()))?;
            m.opt_str("family", family)?;
            if let Some(rel) = raw.released.as_ref().filter(|n| n.as_f64().is_some_and(|r| r != 0.0)) {
                m.obj("time", |tm| tm.number("released", rel))?;
            }
            write_raw_limit_cost(m, raw.context, raw.cost.as_ref())?;
            if raw.tools || !raw.inputs.is_empty() {
                m.obj("capabilities", |cm| {
                    if raw.tools { cm.bool("tools", true); }
                    if raw.inputs.is_empty() { return Ok(()); }
                    cm.field("input", |ibuf| write_arr(ibuf, |ia| raw.inputs.iter().try_for_each(|kind| ia.str(kind))))
                })?;
            }
            // Preserve `package` on all models (including explicit `""` for ACP routes vs non-empty
            // for native API routes and audio transport detection).
            m.opt_str("package", raw.package.as_deref())?;
            if !raw.variants.is_empty() {
                m.field("variants", |vbuf| {
                    write_arr(vbuf, |va| {
                        raw.variants.iter().try_for_each(|v| match v.acp_model_id.as_deref().filter(|s| !s.is_empty()) {
                            Some(acp_id) => va.item(|ibuf| {
                                write_obj(ibuf, |vm| {
                                    vm.str("id", v.id.as_ref())?;
                                    vm.obj("settings", |sm| sm.str("acpModelID", acp_id))
                                })
                            }),
                            None => va.str(v.id.as_ref()),
                        })
                    })
                })?;
            }
            write_raw_experimental(m, raw.speed.as_ref(), raw.promotion.as_ref())
        })
    })
}

fn speed_from_value(v: &Value) -> Option<RawSpeed<'_>> {
    let sp = if v["experimental"]["speed"].is_object() { &v["experimental"]["speed"] } else { &v["speed"] };
    let base = non_empty(&sp["base"])?;
    let id = non_empty(&sp["id"])?;
    Some(RawSpeed { base: Cow::Borrowed(base), id: Cow::Borrowed(id), faster: sp["faster"].as_bool().unwrap_or(false) })
}

fn promotion_from_value(v: &Value) -> Option<RawPromotion<'_>> {
    let pr = if v["experimental"]["promotion"].is_object() { &v["experimental"]["promotion"] } else { &v["promotion"] };
    let factor = pr["factor"].as_number().filter(|n| n.as_f64().is_some())?.clone();
    let until = non_empty(&pr["until"])?;
    Some(RawPromotion { factor, until: Cow::Borrowed(until) })
}

/// Keeps only the fields read by `ModelsVisitor` (`WireModel`, `compute_hidden`, `WireCost`,
/// and `WireModelInputs`) in `crates/session-view/src/pickers/parse_stream.rs` (fixed key
/// order). Only audio inputs need the package to identify the route. Drops per-variant option
/// blobs, headers, other API metadata, descriptions, and unused limits.
pub(super) fn write_slim_models(raw: &Value, out: &mut Vec<u8>) -> JsonResult {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for v in items {
        let caps = &v["capabilities"];
        let variants = v["variants"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| {
                let id = x["id"].as_str().or_else(|| x.as_str())?;
                let acp_model_id = x["settings"]["acpModelID"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(Cow::Borrowed);
                Some(RawVariant { id: Cow::Borrowed(id), acp_model_id })
            })
            .collect();
        let raw_model = RawModel {
            enabled: v["enabled"].as_bool().unwrap_or(true),
            deprecated: v["status"].as_str() == Some("deprecated"),
            id: v["id"].as_str().map(Cow::Borrowed),
            provider_id: v["providerID"].as_str().map(Cow::Borrowed),
            provider: v["provider"].as_str().map(Cow::Borrowed),
            name: v["name"].as_str().map(Cow::Borrowed),
            family: v["family"].as_str().map(Cow::Borrowed),
            context: v["limit"]["context"].as_u64(),
            released: v["time"]["released"].as_number().cloned(),
            cost: cost_from_value(&v["cost"]),
            tools: caps["tools"].as_bool().unwrap_or(false),
            inputs: ModelInputs::from_input(&caps["input"]),
            package: v["package"].as_str().map(Cow::Borrowed),
            variants,
            speed: speed_from_value(v),
            promotion: promotion_from_value(v),
        };
        write_slim_model_item(&mut arr, &raw_model)?;
    }
    arr.finish();
    Ok(())
}
