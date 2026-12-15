//! Encode captured samples or existing PCM16 bytes for playback.

use opencode_plugin_spec::AudioCaptureFormat;

use super::CaptureConfig;

/// Encodes `i16` PCM samples into either a standard 44-byte RIFF/WAVE container or raw PCM16 LE.
pub(in crate::audio) fn encode_capture(samples: &[i16], opts: &CaptureConfig) -> Vec<u8> {
    match opts.format {
        AudioCaptureFormat::Wav => encode_wav(samples, opts.sample_rate, opts.channels),
        AudioCaptureFormat::Pcm16 => encode_pcm16(samples),
    }
}

/// Wraps raw little-endian 16-bit signed PCM bytes into a standard 44-byte RIFF/WAVE header.
pub(in crate::audio) fn pcm16_bytes_to_wav(raw_pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let valid_len = raw_pcm.len() & !1;
    let data_bytes = valid_len.min(u32::MAX as usize - 36) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    write_wav_header(&mut out, sample_rate, channels, data_bytes);
    out.extend_from_slice(&raw_pcm[..data_bytes as usize]);
    out
}

fn encode_wav(samples: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    let data_bytes = (samples.len().saturating_mul(2)).min(u32::MAX as usize - 36) as u32;
    let sample_count = (data_bytes / 2) as usize;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    write_wav_header(&mut out, sample_rate, channels, data_bytes);
    for &s in &samples[..sample_count] {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn encode_pcm16(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(2));
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn write_wav_header(out: &mut Vec<u8>, sample_rate: u32, channels: u16, data_bytes: u32) {
    let byte_rate = sample_rate.saturating_mul(u32::from(channels)).saturating_mul(2);
    let block_align = channels.saturating_mul(2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
}
