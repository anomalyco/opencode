//! Pure explicit state machine for the optional Office shared-fence GPU frame lane.
//!
//! Zero I/O, zero locks, zero globals, zero `unsafe` code.

use office_protocol::gpu::{
    fence_handle_name, frame_byte_size, is_valid_handle_name, is_valid_session_nonce,
    texture_handle_name,
};
#[cfg(target_os = "macos")]
use office_protocol::MACOS_GPU_POOL_SLOTS;
#[cfg(target_os = "windows")]
use office_protocol::MAX_GPU_POOL_SLOTS;
use office_protocol::{
    AdapterLuid, GPU_LANE_VERSION, GpuAlphaMode, GpuColorSpace, GpuLaneCapabilities, GpuLaneOffer,
    GpuLaneStatus, GpuPixelFormat, GpuPoolSlot, GpuTransportKind, MAX_GPU_POOL_BYTES,
};
use rune::compose::DeviceKey;
use rustc_hash::FxHashMap;

/// In-flight host offer awaiting `Response::GpuLane`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingOffer {
    pub epoch: u64,
    pub transport: GpuTransportKind,
    pub luid: AdapterLuid,
    pub device: Option<DeviceKey>,
    pub nonce: String,
    pub max_slots: u32,
    pub max_pool_bytes: u64,
}

/// Active validated shared texture pool slot registered by the engine for the current epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredSlot {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub texture_name: String,
    pub release_fence_name: String,
    /// True while a host `GpuFrameLease` is actively held for this slot prior to release.
    pub in_flight: bool,
}

/// Per-slot monotonic watermarks preserved across retire/re-register within an epoch so a peer
/// cannot roll back generation or per-slot release-fence ordering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotWatermark {
    pub last_generation: u64,
    pub last_release_fence_value: u64,
}

/// Boxed payload for [`GpuLaneState::Negotiating`].
#[derive(Clone, Debug)]
pub struct NegotiatingLane {
    pub caps: GpuLaneCapabilities,
    pub pending: Option<PendingOffer>,
}

/// Boxed payload for [`GpuLaneState::Active`].
#[derive(Clone, Debug)]
pub struct ActiveLane {
    pub caps: GpuLaneCapabilities,
    pub epoch: u64,
    pub transport: GpuTransportKind,
    pub luid: AdapterLuid,
    pub device: Option<DeviceKey>,
    pub nonce: String,
    pub max_slots: u32,
    pub max_pool_bytes: u64,
    pub slots: FxHashMap<u32, RegisteredSlot>,
    pub watermarks: FxHashMap<u32, SlotWatermark>,
}

/// Boxed payload for [`GpuLaneState::FallbackBytes`].
#[derive(Clone, Debug)]
pub struct FallbackLane {
    pub reason: String,
    /// Retained when fallback was device/adapter-scoped so a distinct adapter LUID or a
    /// recreated host GPU device (`DeviceKey`) can renegotiate on a higher epoch.
    pub caps: Option<GpuLaneCapabilities>,
    /// `(luid, device)` pair that already declined or failed, preventing retry loops on the
    /// same broken device while allowing renegotiation after a device reset or GPU switch.
    pub failed_device: Option<(AdapterLuid, Option<DeviceKey>)>,
}

/// Explicit state machine for the optional Office GPU frame lane (`16 B` on 64-bit).
///
/// `FallbackBytes` <-> `Negotiating` -> `Active` -> `FallbackBytes`.
#[derive(Clone, Debug)]
pub enum GpuLaneState {
    /// Engine advertised compatible GPU capabilities; awaiting host adapter LUID or engine reply.
    Negotiating(Box<NegotiatingLane>),
    /// Shared GPU frame lane (Windows DX12 shared-fence or macOS `IOSurface` Mach) is active for
    /// `epoch`.
    Active(Box<ActiveLane>),
    /// Standard RGBA8 stdio byte pipe (before `Hello`, old engine, unsupported platform, missing
    /// or mismatched adapter, device loss, validation/import error, or stopped sidecar).
    FallbackBytes(Box<FallbackLane>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<GpuLaneState>() == 16);

impl Default for GpuLaneState {
    fn default() -> Self {
        Self::hard_fallback("office engine not started")
    }
}

impl GpuLaneState {
    fn hard_fallback(reason: impl Into<String>) -> Self {
        Self::FallbackBytes(Box::new(FallbackLane {
            reason: reason.into(),
            caps: None,
            failed_device: None,
        }))
    }

