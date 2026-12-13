//! Explicit state machine for plugin-contributed floating / auxiliary Rune windows
//! (`ctx:AddWindow` + `Windows` service).

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MAILBOX_KEY: AtomicU64 = AtomicU64::new(1);

/// Allocates a process-wide unique mailbox / generation key (never reused across reopens or
/// across different parent windows).
pub fn alloc_mailbox_key() -> u64 {
    NEXT_MAILBOX_KEY.fetch_add(1, Ordering::Relaxed)
}

/// Requested open parameters queued when `Open` arrives while a previous OS window is closing.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenRequest {
    pub title: String,
    pub always_on_top: bool,
    pub click_through: bool,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: f32,
    pub height: f32,
}

/// Mutable window attributes shared across `Opening` and `Open` phases.
#[derive(Clone, Debug, PartialEq)]
pub struct AuxWindowAttrs {
    pub title: String,
    pub always_on_top: bool,
    pub click_through: bool,
    pub width: f32,
    pub height: f32,
}

impl AuxWindowAttrs {
    fn from_request(req: &OpenRequest) -> Self {
        Self {
            title: req.title.clone(),
            always_on_top: req.always_on_top,
            click_through: req.click_through,
            width: req.width,
            height: req.height,
        }
    }

    fn apply_update(
        &mut self,
        req: OpenRequest,
        pos: Option<(&mut Option<f64>, &mut Option<f64>)>,
        effects: &mut Vec<AuxWindowEffect>,
    ) {
        let mut moved = false;
        if self.title != req.title {
            self.title.clone_from(&req.title);
            effects.push(AuxWindowEffect::ApplyTitle(req.title));
            moved = true;
        }
        if self.always_on_top != req.always_on_top {
            self.always_on_top = req.always_on_top;
            effects.push(AuxWindowEffect::ApplyAlwaysOnTop(req.always_on_top));
            moved = true;
        }
        if self.click_through != req.click_through {
            self.click_through = req.click_through;
            effects.push(AuxWindowEffect::ApplyClickThrough(req.click_through));
            moved = true;
        }
        if let (Some(nx), Some(ny)) = (req.x, req.y) {
            if let Some((x, y)) = pos {
                *x = Some(nx);
                *y = Some(ny);
            }
            effects.push(AuxWindowEffect::ApplyPosition(nx, ny));
        }
        if (self.width - req.width).abs() > 0.5 || (self.height - req.height).abs() > 0.5 {
            self.width = req.width;
            self.height = req.height;
            effects.push(AuxWindowEffect::ApplySize(req.width, req.height));
            moved = true;
        }
        if !req.click_through {
            effects.push(AuxWindowEffect::ApplyFocus);
        }
        if moved {
            effects.push(AuxWindowEffect::EmitChanged);
        }
    }

    fn hash_into(&self, h: &mut impl Hasher) {
        (&self.title, self.always_on_top, self.click_through, self.width.to_bits(), self.height.to_bits()).hash(h);
    }
}

/// Explicit lifecycle phase for one plugin-contributed auxiliary window.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum AuxWindowPhase {
    /// Window is not open.
    #[default]
    Closed,
    /// OS window creation has been requested and is waiting for `on_created`.
    Opening { mailbox_key: u64, attrs: AuxWindowAttrs, x: Option<f64>, y: Option<f64> },
    /// Auxiliary window is live.
    Open { mailbox_key: u64, attrs: AuxWindowAttrs, focused: bool },
    /// Close requested; waiting for OS `on_close` teardown before spawning any queued `reopen`.
    Closing { mailbox_key: u64, reopen: Option<OpenRequest> },
}

impl AuxWindowPhase {
    fn opening(mailbox_key: u64, req: &OpenRequest) -> Self {
        Self::Opening { mailbox_key, attrs: AuxWindowAttrs::from_request(req), x: req.x, y: req.y }
    }

    fn attrs(&self) -> Option<&AuxWindowAttrs> {
        match self {
            Self::Opening { attrs, .. } | Self::Open { attrs, .. } => Some(attrs),
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Open { .. })
    }

