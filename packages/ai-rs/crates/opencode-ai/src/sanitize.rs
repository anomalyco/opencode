//! Clean owned request fields before protocols stringify tool arguments and results.
//! Never decode or rewrite media assets or credentials.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::schema::messages::{
    AssistantContentPart, CompactionContent, MediaPart, Message, TextPart, ToolResultPart,
    UserContentPart,
};
use crate::schema::options::{HttpOptions, NativeMetadata, NativeOptions};
use crate::schema::request::Request;
use crate::schema::tools::{
    Freeform, ToolChoice, ToolEntry, ToolResultContentPart, ToolResultValue,
};

pub(crate) fn text(s: &mut String) {
    if s.contains('\0') {
        s.retain(|c| c != '\0');
    }
}

pub(crate) fn optional(s: &mut Option<String>) {
    if let Some(s) = s {
        text(s);
    }
}

pub(crate) fn json(value: &mut Value) {
    match value {
        Value::String(s) => text(s),
        Value::Array(items) => items.iter_mut().for_each(json),
        Value::Object(map) => object(map),
        _ => {}
    }
}

pub(crate) fn object(map: &mut Map<String, Value>) {
    // Keys are immutable; rebuild only maps that actually need a key renamed.
    if map.keys().any(|key| key.contains('\0')) {
        for (mut key, value) in std::mem::take(map) {
            text(&mut key);
            map.insert(key, value);
        }
    }
    map.values_mut().for_each(json);
}

pub(crate) fn options(native: &mut NativeOptions, http: &mut HttpOptions) {
    object(native);
    if let Some(body) = &mut http.body {
        json(body);
    }
}

pub(crate) fn language(request: &mut Request) {
    options(&mut request.native, &mut request.http);
    optional(&mut request.affinity);
    if let Some(stop) = &mut request.stop {
        stop.iter_mut().for_each(text);
    }
    if let Some(ToolChoice::Tool { name, .. }) = &mut request.tool_choice {
        text(name);
    }
    tools(&mut request.tools);
    for part in &mut request.system {
        text(&mut part.text);
    }
    for message in &mut request.messages {
        match message {
            Message::System(system) => {
                for part in &mut system.content {
                    text(&mut part.text);
                }
                if let Some(changes) = &mut system.tools {
                    tools(&mut changes.add);
                    changes.remove.iter_mut().for_each(text);
                }
            }
            Message::User(user) => {
                metadata(&mut user.native);
                for part in &mut user.content {
                    match part {
                        UserContentPart::Text(t) => text_part(t),
                        UserContentPart::Media(m) => media_part(m),
                    }
                }
            }
            Message::Assistant(assistant) => {
                metadata(&mut assistant.native);
                assistant.content.iter_mut().for_each(assistant_part);
            }
            Message::Tool(tool) => tool.content.iter_mut().for_each(result),
        }
    }
}

pub(crate) fn keys<T>(map: &mut BTreeMap<String, T>) {
    if map.keys().any(|key| key.contains('\0')) {
        for (mut key, value) in std::mem::take(map) {
            text(&mut key);
            map.insert(key, value);
        }
    }
}

fn metadata(native: &mut Option<NativeMetadata>) {
    if let Some(map) = native {
        keys(map);
        map.values_mut().for_each(object);
    }
}

fn text_part(part: &mut TextPart) {
    text(&mut part.text);
    metadata(&mut part.native);
}

fn media_part(part: &mut MediaPart) {
    optional(&mut part.filename);
    metadata(&mut part.native);
}

fn assistant_part(part: &mut AssistantContentPart) {
    match part {
        AssistantContentPart::Text(t) => text_part(t),
        AssistantContentPart::Media(m) => media_part(m),
        AssistantContentPart::Reasoning(r) => {
            text(&mut r.text);
            optional(&mut r.encrypted);
            metadata(&mut r.native);
        }
        AssistantContentPart::ToolCall(call) => {
            text(&mut call.id);
            text(&mut call.name);
            optional(&mut call.namespace);
            json(&mut call.input);
            metadata(&mut call.native);
        }
        AssistantContentPart::ToolResult(t) => result(t),
        AssistantContentPart::Compaction(c) => {
            optional(&mut c.id);
            match &mut c.content {
                CompactionContent::Summary(summary) => optional(summary),
                CompactionContent::Encrypted(data) => text(data),
            }
            metadata(&mut c.native);
        }
        AssistantContentPart::Effort(_) => {}
    }
}

fn result(part: &mut ToolResultPart) {
    text(&mut part.id);
    text(&mut part.name);
    optional(&mut part.namespace);
    metadata(&mut part.native);
    match &mut part.result {
        ToolResultValue::Text { value } | ToolResultValue::Error { value } => text(value),
        ToolResultValue::Json { value } => json(value),
        ToolResultValue::Content { value } => {
            for item in value {
                match item {
                    ToolResultContentPart::Text { text: s } => text(s),
                    ToolResultContentPart::File { filename, .. } => optional(filename),
                }
            }
        }
    }
}

fn tools(entries: &mut [ToolEntry]) {
    for entry in entries {
        match entry {
            ToolEntry::Tool(tool) => {
                text(&mut tool.name);
                text(&mut tool.description);
                json(&mut tool.input_schema);
                if let Some(schema) = &mut tool.output_schema {
                    json(schema);
                }
                if let Some(native) = &mut tool.native {
                    object(native);
                }
                match &mut tool.freeform {
                    Some(Freeform::Regex { pattern }) => text(pattern),
                    Some(Freeform::Lark { grammar }) => text(grammar),
                    _ => {}
                }
            }
            ToolEntry::Namespace(ns) => {
                text(&mut ns.name);
                optional(&mut ns.description);
                tools(&mut ns.tools);
            }
        }
    }
}