    fn caps(&self) -> Option<&GpuLaneCapabilities> {
        match self {
            Self::Negotiating(n) => Some(&n.caps),
            Self::Active(a) => Some(&a.caps),
            Self::FallbackBytes(f) => f.caps.as_ref(),
        }
    }

    /// True when the running engine advertised reusable GPU lane capabilities.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn has_caps(&self) -> bool {
        self.caps().is_some()
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn bound_luid_device(&self) -> Option<(AdapterLuid, Option<DeviceKey>, bool)> {
        match self {
            Self::Active(a) => Some((a.luid, a.device, false)),
            Self::Negotiating(n) => n.pending.as_ref().map(|p| (p.luid, p.device, false)),
            Self::FallbackBytes(f) => match (&f.failed_device, &f.caps) {
                (Some((fl, fd)), Some(_)) => Some((*fl, *fd, true)),
                _ => None,
            },
        }
    }

    /// True when `HostAdapterChanged` would actually issue a new `ConfigureGpuLane` offer.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn needs_offer(
        &self,
        device: DeviceKey,
        luid: Option<AdapterLuid>,
        device_reset: bool,
    ) -> bool {
        let Some(next) = luid.filter(|_| self.has_caps()) else { return false };
        if device_reset {
            return true;
        }
        match self.bound_luid_device() {
            Some((cur, cur_dev, is_failed)) => {
                cur != next || (is_failed && cur_dev.is_some_and(|d| d != device))
            }
            None => true,
        }
    }

    /// True when the active/pending/failed entry has not yet bound its initial `DeviceKey`.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn needs_device_bind(&self) -> bool {
        matches!(self, Self::Negotiating(n) if n.pending.is_none())
            || self.bound_luid_device().is_some_and(|(_, dev, _)| dev.is_none())
    }
}

/// Pure input events driving [`step`].
pub(crate) enum GpuLaneEvent {
    EngineHello {
        caps: Option<GpuLaneCapabilities>,
        host_luid: Option<AdapterLuid>,
        epoch: u64,
        nonce: Option<String>,
        enabled: bool,
    },
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    HostAdapterChanged {
        device: DeviceKey,
        luid: Option<AdapterLuid>,
        device_reset: bool,
        epoch: u64,
        nonce: Option<String>,
        enabled: bool,
    },
    EngineStatus(GpuLaneStatus),
    RegisterSlot(GpuPoolSlot),
    RetireSlot {
        epoch: u64,
        slot_id: u32,
        generation: u64,
    },
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    ImportFailed {
        epoch: u64,
        reason: String,
    },
    #[cfg(target_os = "macos")]
    NegotiationFailed {
        epoch: u64,
        reason: String,
    },
    /// A CPU Office compositor is actively presenting or settled on `RenderTier::SoftwareCpu`.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    DisableForCpuConsumer,
    EngineStopped,
}

/// Pure side-effects returned by [`step`] for the caller to execute outside the state lock.
pub(crate) enum GpuLaneEffect {
    SendConfigure(GpuLaneOffer),
    SendDisable { epoch: u64, reason: String },
    InvalidatePending,
    RetireSurfaceSlot { epoch: u64, slot_id: u32, generation: u64 },
    LogWarning(String),
}

