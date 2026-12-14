use crate::api::ApiImpl;
use crate::provider::Model;
use crate::schema::media::{MediaKind, MediaSource, kind_of};
use crate::schema::messages::{
    AssistantContentPart, MediaPart, Message, TextPart, ToolResultPart, UserContentPart,
};
use crate::schema::tools::{ToolResultContentPart, ToolResultValue};

fn marker(model: &Model, mime: &str, name: Option<&str>) -> Option<String> {
    let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
    let kind = match kind_of(&mime) {
        MediaKind::Document if mime == "application/pdf" => "pdf",
        MediaKind::Document | MediaKind::Other => return None,
        kind => kind.as_str(),
    };
    let allowed = model.modalities().is_none_or(|modalities| {
        modalities.input.iter().any(|input| {
            input == kind
                || input == &mime
                || input
                    .split_once('/')
                    .is_some_and(|(prefix, _)| prefix == kind)
        })
    });
    let blocked_image = model.provider().as_str() == "xai"
        && kind == "image"
        && !matches!(
            mime.as_str(),
            "image/*" | "image/png" | "image/jpeg" | "image/webp"
        );
    let blocked = matches!(&model.api().implementation, ApiImpl::Language(protocol) if !protocol.supports_media(&mime));
    if allowed && !blocked_image && !blocked {
        return None;
    }
    let label = name
        .filter(|name| !name.is_empty())
        .map_or_else(|| kind.to_owned(), |name| format!("\"{name}\""));
    let (source, unsupported) = if !allowed {
        ("model", kind)
    } else {
        ("API", mime.as_str())
    };
    Some(format!(
        "ERROR: Cannot read {label} (this {source} does not support {unsupported} input). Inform the user."
    ))
}

fn local(uri: &str) -> bool {
    uri.trim_start()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
}

fn media(model: &Model, part: &MediaPart) -> Option<TextPart> {
    // Hosted video references and other provider-owned files have their own protocol semantics.
    if matches!(part.media.source, MediaSource::Ref { .. })
        || matches!(&part.media.source, MediaSource::Url { url } if local(url))
    {
        return None;
    }
    marker(model, &part.media.media_type, part.filename.as_deref()).map(TextPart::new)
}

fn tool(model: &Model, part: &mut ToolResultPart) {
    if let ToolResultValue::Content { value } = &mut part.result {
        for item in value {
            if let ToolResultContentPart::File {
                mime,
                filename,
                uri,
                ..
            } = item
                && !uri.as_deref().is_some_and(local)
                && let Some(text) = marker(model, mime, filename.as_deref())
            {
                *item = ToolResultContentPart::Text { text };
            }
        }
    }
}

pub(crate) fn input_media(model: &Model, mut message: Message) -> Message {
    match &mut message {
        Message::System(_) => {}
        Message::User(user) => {
            for part in &mut user.content {
                if let UserContentPart::Media(asset) = part
                    && let Some(text) = media(model, asset)
                {
                    *part = UserContentPart::Text(text);
                }
            }
        }
        Message::Assistant(assistant) => {
            for part in &mut assistant.content {
                match part {
                    AssistantContentPart::Media(asset) => {
                        if let Some(text) = media(model, asset) {
                            *part = AssistantContentPart::Text(text);
                        }
                    }
                    AssistantContentPart::ToolResult(result) => tool(model, result),
                    _ => {}
                }
            }
        }
        Message::Tool(message) => message
            .content
            .iter_mut()
            .for_each(|part| tool(model, part)),
    }
    message
}
