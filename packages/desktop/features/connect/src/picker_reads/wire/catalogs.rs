//! Decode streamed catalog responses into compact picker payloads.

use std::borrow::Cow;

use opencode_kit::integration::Integration;
use opencode_kit::model::ModelInputs;
use serde_json::Value;

use super::{JsonScanner, PickerList, PreparsedCatalog, PreparsedPickerPayload, json_err};
use crate::list_intern::{
    ArrWriter, PLUGIN_KEYS, RawAgent, RawConfigObj, RawCost, RawCostEntry, RawModel,
    RawPromotion, RawSpeed, StoredList, write_slim_agent_item, write_slim_config_item,
    write_slim_model_item,
};

pub(super) fn decode_picker_bytes(list: PickerList, bytes: &[u8]) -> Result<Option<PreparsedPickerPayload>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let mut sc = JsonScanner::new(text);
    let compact = |slim, canon, catalog| PreparsedPickerPayload {
        stored: StoredList::intern_preencoded(list, slim), canon, catalog, fresh: None,
    };
    match list {
        PickerList::Providers => Ok(sc.read_envelope(crate::catalog::read_providers_array)?
            .map(|((slim, p), canon)| compact(slim, canon, PreparsedCatalog::Providers(p)))),
        PickerList::Models => Ok(sc.read_envelope(|s, d| s.read_models_array(d))?
            .map(|(slim, canon)| compact(slim, canon, PreparsedCatalog::None))),
        PickerList::Agents => Ok(sc.read_envelope(|s, d| s.read_agents_array(d))?
            .map(|(slim, canon)| compact(slim, canon, PreparsedCatalog::None))),
        PickerList::Config => Ok(sc.read_envelope(|s, d| s.read_config_array(d))?
            .map(|(slim, canon)| compact(slim, canon, PreparsedCatalog::None))),
        PickerList::Integrations => Ok(sc.read_envelope(crate::catalog::read_integrations_array)?.map(|(items, canon)| {
            PreparsedPickerPayload {
                stored: StoredList::unprojected(), canon,
                catalog: PreparsedCatalog::Integrations(crate::catalog::intern_integrations(items)),
                fresh: None,
            }
        })),
    }
}

pub(super) fn decode_integrations_only(bytes: &[u8]) -> Result<Vec<Integration>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let mut sc = JsonScanner::new(text);
    Ok(sc.read_envelope(crate::catalog::read_integrations_array)?.map_or_else(Vec::new, |(list, _)| list))
}

impl<'a> JsonScanner<'a> {
    // ── /api/agent ───────────────────────────────────────────────────────────────────────────────

    fn read_agents_array(&mut self, depth: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(256);
        let mut arr = ArrWriter::start(&mut out);
        self.read_array(depth, |sc, d| {
            let (mut mode, mut hidden, mut id, mut name, mut native) = (None, None, None, None, None);
            let (mut mid, mut mprov, mut mvar) = (None, None, None);
            sc.read_opt_object(d, |sc, k, fd| {
                match k {
                    "mode" => mode = sc.read_opt_string(fd)?,
                    "hidden" => hidden = sc.read_opt_bool(fd)?,
                    "id" => id = sc.read_opt_string(fd)?,
                    "name" => name = sc.read_opt_string(fd)?,
                    "native" => native = sc.read_opt_bool(fd)?,
                    "model" => {
                        (mid, mprov, mvar) = (None, None, None);
                        sc.read_opt_object(fd, |sc, mk, md| {
                            match mk {
                                "id" => mid = sc.read_opt_string(md)?,
                                "providerID" => mprov = sc.read_opt_string(md)?,
                                "variant" => mvar = sc.read_opt_string(md)?,
                                _ => sc.skip_value(md)?,
                            }
                            Ok(())
                        })?;
                    }
                    _ => sc.skip_value(fd)?,
                }
                Ok(())
            })?;
            if mode.as_deref() == Some("subagent") || hidden.unwrap_or(false) { return Ok(()); }
            let agent = RawAgent {
                id: id.as_deref(), name: name.as_deref(), native,
                model_id: mid.as_deref(), model_provider: mprov.as_deref(), model_variant: mvar.as_deref(),
            };
            write_slim_agent_item(&mut arr, &agent).map_err(json_err)
        })?;
        arr.finish();
        Ok(out)
    }

    // ── /api/model ───────────────────────────────────────────────────────────────────────────────