/// Pure transition function for [`GpuLaneState`]; performs zero I/O or locking.
pub(crate) fn step(state: &mut GpuLaneState, event: GpuLaneEvent) -> Vec<GpuLaneEffect> {
    match event {
        GpuLaneEvent::EngineHello { caps: None, .. } => {
            *state = GpuLaneState::hard_fallback("engine does not advertise GPU frame lane capability");
            vec![GpuLaneEffect::InvalidatePending]
        }
        GpuLaneEvent::EngineHello { enabled: false, .. } => {
            *state = GpuLaneState::hard_fallback("GPU frame lane unavailable or disabled on this host");
            vec![GpuLaneEffect::InvalidatePending]
        }
        GpuLaneEvent::EngineHello { caps: Some(caps), host_luid, epoch, nonce, enabled: true } => {
            let Some((transport, max_slots)) = select_transport(&caps) else {
                *state = GpuLaneState::hard_fallback("incompatible engine GPU frame lane capabilities");
                return vec![GpuLaneEffect::InvalidatePending];
            };
            match (host_luid, nonce) {
                (Some(luid), Some(nonce)) if is_valid_session_nonce(&nonce) && epoch > 0 => {
                    let (pending, offer) = build_offer(&caps, transport, max_slots, epoch, luid, None, nonce);
                    *state = GpuLaneState::Negotiating(Box::new(NegotiatingLane { caps, pending: Some(pending) }));
                    vec![GpuLaneEffect::InvalidatePending, GpuLaneEffect::SendConfigure(offer)]
                }
                (Some(_), _) => {
                    *state = GpuLaneState::hard_fallback("failed to generate OS CSPRNG GPU lane session nonce");
                    vec![
                        GpuLaneEffect::LogWarning(
                            "office: OS CSPRNG unavailable for GPU lane nonce; using RGBA8 bytes".to_owned(),
                        ),
                        GpuLaneEffect::InvalidatePending,
                    ]
                }
                (None, _) => {
                    *state = GpuLaneState::Negotiating(Box::new(NegotiatingLane { caps, pending: None }));
                    vec![GpuLaneEffect::InvalidatePending]
                }
            }
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        GpuLaneEvent::HostAdapterChanged { device, luid, device_reset, epoch, nonce, enabled } => {
            if !enabled {
                return disable_active_or_pending(
                    state,
                    "GPU frame lane disabled on host".to_owned(),
                    None,
                    None,
                );
            }
            if !device_reset {
                match (&mut *state, luid) {
                    (GpuLaneState::Active(a), Some(next)) if a.luid == next => {
                        a.device.get_or_insert(device);
                        return Vec::new();
                    }
                    (GpuLaneState::Negotiating(n), Some(next))
                        if n.pending.as_ref().is_some_and(|p| p.luid == next) =>
                    {
                        if let Some(p) = &mut n.pending {
                            p.device.get_or_insert(device);
                        }
                        return Vec::new();
                    }
                    (GpuLaneState::FallbackBytes(f), Some(next))
                        if f.failed_device.is_some_and(|(fl, fd)| {
                            fl == next && (fd == Some(device) || fd.is_none())
                        }) =>
                    {
                        if let Some((_, fd)) = &mut f.failed_device {
                            fd.get_or_insert(device);
                        }
                        return Vec::new();
                    }
                    (GpuLaneState::FallbackBytes(f), _) if f.caps.is_none() => return Vec::new(),
                    _ => {}
                }
            } else if !state.has_caps() {
                return Vec::new();
            }

            let old_epoch = active_or_pending_epoch(state);
            let Some(caps) = state.caps().cloned() else {
                return Vec::new();
            };
            let Some(next) = luid else {
                return disable_active_or_pending(
                    state,
                    "host D3D12 adapter LUID unavailable".to_owned(),
                    Some(caps),
                    None,
                );
            };
            let mut effects = Vec::new();
            if let Some(old) = old_epoch {
                let reason = if device_reset {
                    "host GPU device reset; rotating GPU lane epoch".to_owned()
                } else {
                    "host GPU adapter changed; rotating GPU lane epoch".to_owned()
                };
                effects.push(GpuLaneEffect::SendDisable { epoch: old, reason });
            }
            effects.push(GpuLaneEffect::InvalidatePending);
            let Some(nonce) = nonce.filter(|n| is_valid_session_nonce(n)) else {
                *state = GpuLaneState::hard_fallback("failed to generate OS CSPRNG GPU lane session nonce");
                effects.push(GpuLaneEffect::LogWarning(
                    "office: OS CSPRNG unavailable for GPU lane nonce; using RGBA8 bytes".to_owned(),
                ));
                return effects;
            };
            let Some((transport, max_slots)) = select_transport(&caps).filter(|_| epoch > 0) else {
                *state = GpuLaneState::hard_fallback("incompatible engine GPU frame lane capabilities");
                return effects;
            };
            let (pending, offer) = build_offer(&caps, transport, max_slots, epoch, next, Some(device), nonce);
            *state = GpuLaneState::Negotiating(Box::new(NegotiatingLane { caps, pending: Some(pending) }));
            effects.push(GpuLaneEffect::SendConfigure(offer));
            effects
        }
        GpuLaneEvent::EngineStatus(GpuLaneStatus::Active {
            epoch,
            transport,
            adapter_luid,
            format,
            color_space,
            alpha,
            max_slots,
            max_pool_bytes,
        }) => {
            if !matches!(&*state, GpuLaneState::Negotiating(n) if n.pending.as_ref().is_some_and(|p| p.epoch == epoch)) {
                return Vec::new();
            }
            let GpuLaneState::Negotiating(neg) = std::mem::take(state) else {
                return Vec::new();
            };
            let NegotiatingLane { caps, pending: Some(p) } = *neg else {
                return Vec::new();
            };
            let valid = transport == p.transport
                && adapter_luid == p.luid
                && format == GpuPixelFormat::Bgra8Unorm
                && color_space == GpuColorSpace::Srgb
                && alpha == GpuAlphaMode::Straight
                && (1..=p.max_slots).contains(&max_slots)
                && (4..=p.max_pool_bytes).contains(&max_pool_bytes);
            if valid {
                *state = GpuLaneState::Active(Box::new(ActiveLane {
                    caps,
                    epoch,
                    transport,
                    luid: p.luid,
                    device: p.device,
                    nonce: p.nonce,
                    max_slots,
                    max_pool_bytes,
                    slots: FxHashMap::default(),
                    watermarks: FxHashMap::default(),
                }));
                Vec::new()
            } else {
                let reason = "engine accepted mismatched GPU lane parameters".to_owned();
                *state = GpuLaneState::FallbackBytes(Box::new(FallbackLane {
                    reason: reason.clone(),
                    caps: Some(caps),
                    failed_device: Some((p.luid, p.device)),
                }));
                vec![
                    GpuLaneEffect::SendDisable { epoch, reason },
                    GpuLaneEffect::InvalidatePending,
                ]
            }
        }
        GpuLaneEvent::EngineStatus(GpuLaneStatus::FallbackBytes { epoch, reason }) => {
            let Some(failed) = failed_target_for_epoch(state, epoch) else {
                return Vec::new();
            };
            let caps = state.caps().cloned();
            *state = GpuLaneState::FallbackBytes(Box::new(FallbackLane {
                reason,
                caps,
                failed_device: Some(failed),
            }));
            vec![GpuLaneEffect::InvalidatePending]
        }
        GpuLaneEvent::RegisterSlot(slot) => {
            let GpuLaneState::Active(act) = state else {
                return Vec::new();
            };
            let ActiveLane {
                epoch,
                transport,
                nonce,
                max_slots,
                max_pool_bytes,
                slots,
                watermarks,
                ..
            } = &mut **act;
            if slot.epoch != *epoch {
                return Vec::new();
            }
            match validate_slot_registration(
                &slot,
                *epoch,
                *transport,
                nonce,
                *max_slots,
                *max_pool_bytes,
                slots,
                watermarks,
            ) {
                Ok(entry) => {
                    watermarks.entry(slot.slot_id).or_default().last_generation = slot.generation;
                    slots.insert(slot.slot_id, entry);
                    Vec::new()
                }
                Err(reason) => {
                    let bad_epoch = *epoch;
                    let warning = format!(
                        "office: rejected GPU slot registration ({reason}); falling back to RGBA8 bytes"
                    );
                    *state = GpuLaneState::hard_fallback(reason.clone());
                    vec![
                        GpuLaneEffect::LogWarning(warning),
                        GpuLaneEffect::SendDisable { epoch: bad_epoch, reason },
                        GpuLaneEffect::InvalidatePending,
                    ]
                }
            }
        }
        GpuLaneEvent::RetireSlot { epoch, slot_id, generation } => {
            if let GpuLaneState::Active(act) = state
                && act.epoch == epoch
            {
                let removed = act.slots.get(&slot_id).is_some_and(|s| s.generation == generation)
                    && act.slots.remove(&slot_id).is_some();
                if removed
                    || (act.transport == GpuTransportKind::MacosIoSurfaceMach
                        && slot_id < act.max_slots
                        && generation > 0)
                {
                    return vec![GpuLaneEffect::RetireSurfaceSlot { epoch, slot_id, generation }];
                }
            }
            Vec::new()
        }
        #[cfg(target_os = "macos")]
        GpuLaneEvent::NegotiationFailed { epoch, reason } => {
            if matches!(&*state, GpuLaneState::Negotiating(n) if n.pending.as_ref().is_some_and(|p| p.epoch == epoch)) {
                let warning = format!(
                    "office: could not start macOS Mach IOSurface receiver ({reason}); using RGBA8 bytes"
                );
                *state = GpuLaneState::hard_fallback(reason);
                vec![GpuLaneEffect::LogWarning(warning), GpuLaneEffect::InvalidatePending]
            } else {
                Vec::new()
            }
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        GpuLaneEvent::ImportFailed { epoch, reason } => {
            if let GpuLaneState::Active(act) = &*state
                && act.epoch == epoch
            {
                let failed = (act.luid, act.device);
                let caps = state.caps().cloned();
                let warning = format!(
                    "office: GPU frame import failed ({reason}); falling back to RGBA8 bytes"
                );
                *state = GpuLaneState::FallbackBytes(Box::new(FallbackLane {
                    reason: reason.clone(),
                    caps,
                    failed_device: Some(failed),
                }));
                vec![
                    GpuLaneEffect::LogWarning(warning),
                    GpuLaneEffect::SendDisable { epoch, reason },
                    GpuLaneEffect::InvalidatePending,
                ]
            } else {
                Vec::new()
            }
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        GpuLaneEvent::DisableForCpuConsumer => {
            if matches!(state, GpuLaneState::FallbackBytes(_))
                || matches!(state, GpuLaneState::Negotiating(n) if n.pending.is_none())
            {
                return Vec::new();
            }
            let caps = state.caps().cloned();
            disable_active_or_pending(
                state,
                "CPU Office consumer requires RGBA8 bytes".to_owned(),
                caps,
                None,
            )
        }
        GpuLaneEvent::EngineStopped => {
            *state = GpuLaneState::hard_fallback("office engine stopped");
            vec![GpuLaneEffect::InvalidatePending]
        }
    }
}

pub(crate) fn select_transport(caps: &GpuLaneCapabilities) -> Option<(GpuTransportKind, u32)> {
    #[cfg(target_os = "windows")]
    if caps.supports_windows_d3d12() {
        return Some((GpuTransportKind::WindowsD3d12SharedFence, caps.max_slots.min(MAX_GPU_POOL_SLOTS)));
    }
    #[cfg(target_os = "macos")]
    if caps.supports_macos_iosurface() {
        return Some((GpuTransportKind::MacosIoSurfaceMach, caps.max_slots.min(MACOS_GPU_POOL_SLOTS)));
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = caps;
    None
}

fn build_offer(
    caps: &GpuLaneCapabilities,
    transport: GpuTransportKind,
    max_slots: u32,
    epoch: u64,
    luid: AdapterLuid,
    device: Option<DeviceKey>,
    nonce: String,
) -> (PendingOffer, GpuLaneOffer) {
    let max_pool_bytes = caps.max_pool_bytes.min(MAX_GPU_POOL_BYTES);
    let pending = PendingOffer {
        epoch,
        transport,
        luid,
        device,
        nonce: nonce.clone(),
        max_slots,
        max_pool_bytes,
    };
    let offer = GpuLaneOffer {
        epoch,
        version: GPU_LANE_VERSION,
        transport,
        adapter_luid: luid,
        format: GpuPixelFormat::Bgra8Unorm,
        color_space: GpuColorSpace::Srgb,
        alpha: GpuAlphaMode::Straight,
        session_nonce: nonce,
        max_slots,
        max_pool_bytes,
    };
    (pending, offer)
}

fn failed_target_for_epoch(
    state: &GpuLaneState,
    epoch: u64,
) -> Option<(AdapterLuid, Option<DeviceKey>)> {
    match state {
        GpuLaneState::Negotiating(n) => n
            .pending
            .as_ref()
            .filter(|p| p.epoch == epoch)
            .map(|p| (p.luid, p.device)),
        GpuLaneState::Active(a) if a.epoch == epoch => Some((a.luid, a.device)),
        _ => None,
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn active_or_pending_epoch(state: &GpuLaneState) -> Option<u64> {
    match state {
        GpuLaneState::Active(a) => Some(a.epoch),
        GpuLaneState::Negotiating(n) => n.pending.as_ref().map(|p| p.epoch),
        _ => None,
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn disable_active_or_pending(
    state: &mut GpuLaneState,
    reason: String,
    caps: Option<GpuLaneCapabilities>,
    failed_device: Option<(AdapterLuid, Option<DeviceKey>)>,
) -> Vec<GpuLaneEffect> {
    let old_epoch = active_or_pending_epoch(state);
    *state = GpuLaneState::FallbackBytes(Box::new(FallbackLane {
        reason: reason.clone(),
        caps,
        failed_device,
    }));
    let mut effects = Vec::new();
    if let Some(epoch) = old_epoch {
        effects.push(GpuLaneEffect::SendDisable { epoch, reason });
    }
    effects.push(GpuLaneEffect::InvalidatePending);
    effects
}

#[allow(clippy::too_many_arguments)]
fn validate_slot_registration(
    slot: &GpuPoolSlot,
    epoch: u64,
    transport: GpuTransportKind,
    nonce: &str,
    max_slots: u32,
    max_pool_bytes: u64,
    slots: &FxHashMap<u32, RegisteredSlot>,
    watermarks: &FxHashMap<u32, SlotWatermark>,
) -> Result<RegisteredSlot, String> {
    if slot.slot_id >= max_slots {
        return Err(format!("slot_id {} exceeds max_slots {max_slots}", slot.slot_id));
    }
    if slot.generation == 0 {
        return Err("slot generation must be non-zero".to_owned());
    }
    if let Some(wm) = watermarks.get(&slot.slot_id)
        && slot.generation <= wm.last_generation
    {
        return Err(format!(
            "slot {} generation {} is not strictly newer than {}",
            slot.slot_id, slot.generation, wm.last_generation
        ));
    }
    if slot.format != GpuPixelFormat::Bgra8Unorm {
        return Err("slot pixel format must be bgra8_unorm".to_owned());
    }
    if slot.color_space != GpuColorSpace::Srgb {
        return Err("slot color space must be srgb".to_owned());
    }
    if slot.alpha != GpuAlphaMode::Straight {
        return Err("slot alpha mode must be straight".to_owned());
    }
    let byte_size = frame_byte_size(slot.width, slot.height)
        .ok_or_else(|| format!("invalid slot dimensions {}x{}", slot.width, slot.height))?;
    match transport {
        GpuTransportKind::WindowsD3d12SharedFence => {
            let expected_tex = texture_handle_name(nonce, epoch, slot.slot_id, slot.generation);
            if slot.texture_name != expected_tex || !is_valid_handle_name(&slot.texture_name, nonce) {
                return Err("slot texture handle name failed session-prefix validation".to_owned());
            }
            let expected_fence = fence_handle_name(nonce, epoch, slot.slot_id);
            if slot.release_fence_name != expected_fence || !is_valid_handle_name(&slot.release_fence_name, nonce) {
                return Err("slot release fence handle name failed session-prefix validation".to_owned());
            }
        }
        GpuTransportKind::MacosIoSurfaceMach => {
            // macOS transfers owned Mach port rights strictly out-of-band over the session
            // bootstrap service; never carry raw port names or global IOSurface IDs in JSON.
            if !slot.texture_name.is_empty() || !slot.release_fence_name.is_empty() {
                return Err("macOS IOSurface slot registration must leave handle names empty".to_owned());
            }
        }
    }
    let other_bytes: u64 = slots
        .iter()
        .filter(|&(&id, _)| id != slot.slot_id)
        .map(|(_, s)| s.byte_size)
        .fold(0u64, u64::saturating_add);
    if other_bytes.saturating_add(byte_size) > max_pool_bytes {
        return Err(format!(
            "slot pool bytes {} exceed cap {max_pool_bytes}",
            other_bytes.saturating_add(byte_size)
        ));
    }
    Ok(RegisteredSlot {
        generation: slot.generation,
        width: slot.width,
        height: slot.height,
        byte_size,
        texture_name: slot.texture_name.clone(),
        release_fence_name: slot.release_fence_name.clone(),
        in_flight: false,
    })
}
