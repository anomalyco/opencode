//! Engine-wide Linux frame transport state machine.

use std::sync::Arc;

use super::{Failure, Gpu, TabFrames};

/// Engine-wide Linux frame transport. Transitions are one-way for the engine's lifetime.
pub enum Transport {
    Dmabuf(Arc<Gpu>),
    Readback(Arc<Gpu>),
    /// CEF paints linear BGRA (`shared_texture_enabled = 0`) uploaded into linear dmabufs.
    BgraDmabuf(Arc<Gpu>),
    Bgra,
}

pub enum TransportEffect {
    /// Switch live tabs to socket BGRA (`glReadPixels` or direct `CpuFrame`) without reopening.
    ReadBackTabs,
    /// Reopen live tabs without CEF shared textures.
    ReopenTabs,
}

impl Transport {
    /// Whether tabs under this transport open with `WindowInfo::shared_texture_enabled = 1`.
    pub fn uses_shared_texture(&self) -> bool {
        matches!(self, Transport::Dmabuf(_) | Transport::Readback(_))
    }

    /// Whether any `OnAcceleratedPaint` callback has arrived on this transport (always true once
    /// painting directly via `OnPaint` in `BgraDmabuf` or `Bgra`).
    pub fn seen_accelerated_paint(&self) -> bool {
        match self {
            Transport::Dmabuf(gpu) | Transport::Readback(gpu) => gpu.seen_accelerated_paint(),
            Transport::BgraDmabuf(_) | Transport::Bgra => true,
        }
    }

    pub fn step(&mut self, failure: Failure) -> Option<TransportEffect> {
        let (next, effect) = match (&*self, failure) {
            (Transport::Dmabuf(gpu), Failure::Share(reason)) => {
                eprintln!("browser engine: transport=readback ({reason})");
                (Transport::Readback(gpu.clone()), TransportEffect::ReadBackTabs)
            }
            (Transport::Dmabuf(gpu), Failure::Source(reason)) => {
                eprintln!("browser engine: transport=bgra-dmabuf ({reason})");
                (Transport::BgraDmabuf(gpu.clone()), TransportEffect::ReopenTabs)
            }
            (Transport::Dmabuf(_) | Transport::Readback(_), Failure::Read(reason))
            | (Transport::Readback(_), Failure::Source(reason)) => {
                eprintln!("browser engine: transport=bgra ({reason})");
                (Transport::Bgra, TransportEffect::ReopenTabs)
            }
            (Transport::BgraDmabuf(_), Failure::Share(reason) | Failure::Read(reason)) => {
                eprintln!("browser engine: transport=bgra ({reason})");
                (Transport::Bgra, TransportEffect::ReadBackTabs)
            }
            (Transport::Readback(_), Failure::Share(_))
            | (Transport::BgraDmabuf(_), Failure::Source(_))
            | (Transport::Bgra, _) => return None,
        };
        *self = next;
        Some(effect)
    }

    /// A new tab's frame ring: `None` when painting directly over socket `CpuFrame`.
    pub fn frames(&self) -> Option<TabFrames> {
        match self {
            Transport::Dmabuf(gpu) => Some(TabFrames::new(gpu.clone(), false)),
            Transport::Readback(gpu) => Some(TabFrames::new(gpu.clone(), true)),
            Transport::BgraDmabuf(gpu) => Some(TabFrames::new_cpu(gpu.clone())),
            Transport::Bgra => None,
        }
    }
}
