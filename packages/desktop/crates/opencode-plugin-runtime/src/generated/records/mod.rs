//! Static property keys, field decoders, and directional encoders for bound contract records and enums.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]

mod enums;
mod handles;
mod part_1;
mod part_2;
mod part_3;
mod part_4;

pub use handles::*;
pub use part_1::*;
pub use part_2::*;
pub use part_3::*;
pub use part_4::*;
