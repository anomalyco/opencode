//! Shared helpers for streaming speech protocols mirroring `packages/ai/src/protocols/utils/speech-stream.ts`.

use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;

use crate::error::{AiError, Result};
use crate::media::speech::{SpeechEvent, SpeechEventStream, SpeechFinishEvent, SpeechTimestamp};
use crate::schema::events::{ExperimentalUsage, Usage};
use crate::schema::media::{MediaAsset, MediaInfo};
use crate::schema::options::NativeMetadata;
use crate::transport::TimedBodyStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmEncoding {
    PcmS16le,
    PcmF32le,
    PcmMulaw,
    PcmAlaw,
}

impl PcmEncoding {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PcmS16le => "pcm_s16le",
            Self::PcmF32le => "pcm_f32le",
            Self::PcmMulaw => "pcm_mulaw",
            Self::PcmAlaw => "pcm_alaw",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "pcm_s16le" => Some(Self::PcmS16le),
            "pcm_f32le" => Some(Self::PcmF32le),
            "pcm_mulaw" => Some(Self::PcmMulaw),
            "pcm_alaw" => Some(Self::PcmAlaw),
            _ => None,
        }
    }

    pub fn default_media_type(&self) -> &'static str {
        match self {
            Self::PcmS16le | Self::PcmF32le => "audio/pcm",
            Self::PcmMulaw => "audio/mulaw",
            Self::PcmAlaw => "audio/alaw",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioOutputDesc {
    pub media_type: Option<String>,
    pub info: MediaInfo,
}

pub fn container(format: &str, sample_rate: Option<u32>) -> AudioOutputDesc {
    let media_type = match format {
        "mp3" => Some("audio/mpeg".to_owned()),
        "wav" => Some("audio/wav".to_owned()),
        "opus" => Some("audio/ogg".to_owned()),
        "aac" => Some("audio/aac".to_owned()),
        "flac" => Some("audio/flac".to_owned()),
        _ => None,
    };
    AudioOutputDesc {
        media_type,
        info: MediaInfo {
            format: Some(format.to_owned()),
            sample_rate,
            ..MediaInfo::default()
        },
    }
}

pub fn pcm(
    encoding: PcmEncoding,
    sample_rate: Option<u32>,
    media_type: Option<String>,
) -> AudioOutputDesc {
    AudioOutputDesc {
        media_type: Some(media_type.unwrap_or_else(|| encoding.default_media_type().to_owned())),
        info: MediaInfo {
            format: Some("pcm".to_owned()),
            encoding: Some(encoding.as_str().to_owned()),
            sample_rate,
            channels: Some(1),
            ..MediaInfo::default()
        },
    }
}

/// Extract `rate=<digits>` from a media type parameter string (e.g. `audio/L16;codec=pcm;rate=24000`).
pub fn parse_sample_rate(media_type: Option<&str>) -> Option<u32> {
    let lower = media_type?.to_ascii_lowercase();
    let idx = lower.find("rate=")?;
    let digits: String = lower[idx + 5..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u32>().ok()
}

pub fn timestamps_event(texts: &[String], starts: &[f64], ends: &[f64]) -> Option<SpeechEvent> {
    if texts.is_empty() {
        return None;
    }
    let items = texts
        .iter()
        .enumerate()
        .map(|(i, text)| SpeechTimestamp {
            text: text.clone(),
            start_seconds: starts.get(i).copied().unwrap_or(0.0),
            end_seconds: ends.get(i).copied().unwrap_or(0.0),
        })
        .collect();
    Some(SpeechEvent::Timestamps { items })
}

pub fn header_plan_credits(value: Option<&str>) -> Option<Usage> {
    let amount = value?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    Some(Usage {
        experimental: Some(ExperimentalUsage {
            plan_credits: Some(amount),
            ..ExperimentalUsage::default()
        }),
        ..Usage::default()
    })
}

pub fn header_input_characters(value: Option<&str>) -> Option<Usage> {
    let amount = value?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    Some(Usage {
        experimental: Some(ExperimentalUsage {
            input_characters: Some(amount as u64),
            ..ExperimentalUsage::default()
        }),
        ..Usage::default()
    })
}

/// Concatenate audio chunks with zero copy when a single chunk was received.
pub fn concat_chunks(mut chunks: Vec<Bytes>) -> Bytes {
    if chunks.len() == 1 {
        return chunks.pop().unwrap_or_default();
    }
    let total: usize = chunks.iter().map(Bytes::len).sum();
    let mut out = BytesMut::with_capacity(total);
    for chunk in chunks {
        out.extend_from_slice(&chunk);
    }
    out.freeze()
}

pub fn finish_audio(
    route_id: &str,
    chunks: Vec<Bytes>,
    output: AudioOutputDesc,
    usage: Option<Usage>,
    native: Option<NativeMetadata>,
    detail: Option<&str>,
) -> Result<SpeechEvent> {
    if chunks.is_empty() {
        let suffix = detail.map_or_else(String::new, |d| format!(" ({d})"));
        return Err(AiError::invalid_output(
            route_id,
            format!("The provider returned no audio{suffix}"),
            None,
        ));
    }
    let audio = MediaAsset::bytes_sniffed(concat_chunks(chunks), output.media_type.as_deref())
        .with_info(output.info);
    Ok(SpeechEvent::Finish(Box::new(SpeechFinishEvent {
        audio,
        usage,
        native,
    })))
}

/// Pull-based stream forwarding raw binary audio chunks as `AudioDelta` and emitting `Finish` at EOF.
///
/// Drives `body` directly with pull back-pressure and instant drop cancellation (no background task).
pub(crate) fn pull_raw_audio_stream(
    body: TimedBodyStream,
    route_id: String,
    desc: AudioOutputDesc,
    usage: Option<Usage>,
    native: Option<NativeMetadata>,
) -> SpeechEventStream {
    struct Reading {
        body: TimedBodyStream,
        chunks: Vec<Bytes>,
        desc: AudioOutputDesc,
        usage: Option<Usage>,
        native: Option<NativeMetadata>,
    }

    enum Phase {
        Reading(Box<Reading>),
        Done,
    }

    let state = (
        route_id,
        Phase::Reading(Box::new(Reading {
            body,
            chunks: Vec::new(),
            desc,
            usage,
            native,
        })),
    );

    SpeechEventStream::new(futures_util::stream::unfold(
        state,
        |(route_id, mut phase)| async move {
            loop {
                match phase {
                    Phase::Done => return None,
                    Phase::Reading(mut st) => match st.body.next().await {
                        Some(Ok(chunk)) => {
                            if chunk.is_empty() {
                                phase = Phase::Reading(st);
                                continue;
                            }
                            st.chunks.push(chunk.clone());
                            return Some((
                                Ok(SpeechEvent::AudioDelta { chunk }),
                                (route_id, Phase::Reading(st)),
                            ));
                        }
                        Some(Err(err)) => return Some((Err(err), (route_id, Phase::Done))),
                        None => {
                            let finish = finish_audio(
                                &route_id, st.chunks, st.desc, st.usage, st.native, None,
                            );
                            return Some((finish, (route_id, Phase::Done)));
                        }
                    },
                }
            }
        },
    ))
}
