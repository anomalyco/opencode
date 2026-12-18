//! Directional PsychoScript encoders for bound contract string enums.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use opencode_plugin_spec as spec;
use rune_psychoscript::Data;
use rune_psychoscript::bridge::{HostCtx, Val};

use crate::bindings::{EncodeData, EncodeVal};

impl EncodeVal for spec::ColorScheme {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::CommentSide {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ComposerDelivery {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ComposerPicker {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ConsoleLevel {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::DiffMode {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::DiffSource {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::DiffStatus {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ImageStatus {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::LiveState {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::OfficeKind {
    #[inline]
    fn encode_data(self) -> Data {
        Data::String(self.as_str().to_owned())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::OfficeSignature {
    #[inline]
    fn encode_data(self) -> Data {
        Data::String(self.as_str().to_owned())
    }
}

impl EncodeVal for spec::PanelSidebarSide {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::PanelState {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::PluralCategory {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ServerState {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::SessionStatus {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ShaderStatus {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::TabKind {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::TextDirection {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::ThemeScheme {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

impl EncodeVal for spec::TurnRole {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::UpdaterPhase {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::UpdaterPhase {
    #[inline]
    fn encode_data(self) -> Data {
        Data::String(self.as_str().to_owned())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeVal for spec::UpdaterStage {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EncodeData for spec::UpdaterStage {
    #[inline]
    fn encode_data(self) -> Data {
        Data::String(self.as_str().to_owned())
    }
}

impl EncodeVal for spec::VideoStatus {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        ctx.new_str(self.as_str())
    }
}
