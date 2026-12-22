//! Experimental audio transcription endpoints (`packages/protocol/src/groups/generate.ts`):
//! `GET /api/model?types=transcription` and `POST /api/experimental/generate/transcription`.
//!
//! Works identically on native desktop and `wasm32` web builds, letting Rune clients transcribe
//! microphone recordings through server-configured transcription models such as `opencode/jeff-asr`
//! without requiring a separate local dictation daemon.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::Server;
use crate::integration::with_location_query;
use crate::wire_error::WireError;

const TRANSCRIPTION_TIMEOUT: Duration = Duration::from_secs(60);

/// One enabled transcription model returned by `GET /api/model?types=transcription`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptionModel {
    pub provider_id: String,
    pub id: String,
    pub name: String,
}

impl TranscriptionModel {
    /// Canonical `providerID/id` model reference.
    pub fn ref_string(&self) -> String {
        format!("{}/{}", self.provider_id, self.id)
    }
}

/// Request payload for `POST /api/experimental/generate/transcription`.
#[derive(Clone, Debug)]
pub struct TranscriptionRequest {
    pub provider_id: String,
    pub model_id: String,
    pub audio_bytes: Vec<u8>,
    pub mime: String,
    pub language: Option<String>,
    pub prompt: Option<String>,
}

/// Response returned by `POST /api/experimental/generate/transcription`.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptionResult {
    pub text: String,
    pub language: Option<String>,
    pub duration: Option<f64>,
}

/// Encodes mono floating-point PCM (`[-1.0, 1.0]`) into a standard 44-byte header RIFF/WAVE
/// 16-bit signed little-endian PCM buffer suitable for `/api/experimental/generate/transcription`.
pub fn encode_wav_pcm16_mono(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len().saturating_mul(2)).min(u32::MAX as usize) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate.saturating_mul(2);
    let mut out = Vec::with_capacity(44usize.saturating_add(data_bytes as usize));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples.iter().take((data_bytes / 2) as usize) {
        let clamped = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
        let pcm = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

pub fn parse_transcription_models(v: &Value) -> Vec<TranscriptionModel> {
    v["data"]
        .as_array()
        .or_else(|| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let provider_id = item["providerID"].as_str()?.trim();
            let id = item["id"].as_str()?.trim();
            if provider_id.is_empty() || id.is_empty() {
                return None;
            }
            if item["enabled"].as_bool() == Some(false) {
                return None;
            }
            let name = item["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id);
            Some(TranscriptionModel {
                provider_id: provider_id.to_owned(),
                id: id.to_owned(),
                name: name.to_owned(),
            })
        })
        .collect()
}

pub fn parse_transcription_result(v: &Value) -> TranscriptionResult {
    let data = v.get("data").filter(|d| d.is_object()).unwrap_or(v);
    TranscriptionResult {
        text: data["text"].as_str().unwrap_or("").to_owned(),
        language: data["language"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        duration: data["duration"].as_f64().filter(|n| n.is_finite()),
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn transcription_models_path(directory: Option<&str>) -> String {
    with_location_query("/api/model?types=transcription", directory)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_transcription_models(res: Result<Value, WireError>) -> Result<Vec<TranscriptionModel>, WireError> {
    res.map(|v| parse_transcription_models(&v))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn transcription_body(req: &TranscriptionRequest) -> Value {
    let mut body = json!({
        "model": {
            "providerID": req.provider_id,
            "id": req.model_id,
        },
        "audio": {
            "data": STANDARD.encode(&req.audio_bytes),
            "mime": req.mime,
        },
    });
    if let Some(lang) = req.language.as_deref().filter(|s| !s.is_empty()) {
        body["language"] = Value::String(lang.to_owned());
    }
    if let Some(prompt) = req.prompt.as_deref().filter(|s| !s.is_empty()) {
        body["prompt"] = Value::String(prompt.to_owned());
    }
    body
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_transcription(res: Result<Value, WireError>) -> Result<TranscriptionResult, WireError> {
    res.map(|v| parse_transcription_result(&v))
}

impl Server {
    /// Lists enabled transcription models (`GET /api/model?types=transcription`).
    pub async fn list_transcription_models(&self, directory: Option<&str>) -> Result<Vec<TranscriptionModel>, WireError> {
        let path = transcription_models_path(directory);
        let res = self.get(&path).await;
        drop(path);
        finish_transcription_models(res)
    }

    /// Transcribes inline audio bytes via `POST /api/experimental/generate/transcription`.
    pub async fn transcribe_audio(&self, req: &TranscriptionRequest) -> Result<TranscriptionResult, WireError> {
        let body = transcription_body(req);
        let res = self
            .write_within(
                "POST",
                "/api/experimental/generate/transcription",
                Some(body),
                TRANSCRIPTION_TIMEOUT,
            )
            .await;
        finish_transcription(res)
    }
}