    pub fn is_focused(&self) -> bool {
        matches!(self, Self::Open { focused: true, .. })
    }

    pub fn mailbox_key(&self) -> Option<u64> {
        match self {
            Self::Opening { mailbox_key, .. }
            | Self::Open { mailbox_key, .. }
            | Self::Closing { mailbox_key, .. } => Some(*mailbox_key),
            Self::Closed => None,
        }
    }

    pub fn title(&self) -> Option<&str> {
        self.attrs().map(|a| a.title.as_str())
    }

    pub fn size(&self) -> Option<(f32, f32)> {
        self.attrs().map(|a| (a.width, a.height))
    }

    pub fn version_hash(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        match self {
            Self::Closed => 0u8.hash(&mut h),
            Self::Opening { mailbox_key, attrs, .. } => {
                (1u8, *mailbox_key).hash(&mut h);
                attrs.hash_into(&mut h);
            }
            Self::Open { mailbox_key, attrs, focused } => {
                (2u8, *mailbox_key, *focused).hash(&mut h);
                attrs.hash_into(&mut h);
            }
            Self::Closing { mailbox_key, reopen } => {
                (3u8, *mailbox_key, reopen.is_some()).hash(&mut h);
            }
        }
        h.finish()
    }
}

/// Events driving [`step`]. Async OS callbacks carry `mailbox_key` so stale generations are
/// safely ignored.
#[derive(Clone, Debug)]
pub enum AuxWindowEvent {
    Open(OpenRequest),
    Created { mailbox_key: u64 },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    FocusChanged { mailbox_key: u64, focused: bool },
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Resized { mailbox_key: u64, width: f32, height: f32 },
    SetTitle(String),
    SetAlwaysOnTop(bool),
    RequestFocus,
    RequestClose,
    Closed { mailbox_key: u64 },
}

/// Side effects returned by [`step`] for the host to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum AuxWindowEffect {
    SpawnWindow { mailbox_key: u64, req: OpenRequest },
    ApplyTitle(String),
    ApplyAlwaysOnTop(bool),
    ApplyClickThrough(bool),
    ApplyPosition(f64, f64),
    ApplySize(f32, f32),
    ApplyFocus,
    CloseOsWindow { mailbox_key: u64 },
    FireOnClose { mailbox_key: u64 },
    EmitChanged,
}

