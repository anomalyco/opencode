//! The computer's microphone and loudspeaker.

use std::sync::mpsc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig};

use super::ear::Ear;
use super::player::{Played, Player};

enum Sound {
    Speaker(Vec<f32>),
    Mic(Vec<f32>),
}

/// Keeps the devices open. Dropping it closes them, and with that the microphone light goes out.
pub struct Devices {
    pub player: Player,
    _streams: [Stream; 2],
}

impl Devices {
    /// `failed` is called when a device goes away in the middle of a call.
    pub fn open(
        played: impl FnMut(Played) + Send + 'static,
        mut hear: impl FnMut(&[f32]) + Send + 'static,
        failed: impl Fn(String) + Send + Clone + 'static,
    ) -> Result<Self, String> {
        let host = cpal::default_host();
        let speaker = host.default_output_device().ok_or("No loudspeaker or headphones were found.")?;
        let mic = host.default_input_device().ok_or("No microphone was found.")?;
        let speaker_config =
            speaker.default_output_config().map_err(|error| format!("The loudspeaker can't be used: {error}"))?;
        let mic_config =
            mic.default_input_config().map_err(|error| format!("The microphone can't be used: {error}"))?;
        let player = Player::new(speaker_config.sample_rate(), played);

        let (tx, rx) = mpsc::channel::<Sound>();
        let (mic_rate, speaker_rate) = (mic_config.sample_rate(), speaker_config.sample_rate());
        std::thread::spawn(move || {
            let mut ear = Ear::new(mic_rate, speaker_rate);
            // Ends when both streams are gone.
            for sound in rx {
                match sound {
                    Sound::Speaker(samples) => ear.speaker(&samples),
                    Sound::Mic(samples) => ear.mic(&samples, &mut hear),
                }
            }
        });

        let out = open_speaker(&speaker, &speaker_config, player.clone(), tx.clone(), failed.clone())
            .map_err(|error| format!("The loudspeaker can't be used: {error}"))?;
        let input = open_mic(&mic, &mic_config, tx, failed)
            .map_err(|error| format!("The microphone can't be used: {error}"))?;
        out.play()
            .and_then(|()| input.play())
            .map_err(|error| format!("The sound devices can't be started: {error}"))?;
        Ok(Self { player, _streams: [out, input] })
    }
}

fn stream_error(what: &'static str, failed: impl Fn(String)) -> impl FnMut(cpal::Error) {
    move |error| {
        // Dropouts and a switched default device are not the end of a call.
        if matches!(error.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated) {
            failed(format!("The {what} is gone: {error}"));
        } else {
            eprintln!("{what}: {error}");
        }
    }
}

fn open_speaker(
    device: &cpal::Device,
    config: &SupportedStreamConfig,
    player: Player,
    tap: mpsc::Sender<Sound>,
    failed: impl Fn(String) + Send + 'static,
) -> Result<Stream, cpal::Error> {
    match config.sample_format() {
        SampleFormat::I16 => speaker::<i16>(device, config.config(), player, tap, failed),
        SampleFormat::I32 => speaker::<i32>(device, config.config(), player, tap, failed),
        _ => speaker::<f32>(device, config.config(), player, tap, failed),
    }
}

fn speaker<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    player: Player,
    tap: mpsc::Sender<Sound>,
    failed: impl Fn(String) + Send + 'static,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels).max(1);
    device.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut mono = vec![0.0; out.len() / channels];
            player.pull(&mut mono);
            for (frame, sample) in out.chunks_mut(channels).zip(&mono) {
                frame.fill(T::from_sample(*sample));
            }
            let _ = tap.send(Sound::Speaker(mono));
        },
        stream_error("loudspeaker", failed),
        Some(Duration::from_secs(5)),
    )
}

fn open_mic(
    device: &cpal::Device,
    config: &SupportedStreamConfig,
    tap: mpsc::Sender<Sound>,
    failed: impl Fn(String) + Send + 'static,
) -> Result<Stream, cpal::Error> {
    match config.sample_format() {
        SampleFormat::I16 => mic::<i16>(device, config.config(), tap, failed),
        SampleFormat::I32 => mic::<i32>(device, config.config(), tap, failed),
        _ => mic::<f32>(device, config.config(), tap, failed),
    }
}

fn mic<T: SizedSample>(
    device: &cpal::Device,
    config: StreamConfig,
    tap: mpsc::Sender<Sound>,
    failed: impl Fn(String) + Send + 'static,
) -> Result<Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    device.build_input_stream(
        config,
        move |input: &[T], _: &cpal::InputCallbackInfo| {
            let mono = input
                .chunks(channels)
                .map(|frame| frame.iter().map(|sample| f32::from_sample(*sample)).sum::<f32>() / channels as f32)
                .collect();
            let _ = tap.send(Sound::Mic(mono));
        },
        stream_error("microphone", failed),
        Some(Duration::from_secs(5)),
    )
}
