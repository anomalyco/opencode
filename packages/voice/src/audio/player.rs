//! The queue of speech waiting for the loudspeaker. The output device pulls from it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use sherpa_onnx::LinearResampler;

use super::SAY_RATE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Played {
    Started(u64),
    Done(u64),
}

struct Piece {
    id: u64,
    samples: VecDeque<f32>,
    ended: bool,
    started: bool,
}

struct State {
    pieces: VecDeque<Piece>,
    resampler: Option<LinearResampler>,
    paused: bool,
    gain: f32,
    ramp: f32,
    report: Box<dyn FnMut(Played) + Send>,
}

#[derive(Clone)]
pub struct Player(Arc<Mutex<State>>);

impl Player {
    pub fn new(rate: u32, report: impl FnMut(Played) + Send + 'static) -> Self {
        let resampler = (rate != SAY_RATE).then(|| LinearResampler::create(SAY_RATE as i32, rate as i32)).flatten();
        Self(Arc::new(Mutex::new(State {
            pieces: VecDeque::new(),
            resampler,
            paused: false,
            gain: 1.0,
            // 15 ms from full to silent: quick, without a click.
            ramp: 1.0 / (rate as f32 * 0.015),
            report: Box::new(report),
        })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Adds speech at `SAY_RATE` to the end of piece `id`.
    pub fn push(&self, id: u64, samples: &[f32]) {
        let mut state = self.state();
        let samples = match &state.resampler {
            Some(resampler) => resampler.resample(samples, false),
            None => samples.to_vec(),
        };
        match state.pieces.back_mut() {
            Some(piece) if piece.id == id => piece.samples.extend(samples),
            _ => state.pieces.push_back(Piece { id, samples: samples.into(), ended: false, started: false }),
        }
    }

    pub fn end(&self, id: u64) {
        let mut state = self.state();
        match state.pieces.iter_mut().find(|piece| piece.id == id) {
            Some(piece) => piece.ended = true,
            // Nothing could be said for it; the call must still move on.
            None => state.pieces.push_back(Piece { id, samples: VecDeque::new(), ended: true, started: false }),
        }
    }

    pub fn clear(&self) {
        let mut state = self.state();
        state.pieces.clear();
        state.paused = false;
        if let Some(resampler) = &state.resampler {
            resampler.reset();
        }
    }

    pub fn pause(&self, on: bool) {
        self.state().paused = on;
    }

    /// Fills `out` with what comes next, silence when there is nothing.
    pub fn pull(&self, out: &mut [f32]) {
        let mut state = self.state();
        let state = &mut *state;
        for slot in out.iter_mut() {
            let target = if state.paused { 0.0 } else { 1.0 };
            state.gain = if state.gain < target {
                (state.gain + state.ramp).min(target)
            } else {
                (state.gain - state.ramp).max(target)
            };
            *slot = 0.0;
            if state.gain == 0.0 {
                continue;
            }
            while let Some(piece) = state.pieces.front_mut() {
                if !piece.started && (piece.ended || !piece.samples.is_empty()) {
                    piece.started = true;
                    (state.report)(Played::Started(piece.id));
                }
                if let Some(sample) = piece.samples.pop_front() {
                    *slot = sample * state.gain;
                    break;
                }
                if !piece.ended {
                    break;
                }
                (state.report)(Played::Done(piece.id));
                state.pieces.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn player() -> (Player, mpsc::Receiver<Played>) {
        let (tx, rx) = mpsc::channel();
        (
            Player::new(SAY_RATE, move |event| {
                let _ = tx.send(event);
            }),
            rx,
        )
    }

    #[test]
    fn plays_in_order_and_reports() {
        let (player, rx) = player();
        player.push(1, &[0.5; 10]);
        player.push(2, &[0.25; 10]);
        player.end(1);
        let mut out = [0.0; 15];
        player.pull(&mut out);
        assert_eq!((out[9], out[10]), (0.5, 0.25));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Played::Started(1), Played::Done(1), Played::Started(2)]);
        // More is still being synthesised: silence, but not finished.
        player.pull(&mut out);
        assert_eq!(out[14], 0.0);
        assert!(rx.try_recv().is_err());
        player.end(2);
        player.pull(&mut out);
        assert_eq!(rx.try_recv(), Ok(Played::Done(2)));
    }

    #[test]
    fn a_pause_keeps_the_place_and_clear_drops_everything() {
        let (player, rx) = player();
        player.push(1, &[1.0; 2000]);
        let mut out = [0.0; 400];
        player.pull(&mut out);
        player.pause(true);
        player.pull(&mut out);
        assert_eq!(out[399], 0.0);
        player.pause(false);
        player.pull(&mut out);
        assert!(out[399] > 0.9);
        player.pause(true);
        player.clear();
        player.push(2, &[1.0; 500]);
        player.end(2);
        player.pull(&mut out);
        player.pull(&mut out);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Played::Started(1), Played::Started(2), Played::Done(2)]);
    }
}