/// Pure transition function for [`AuxWindowPhase`].
pub fn step(phase: &mut AuxWindowPhase, event: AuxWindowEvent) -> Vec<AuxWindowEffect> {
    let mut effects = Vec::new();
    match event {
        AuxWindowEvent::Open(req) => match phase {
            AuxWindowPhase::Closed => {
                let mailbox_key = alloc_mailbox_key();
                *phase = AuxWindowPhase::opening(mailbox_key, &req);
                effects.push(AuxWindowEffect::SpawnWindow { mailbox_key, req });
                effects.push(AuxWindowEffect::EmitChanged);
            }
            AuxWindowPhase::Closing { reopen, .. } => {
                // Defer spawning the replacement OS window until the closing generation finishes.
                *reopen = Some(req);
            }
            AuxWindowPhase::Opening { attrs, x, y, .. } => attrs.apply_update(req, Some((x, y)), &mut effects),
            AuxWindowPhase::Open { attrs, .. } => attrs.apply_update(req, None, &mut effects),
        },
        AuxWindowEvent::Created { mailbox_key } => {
            if let AuxWindowPhase::Opening { mailbox_key: cur, attrs, .. } = phase
                && *cur == mailbox_key
            {
                let attrs = attrs.clone();
                *phase = AuxWindowPhase::Open { mailbox_key, attrs, focused: false };
                effects.push(AuxWindowEffect::EmitChanged);
            }
        }
        AuxWindowEvent::FocusChanged { mailbox_key, focused } => match phase {
            AuxWindowPhase::Opening { mailbox_key: cur, attrs, .. } if *cur == mailbox_key => {
                let attrs = attrs.clone();
                *phase = AuxWindowPhase::Open { mailbox_key, attrs, focused };
                effects.push(AuxWindowEffect::EmitChanged);
            }
            AuxWindowPhase::Open { mailbox_key: cur, focused: cur_focus, .. }
                if *cur == mailbox_key && *cur_focus != focused =>
            {
                *cur_focus = focused;
                effects.push(AuxWindowEffect::EmitChanged);
            }
            _ => {}
        },
        AuxWindowEvent::Resized { mailbox_key, width, height } => match phase {
            AuxWindowPhase::Opening { mailbox_key: cur, attrs, .. }
            | AuxWindowPhase::Open { mailbox_key: cur, attrs, .. }
                if *cur == mailbox_key =>
            {
                if (attrs.width - width).abs() > 0.5 || (attrs.height - height).abs() > 0.5 {
                    attrs.width = width;
                    attrs.height = height;
                    effects.push(AuxWindowEffect::EmitChanged);
                }
            }
            _ => {}
        },
        AuxWindowEvent::SetTitle(title) => match phase {
            AuxWindowPhase::Opening { attrs, .. } | AuxWindowPhase::Open { attrs, .. } => {
                if attrs.title != title {
                    attrs.title.clone_from(&title);
                    effects.push(AuxWindowEffect::ApplyTitle(title));
                    effects.push(AuxWindowEffect::EmitChanged);
                }
            }
            AuxWindowPhase::Closing { reopen: Some(req), .. } => req.title = title,
            AuxWindowPhase::Closed | AuxWindowPhase::Closing { reopen: None, .. } => {}
        },
        AuxWindowEvent::SetAlwaysOnTop(always_on_top) => match phase {
            AuxWindowPhase::Opening { attrs, .. } | AuxWindowPhase::Open { attrs, .. } => {
                if attrs.always_on_top != always_on_top {
                    attrs.always_on_top = always_on_top;
                    effects.push(AuxWindowEffect::ApplyAlwaysOnTop(always_on_top));
                    effects.push(AuxWindowEffect::EmitChanged);
                }
            }
            AuxWindowPhase::Closing { reopen: Some(req), .. } => req.always_on_top = always_on_top,
            AuxWindowPhase::Closed | AuxWindowPhase::Closing { reopen: None, .. } => {}
        },
        AuxWindowEvent::RequestFocus => {
            if phase.is_open() {
                effects.push(AuxWindowEffect::ApplyFocus);
            }
        }
        AuxWindowEvent::RequestClose => match phase {
            AuxWindowPhase::Opening { mailbox_key, .. } | AuxWindowPhase::Open { mailbox_key, .. } => {
                let key = *mailbox_key;
                *phase = AuxWindowPhase::Closing { mailbox_key: key, reopen: None };
                effects.push(AuxWindowEffect::CloseOsWindow { mailbox_key: key });
                effects.push(AuxWindowEffect::EmitChanged);
            }
            AuxWindowPhase::Closing { reopen, .. } => *reopen = None,
            AuxWindowPhase::Closed => {}
        },
        AuxWindowEvent::Closed { mailbox_key } => match phase {
            AuxWindowPhase::Opening { mailbox_key: cur, .. } | AuxWindowPhase::Open { mailbox_key: cur, .. }
                if *cur == mailbox_key =>
            {
                *phase = AuxWindowPhase::Closed;
                effects.push(AuxWindowEffect::FireOnClose { mailbox_key });
                effects.push(AuxWindowEffect::EmitChanged);
            }
            AuxWindowPhase::Closing { mailbox_key: cur, reopen } if *cur == mailbox_key => {
                if let Some(req) = reopen.take() {
                    let new_key = alloc_mailbox_key();
                    *phase = AuxWindowPhase::opening(new_key, &req);
                    effects.push(AuxWindowEffect::SpawnWindow { mailbox_key: new_key, req });
                } else {
                    *phase = AuxWindowPhase::Closed;
                }
                effects.push(AuxWindowEffect::FireOnClose { mailbox_key });
                effects.push(AuxWindowEffect::EmitChanged);
            }
            _ => {}
        },
    }
    effects
}
