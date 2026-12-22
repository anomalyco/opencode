//! The storybook's Status traces story (Timeline › Status traces): four stretches of real runs
//! replayed at their own timing, so the status line can be watched where it used to flicker.
//! Each is a recorded run's event stream with its quiet gaps (a call running, the model waiting
//! for its first token) cut to 1.2 s and every word scrubbed to placeholder letters of the same
//! length; the sub-second timing between parts is the real one.
//!
//! - Empty thoughts: steps that open on a thought summary arriving whole and closing within
//!   15 ms, then a call (Working, Thinking for 8–30 ms, Working).
//! - Thought, words, thought: a thought, a 240 ms reply fragment, another thought, then long ones.
//! - Mixed: empty thoughts between real short ones (334 ms, 642 ms).
//! - Short thought: a 480 ms thought between calls, then the reply.
//!
//! Recorded headless with
//! `--playground 'Timeline/Status traces' --variant 'Empty thoughts' --video out.mp4`.

use rune::Play;
use serde_json::{Value, json};

use crate::App;
use crate::stories::{Story, Trigger, emit, replay, sid};

const KEYS: &[Trigger] = &[replay(open)];

const VARIANTS: &[(&str, usize)] = &[("Empty thoughts", 0), ("Thought, words, thought", 1), ("Mixed", 2), ("Short thought", 3)];

/// The stretches, as `[{ name, events: [[seconds, type, data], …] }, …]`.
#[cfg(debug_assertions)]
const TRACES: &str = include_str!("status_traces.json");

const PROMPT: &str = "msg_zzzztrace_prompt";

#[cfg(debug_assertions)]
fn load_traces() -> Value {
    serde_json::from_str(TRACES).unwrap_or(Value::Null)
}

#[cfg(not(debug_assertions))]
#[cold]
#[inline(never)]
fn load_traces() -> Value {
    let Ok(bytes) = rune_deflate::decompress_raw_limit(&packed::DATA, packed::RAW_LEN) else { return Value::Null };
    if bytes.len() != packed::RAW_LEN {
        return Value::Null;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else { return Value::Null };
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let id = sid(s);
    s.running.insert(id.clone());
    let traces = load_traces();
    let Some(trace) = traces.get(*s.fixture_run.variant) else { return };
    emit(s, "session.prompted", json!({ "messageID": PROMPT, "text": "Lorem ipsum dolor sit amet, consectetur adipiscing elit." }), tx);
    let at = *s.clock + 0.3;
    for e in trace["events"].as_array().into_iter().flatten() {
        let (Some(t), Some(ty)) = (e[0].as_f64(), e[1].as_str()) else { continue };
        let mut d = e[2].clone();
        d["sessionID"] = id.clone().into();
        s.schedule(at + t, ty, d);
    }
    s.wake_at_playback();
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story::session("Timeline/Status traces", KEYS).variants(VARIANTS),
]);

#[cfg(not(debug_assertions))]
mod packed {
    use crate::plugin_host::runtime::types::packed::{BLOCK_LEN, BlockBuf, pack_slice_block};

    const RAW: &[u8] = include_str!("status_traces.json").as_bytes();
    pub(super) const RAW_LEN: usize = RAW.len();
    const MAX_BLOCKS: usize = 8;

    const _: () = assert!(
        RAW_LEN <= MAX_BLOCKS * BLOCK_LEN,
        "status_traces.json exceeds MAX_BLOCKS * BLOCK_LEN; extend BLOCK_SLOTS",
    );

    struct Block<const I: usize>;

    impl<const I: usize> Block<I> {
        const DATA: BlockBuf = pack_slice_block(RAW, I);
    }

    const BLOCK_SLOTS: [&BlockBuf; MAX_BLOCKS] = [
        &Block::<0>::DATA,
        &Block::<1>::DATA,
        &Block::<2>::DATA,
        &Block::<3>::DATA,
        &Block::<4>::DATA,
        &Block::<5>::DATA,
        &Block::<6>::DATA,
        &Block::<7>::DATA,
    ];

    const PACKED_LEN: usize = {
        let mut total = 0;
        let mut i = 0;
        while i < MAX_BLOCKS {
            total += BLOCK_SLOTS[i].len;
            i += 1;
        }
        total
    };

    pub(super) static DATA: [u8; PACKED_LEN] = {
        let mut out = [0; PACKED_LEN];
        let mut off = 0;
        let mut i = 0;
        while i < MAX_BLOCKS {
            let block = BLOCK_SLOTS[i];
            if block.len > 0 {
                let (src, _) = block.bytes.split_at(block.len);
                let (_, tail) = out.split_at_mut(off);
                let (dst, _) = tail.split_at_mut(block.len);
                dst.copy_from_slice(src);
                off += block.len;
            }
            i += 1;
        }
        assert!(off == PACKED_LEN);
        out
    };
}
