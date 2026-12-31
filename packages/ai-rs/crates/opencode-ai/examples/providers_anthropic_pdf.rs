//! Anthropic Messages PDF user input and PDF tool result example.

#[cfg(feature = "anthropic")]
mod example {
    use opencode_ai::providers::anthropic;
    use opencode_ai::{
        AssistantContentPart, AssistantMessage, CachePolicy, Client, MediaAsset, MediaPart,
        Message, Result, TextRequest, ToolCallPart, ToolDefinition, ToolResultContentPart,
        ToolResultPart, ToolResultValue,
    };
    use serde_json::{Map, json};

    pub const PDF_BASE64: &str = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvUmVzb3VyY2VzIDw8IC9Gb250IDw8IC9GMSA1IDAgUiA+PiA+PiAvQ29udGVudHMgNCAwIFIgPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA3NSA+PgpzdHJlYW0KQlQKL0YxIDE4IFRmCjcyIDcyMCBUZAooUERGIGNhc3NldHRlIHZlcmlmaWNhdGlvbiBjb2RlOiBPUkNISUQtNzM5MSkgVGoKRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNjUgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MzUKJSVFT0YK";

    pub async fn run_user_pdf(client: &Client) -> Result<String> {
        // #region anthropic-pdf
        let model = anthropic::Anthropic::from_env()
            .api_key("fixture")
            .model("claude-haiku-4-5-20251001");

        let answer = client
            .text(
                TextRequest::messages(
                    model,
                    [Message::user_parts([
                        MediaPart::new(MediaAsset::from_base64(PDF_BASE64, "application/pdf"))
                            .filename("verification.pdf")
                            .into(),
                        "Return only the verification code from the PDF.".into(),
                    ])],
                )
                .cache(CachePolicy::None)
                .max_tokens(40)
                .temperature(0.0),
            )
            .await?;
        // #endregion
        Ok(answer)
    }

    pub async fn run_tool_pdf(client: &Client) -> Result<String> {
        let model = anthropic::Anthropic::from_env()
            .api_key("fixture")
            .model("claude-haiku-4-5-20251001");
        let schema: Map<String, serde_json::Value> = serde_json::from_value(json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }))
        .unwrap();
        let read_pdf = ToolDefinition::new("read_pdf", "Read the attached PDF.", schema);

        client
            .generate(
                TextRequest::messages(
                    model,
                    [
                        Message::user("Return only the verification code from the PDF."),
                        Message::assistant(AssistantMessage::new(vec![
                            AssistantContentPart::ToolCall(ToolCallPart::new(
                                "call_pdf_1",
                                "read_pdf",
                                json!({}),
                            )),
                        ])),
                        Message::tool(ToolResultPart::new(
                            "call_pdf_1",
                            "read_pdf",
                            ToolResultValue::Content {
                                value: vec![
                                    ToolResultContentPart::Text {
                                        text: "PDF read successfully".into(),
                                    },
                                    ToolResultContentPart::File {
                                        uri: Some(format!(
                                            "data:application/pdf;base64,{PDF_BASE64}"
                                        )),
                                        data: None,
                                        mime: "application/pdf".into(),
                                        filename: Some("verification.pdf".into()),
                                    },
                                ],
                            },
                        )),
                    ],
                )
                .system("Read the PDF returned by the tool and follow the user's response format exactly.")
                .tools([read_pdf])
                .cache(CachePolicy::None)
                .max_tokens(40)
                .temperature(0.0),
            )
            .await
            .map(|response| response.message.text())
    }
}

#[cfg(all(feature = "reqwest-transport", feature = "anthropic"))]
#[tokio::main]
async fn main() -> opencode_ai::Result<()> {
    let client = opencode_ai::Client::default_http();
    println!("{}", example::run_user_pdf(&client).await?);
    println!("{}", example::run_tool_pdf(&client).await?);
    Ok(())
}

#[cfg(not(all(feature = "reqwest-transport", feature = "anthropic")))]
fn main() {}

#[cfg(all(test, feature = "anthropic"))]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    #[tokio::test]
    async fn replays_anthropic_pdf_cassettes() {
        let transport =
            CassetteTransport::load("pdf/anthropic-user-input", ReplayOptions::default()).unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        assert!(
            super::example::run_user_pdf(&client)
                .await
                .unwrap()
                .to_ascii_uppercase()
                .contains("ORCHID-7391")
        );
        transport.assert_exhausted();

        let transport =
            CassetteTransport::load("pdf/anthropic-tool-result", ReplayOptions::default()).unwrap();
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        assert!(
            super::example::run_tool_pdf(&client)
                .await
                .unwrap()
                .to_ascii_uppercase()
                .contains("ORCHID-7391")
        );
        transport.assert_exhausted();
    }
}