    fn read_cost_entry(&mut self, depth: usize) -> Result<RawCostEntry, String> {
        let mut entry = RawCostEntry::default();
        self.read_object(depth, |sc, k, d| {
            match k {
                "tier" => { entry.has_tier = true; sc.skip_value(d)?; }
                "input" => entry.input = sc.read_opt_number(d)?,
                "output" => entry.output = sc.read_opt_number(d)?,
                "cache" => {
                    (entry.cache_read, entry.cache_write) = (None, None);
                    sc.read_opt_object(d, |sc, ck, cd| {
                        match ck {
                            "read" => entry.cache_read = sc.read_opt_number(cd)?,
                            "write" => entry.cache_write = sc.read_opt_number(cd)?,
                            _ => sc.skip_value(cd)?,
                        }
                        Ok(())
                    })?;
                }
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })?;
        Ok(entry)
    }

    fn read_opt_cost(&mut self, depth: usize) -> Result<Option<RawCost>, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'[') => {
                let mut entries = Vec::new();
                self.read_array(depth, |sc, d| {
                    if sc.peek() == Some(b'{') { entries.push(sc.read_cost_entry(d)?); } else { sc.skip_value(d)?; entries.push(RawCostEntry::default()); }
                    Ok(())
                })?;
                Ok(Some(RawCost::Array(entries)))
            }
            Some(b'{') => self.read_cost_entry(depth).map(|e| Some(RawCost::Object(e))),
            _ => { self.skip_value(depth)?; Ok(None) }
        }
    }

    fn read_capabilities(&mut self, depth: usize) -> Result<(bool, ModelInputs), String> {
        let (mut tools, mut inputs) = (false, ModelInputs::EMPTY);
        self.read_opt_object(depth, |sc, k, d| {
            match k {
                "tools" => tools = sc.read_opt_bool(d)?.unwrap_or(false),
                "input" => {
                    sc.skip_ws();
                    inputs = ModelInputs::EMPTY;
                    match sc.peek() {
                        Some(b'[') => sc.read_array(d, |sc, id| {
                            if let Some(s) = sc.read_opt_string(id)? { inputs.insert(&s); }
                            Ok(())
                        })?,
                        Some(b'{') => sc.read_object(d, |sc, ik, id| {
                            inputs.set(ik, sc.read_opt_bool(id)?.unwrap_or(false));
                            Ok(())
                        })?,
                        _ => sc.skip_value(d)?,
                    }
                }
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })?;
        Ok((tools, inputs))
    }

    fn read_opt_speed(&mut self, depth: usize) -> Result<Option<Option<RawSpeed<'a>>>, String> {
        let (mut base, mut id, mut faster) = (None, None, false);
        if !self.read_opt_object(depth, |sc, k, d| {
            match k {
                "base" => base = sc.read_opt_string(d)?,
                "id" => id = sc.read_opt_string(d)?,
                "faster" => faster = sc.read_opt_bool(d)?.unwrap_or(false),
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })? {
            return Ok(None);
        }
        let sp = base.filter(|s| !s.is_empty()).zip(id.filter(|s| !s.is_empty()))
            .map(|(base, id)| RawSpeed { base, id, faster });
        Ok(Some(sp))
    }

    fn read_opt_promotion(&mut self, depth: usize) -> Result<Option<Option<RawPromotion<'a>>>, String> {
        let (mut factor, mut until) = (None, None);
        if !self.read_opt_object(depth, |sc, k, d| {
            match k {
                "factor" => factor = sc.read_opt_number(d)?,
                "until" => until = sc.read_opt_string(d)?,
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })? {
            return Ok(None);
        }
        let pr = factor.filter(|n| n.as_f64().is_some()).zip(until.filter(|s| !s.is_empty()))
            .map(|(factor, until)| RawPromotion { factor, until });
        Ok(Some(pr))
    }

    fn read_models_array(&mut self, depth: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(1024);
        let mut arr = ArrWriter::start(&mut out);
        self.read_array(depth, |sc, d| {
            let mut m = RawModel::default();
            let (mut exp_speed, mut top_speed, mut exp_promo, mut top_promo) = (None, None, None, None);
            sc.read_opt_object(d, |sc, k, fd| {
                match k {
                    "enabled" => m.enabled = sc.read_opt_bool(fd)?.unwrap_or(true),
                    "status" => m.deprecated = sc.read_opt_string(fd)?.as_deref() == Some("deprecated"),
                    "id" => m.id = sc.read_opt_string(fd)?,
                    "providerID" => m.provider_id = sc.read_opt_string(fd)?,
                    "provider" => m.provider = sc.read_opt_string(fd)?,
                    "name" => m.name = sc.read_opt_string(fd)?,
                    "family" => m.family = sc.read_opt_string(fd)?,
                    "limit" => {
                        m.context = None;
                        sc.read_opt_object(fd, |sc, lk, ld| {
                            if lk == "context" { m.context = sc.read_opt_u64(ld)?; } else { sc.skip_value(ld)?; }
                            Ok(())
                        })?;
                    }
                    "time" => {
                        m.released = None;
                        sc.read_opt_object(fd, |sc, tk, td| {
                            if tk == "released" { m.released = sc.read_opt_number(td)?; } else { sc.skip_value(td)?; }
                            Ok(())
                        })?;
                    }
                    "cost" => m.cost = sc.read_opt_cost(fd)?,
                    "capabilities" => { (m.tools, m.inputs) = sc.read_capabilities(fd)?; }
                    "package" => m.package = sc.read_opt_string(fd)?,
                    "variants" => {
                        m.variants.clear();
                        sc.read_opt_array(fd, |sc, vd| {
                            match sc.peek() {
                                Some(b'"') => m.variants.push(crate::list_intern::RawVariant {
                                    id: sc.read_string()?,
                                    acp_model_id: None,
                                }),
                                Some(b'{') => {
                                    let (mut vid, mut acp_model_id) = (None, None);
                                    sc.read_object(vd, |sc, vk, vfd| {
                                        match vk {
                                            "id" => vid = sc.read_opt_string(vfd)?,
                                            "settings" => {
                                                sc.read_opt_object(vfd, |sc, sk, sd| {
                                                    if sk == "acpModelID" {
                                                        acp_model_id = sc.read_opt_string(sd)?.filter(|s| !s.is_empty());
                                                    } else {
                                                        sc.skip_value(sd)?;
                                                    }
                                                    Ok(())
                                                })?;
                                            }
                                            _ => sc.skip_value(vfd)?,
                                        }
                                        Ok(())
                                    })?;
                                    if let Some(id) = vid {
                                        m.variants.push(crate::list_intern::RawVariant { id, acp_model_id });
                                    }
                                }
                                _ => sc.skip_value(vd)?,
                            }
                            Ok(())
                        })?;
                    }
                    "experimental" => {
                        (exp_speed, exp_promo) = (None, None);
                        sc.read_opt_object(fd, |sc, ek, ed| {
                            match ek {
                                "speed" => exp_speed = sc.read_opt_speed(ed)?,
                                "promotion" => exp_promo = sc.read_opt_promotion(ed)?,
                                _ => sc.skip_value(ed)?,
                            }
                            Ok(())
                        })?;
                    }
                    "speed" => top_speed = sc.read_opt_speed(fd)?.flatten(),
                    "promotion" => top_promo = sc.read_opt_promotion(fd)?.flatten(),
                    _ => sc.skip_value(fd)?,
                }
                Ok(())
            })?;
            m.speed = exp_speed.unwrap_or(top_speed);
            m.promotion = exp_promo.unwrap_or(top_promo);
            write_slim_model_item(&mut arr, &m).map_err(json_err)
        })?;
        arr.finish();
        Ok(out)
    }

    // ── /api/config ──────────────────────────────────────────────────────────────────────────────

    fn read_config_obj(&mut self, depth: usize) -> Result<RawConfigObj, String> {
        let mut obj = RawConfigObj::default();
        self.read_object(depth, |sc, k, d| {
            if k == "model" {
                obj.model = sc.read_opt_non_null_value(d)?;
            } else if let Some(idx) = PLUGIN_KEYS.iter().position(|&pk| pk == k) {
                obj.plugins[idx] = sc.read_opt_non_null_value(d)?;
            } else {
                sc.skip_value(d)?;
            }
            Ok(())
        })?;
        Ok(obj)
    }

    fn read_config_array(&mut self, depth: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(256);
        let mut arr = ArrWriter::start(&mut out);
        self.read_array(depth, |sc, d| {
            let mut kind: Option<Cow<'a, str>> = None;
            let mut info: Option<RawConfigObj> = None;
            let mut top_plugins: [Option<Value>; 4] = Default::default();
            if !sc.read_opt_object(d, |sc, k, fd| {
                if k == "type" {
                    kind = sc.read_opt_string(fd)?;
                } else if k == "info" {
                    sc.skip_ws();
                    info = if sc.peek() == Some(b'{') { Some(sc.read_config_obj(fd)?) } else { sc.skip_value(fd)?; None };
                } else if let Some(idx) = PLUGIN_KEYS.iter().position(|&pk| pk == k) {
                    top_plugins[idx] = sc.read_opt_non_null_value(fd)?;
                } else {
                    sc.skip_value(fd)?;
                }
                Ok(())
            })? {
                return Ok(());
            }
            let is_doc = kind.as_deref() == Some("document");
            let kept = if is_doc {
                let Some(info) = info else { return Ok(()) };
                info
            } else {
                RawConfigObj { model: None, plugins: top_plugins }
            };
            write_slim_config_item(&mut arr, is_doc, &kept).map_err(json_err)
        })?;
        arr.finish();
        Ok(out)
    }
}
