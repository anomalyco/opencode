//! Static property keys, field decoders, and directional encoders for bound contract records and enums.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]

mod enums;
mod part_1;
mod part_2;

pub use part_1::*;
pub use part_2::*;
