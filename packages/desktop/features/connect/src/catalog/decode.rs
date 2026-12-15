use std::borrow::Cow;

use opencode_kit::integration::{
    Connection, ConnectionStatus, Field, FieldKind, FieldOption, Integration, Method, MethodKind,
    When,
};
use serde_json::Value;

use super::ProviderInfo;
use crate::list_intern::{ArrWriter, write_slim_provider_item};
use crate::picker_reads::JsonScanner;

pub fn parse_providers(v: &Value) -> Vec<ProviderInfo> {
    v["data"]
        .as_array()
        .or_else(|| v.as_array())
        .into_iter()
        .flatten()
        .map(|p| ProviderInfo {
            id: p["id"].as_str().unwrap_or_default().to_owned(),
            name: p["name"].as_str().unwrap_or_default().to_owned(),
            integration: p["integrationID"].as_str().map(str::to_owned),
        })
        .collect()
}

/// Zero-DOM streaming parser for `/api/provider` arrays (slim JSON + `Vec<ProviderInfo>` in one pass).
pub(crate) fn read_providers_array(sc: &mut JsonScanner<'_>, depth: usize) -> Result<(Vec<u8>, Vec<ProviderInfo>), String> {
    let mut out = Vec::with_capacity(256);
    let mut infos = Vec::new();
    let mut arr = ArrWriter::start(&mut out);
    sc.read_array(depth, |sc, d| {
        let (mut id, mut name, mut integration) = (None, None, None);
        sc.read_opt_object(d, |sc, k, fd| {
            match k {
                "id" => id = sc.read_opt_string(fd)?,
                "name" => name = sc.read_opt_string(fd)?,
                "integrationID" => integration = sc.read_opt_string(fd)?,
                _ => sc.skip_value(fd)?,
            }
            Ok(())
        })?;
        if let Some(id_s) = id.as_deref() {
            write_slim_provider_item(&mut arr, id_s, name.as_deref(), integration.as_deref())
                .map_err(|e| e.to_string())?;
        }
        infos.push(ProviderInfo {
            id: id.map(Cow::into_owned).unwrap_or_default(),
            name: name.map(Cow::into_owned).unwrap_or_default(),
            integration: integration.map(Cow::into_owned),
        });
        Ok(())
    })?;
    arr.finish();
    Ok((out, infos))
}

/// Zero-DOM streaming parser for `/api/integration` arrays, matching `opencode_kit::integration::parse_integrations`.
pub(crate) fn read_integrations_array(sc: &mut JsonScanner<'_>, depth: usize) -> Result<Vec<Integration>, String> {
    let mut out = Vec::new();
    sc.read_array(depth, |sc, d| {
        if sc.peek() == Some(b'{') {
            out.push(read_integration(sc, d)?);
        } else {
            sc.skip_value(d)?;
            out.push(Integration::default());
        }
        Ok(())
    })?;
    Ok(out)
}

fn read_integration(sc: &mut JsonScanner<'_>, depth: usize) -> Result<Integration, String> {
    let mut item = Integration::default();
    sc.read_object(depth, |sc, k, d| {
        match k {
            "id" => item.id = sc.read_opt_owned(d)?.unwrap_or_default(),
            "name" => item.name = sc.read_opt_owned(d)?.unwrap_or_default(),
            "methods" => {
                item.methods.clear();
                sc.read_opt_array(d, |sc, md| {
                    if sc.peek() == Some(b'{') {
                        if let Some(m) = read_method(sc, md)? { item.methods.push(m); }
                    } else {
                        sc.skip_value(md)?;
                    }
                    Ok(())
                })?;
            }
            "connections" => {
                item.connections.clear();
                sc.read_opt_array(d, |sc, cd| {
                    if sc.peek() == Some(b'{') {
                        item.connections.push(read_connection(sc, cd)?);
                    } else {
                        sc.skip_value(cd)?;
                        item.connections.push(Connection {
                            credential: false,
                            id: String::new(),
                            label: "$".to_owned(),
                            method: String::new(),
                            status: None,
                            identity: None,
                        });
                    }
                    Ok(())
                })?;
            }
            "metadata" => {
                item.source = None;
                sc.read_opt_object(d, |sc, mk, md| {
                    if mk == "source" { item.source = sc.read_opt_owned(md)?; } else { sc.skip_value(md)?; }
                    Ok(())
                })?;
            }
            "experimental" => {
                item.status = None;
                sc.read_opt_object(d, |sc, ek, ed| {
                    if ek == "status" { item.status = read_status(sc, ed)?.map(Box::new); } else { sc.skip_value(ed)?; }
                    Ok(())
                })?;
            }
            _ => sc.skip_value(d)?,
        }
        Ok(())
    })?;
    Ok(item)
}

fn read_method(sc: &mut JsonScanner<'_>, depth: usize) -> Result<Option<Method>, String> {
    let (mut kind_s, mut id, mut label, mut form) = (None, None, None, Vec::new());
    sc.read_object(depth, |sc, k, d| {
        match k {
            "type" => kind_s = sc.read_opt_string(d)?,
            "id" => id = sc.read_opt_owned(d)?,
            "label" => label = sc.read_opt_owned(d)?,
            "form" => {
                form.clear();
                sc.read_opt_array(d, |sc, fd| {
                    if sc.peek() == Some(b'{') {
                        if let Some(f) = read_field(sc, fd)? { form.push(f); }
                    } else {
                        sc.skip_value(fd)?;
                    }
                    Ok(())
                })?;
            }
            _ => sc.skip_value(d)?,
        }
        Ok(())
    })?;
    let kind = match kind_s.as_deref() {
        Some("env") => MethodKind::Env,
        Some("key") => MethodKind::Key,
        Some("oauth") => MethodKind::Oauth,
        Some("command") => MethodKind::Command,
        Some("external") => MethodKind::External,
        _ => return Ok(None),
    };
    Ok(Some(Method { kind, id, label, form }))
}

fn read_field(sc: &mut JsonScanner<'_>, depth: usize) -> Result<Option<Field>, String> {
    let (mut kind_s, mut url, mut key, mut title, mut description, mut placeholder) = (None, None, None, None, None, None);
    let (mut required, mut hidden, mut custom) = (false, false, false);
    let (mut default, mut options, mut when, mut min_items, mut max_items) = (None, Vec::new(), Vec::new(), None, None);
    sc.read_object(depth, |sc, k, d| {
        match k {
            "type" => kind_s = sc.read_opt_string(d)?,
            "url" => url = sc.read_opt_owned(d)?,
            "key" => key = sc.read_opt_owned(d)?,
            "title" => title = sc.read_opt_owned(d)?,
            "description" => description = sc.read_opt_owned(d)?,
            "placeholder" => placeholder = sc.read_opt_owned(d)?,
            "required" => required = sc.read_opt_bool(d)?.unwrap_or(false),
            "hidden" => hidden = sc.read_opt_bool(d)?.unwrap_or(false),
            "custom" => custom = sc.read_opt_bool(d)?.unwrap_or(false),
            "default" => default = sc.read_opt_non_null_value(d)?,
            "minItems" => min_items = sc.read_opt_u64(d)?.map(|n| n as usize),
            "maxItems" => max_items = sc.read_opt_u64(d)?.map(|n| n as usize),
            "options" => {
                options.clear();
                sc.read_opt_array(d, |sc, od| {
                    let (mut value, mut label, mut desc) = (String::new(), String::new(), None);
                    sc.read_opt_object(od, |sc, ok, ofd| {
                        match ok {
                            "value" => value = sc.read_opt_owned(ofd)?.unwrap_or_default(),
                            "label" => label = sc.read_opt_owned(ofd)?.unwrap_or_default(),
                            "description" => desc = sc.read_opt_owned(ofd)?,
                            _ => sc.skip_value(ofd)?,
                        }
                        Ok(())
                    })?;
                    options.push(FieldOption { value, label, description: desc });
                    Ok(())
                })?;
            }
            "when" => {
                when.clear();
                sc.read_opt_array(d, |sc, wd| {
                    let (mut wkey, mut equal, mut wval) = (String::new(), true, Value::Null);
                    sc.read_opt_object(wd, |sc, wk, wfd| {
                        match wk {
                            "key" => wkey = sc.read_opt_owned(wfd)?.unwrap_or_default(),
                            "op" => equal = sc.read_opt_string(wfd)?.as_deref() != Some("neq"),
                            "value" => wval = sc.read_raw_value(wfd)?,
                            _ => sc.skip_value(wfd)?,
                        }
                        Ok(())
                    })?;
                    when.push(When { key: wkey, equal, value: wval });
                    Ok(())
                })?;
            }
            _ => sc.skip_value(d)?,
        }
        Ok(())
    })?;
    let kind = match kind_s.as_deref() {
        Some("string") => FieldKind::String,
        Some("number") => FieldKind::Number,
        Some("integer") => FieldKind::Integer,
        Some("boolean") => FieldKind::Boolean,
        Some("multiselect") => FieldKind::Multiselect,
        Some("external") => FieldKind::External { url: url.unwrap_or_default() },
        _ => return Ok(None),
    };
    let Some(key) = key else { return Ok(None) };
    Ok(Some(Field { key, kind, title, description, required, hidden, custom, placeholder, default, options, when, min_items, max_items }))
}

fn read_status(sc: &mut JsonScanner<'_>, depth: usize) -> Result<Option<ConnectionStatus>, String> {
    let (mut message, mut url) = (String::new(), None);
    let is_obj = sc.read_opt_object(depth, |sc, k, d| {
        match k {
            "message" => message = sc.read_opt_owned(d)?.unwrap_or_default(),
            "url" => url = sc.read_opt_owned(d)?,
            _ => sc.skip_value(d)?,
        }
        Ok(())
    })?;
    Ok(is_obj.then_some(ConnectionStatus { message, url }))
}

fn read_connection(sc: &mut JsonScanner<'_>, depth: usize) -> Result<Connection, String> {
    let (mut credential, mut id, mut label, mut method, mut name, mut status, mut identity) =
        (false, None, None, None, None, None, None);
    sc.read_object(depth, |sc, k, d| {
        match k {
            "type" => credential = sc.read_opt_string(d)?.as_deref() == Some("credential"),
            "id" => id = sc.read_opt_owned(d)?,
            "label" => label = sc.read_opt_owned(d)?,
            "method" => method = sc.read_opt_owned(d)?,
            "name" => name = sc.read_opt_owned(d)?,
            "status" => status = read_status(sc, d)?,
            "experimental" => {
                identity = None;
                sc.read_opt_object(d, |sc, ek, ed| {
                    if ek == "identity" { identity = sc.read_opt_owned(ed)?.filter(|s| !s.is_empty()); } else { sc.skip_value(ed)?; }
                    Ok(())
                })?;
            }
            _ => sc.skip_value(d)?,
        }
        Ok(())
    })?;
    if credential {
        return Ok(Connection {
            credential: true,
            id: id.unwrap_or_default(),
            label: label.unwrap_or_default(),
            method: method.unwrap_or_default(),
            status,
            identity,
        });
    }
    let name = name.unwrap_or_default();
    Ok(Connection { credential: false, label: format!("${name}"), id: name, method: String::new(), status, identity: None })
}
