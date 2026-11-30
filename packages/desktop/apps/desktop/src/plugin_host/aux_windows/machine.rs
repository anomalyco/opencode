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

/// Explicit lifecycle phase for one plugin-contributed auxiliary window.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum AuxWindowPhase {
    /// Window is not open.
    #[default]
    Closed,
    /// OS window creation has been requested and is waiting for `on_created`.
    Opening {
        mailbox_key: u64,
        title: String,
        always_on_top: bool,
        click_through: bool,
        x: Option<f64>,
        y: Option<f64>,
        width: f32,
        height: f32,
    },
    /// Auxiliary window is live.
    Open {
        mailbox_key: u64,
        title: String,
        always_on_top: bool,
        click_through: bool,
        focused: bool,
        width: f32,
        height: f32,
    },
    /// Close requested; waiting for OS `on_close` teardown before spawning any queued `reopen`.
    Closing {
        mailbox_key: u64,
        reopen: Option<OpenRequest>,
    },
}

impl AuxWindowPhase {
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
        match self {
            Self::Opening { title, .. } | Self::Open { title, .. } => Some(title.as_str()),
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub fn size(&self) -> Option<(f32, f32)> {
        match self {
            Self::Opening { width, height, .. } | Self::Open { width, height, .. } => Some((*width, *height)),
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub fn version_hash(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        match self {
            Self::Closed => 0u8.hash(&mut h),
            Self::Opening { mailbox_key, title, always_on_top, click_through, width, height, .. } => {
                (1u8, *mailbox_key, title, *always_on_top, *click_through, width.to_bits(), height.to_bits()).hash(&mut h);
            }
            Self::Open { mailbox_key, title, always_on_top, click_through, focused, width, height } => {
                (2u8, *mailbox_key, title, *always_on_top, *click_through, *focused, width.to_bits(), height.to_bits()).hash(&mut h);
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
    SpawnWindow {
        mailbox_key: u64,
        req: OpenRequest,
    },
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
                *phase = AuxWindowPhase::Opening {
                    mailbox_key,
                    title: req.title.clone(),
                    always_on_top: req.always_on_top,
                    click_through: req.click_through,
                    x: req.x,
                    y: req.y,
                    width: req.width,
                    height: req.height,
                };
                effects.push(AuxWindowEffect::SpawnWindow { mailbox_key, req });
                effects.push(AuxWindowEffect::EmitChanged);
            }
            AuxWindowPhase::Closing { reopen, .. } => {
                // Defer spawning the replacement OS window until the closing generation finishes.
                *reopen = Some(req);
            }
            AuxWindowPhase::Opening { title, always_on_top, click_through, x, y, width, height, .. } => {
                let mut moved = false;
                if *title != req.title {
                    *title = req.title.clone();
                    effects.push(AuxWindowEffect::ApplyTitle(req.title));
                    moved = true;
                }
                if *always_on_top != req.always_on_top {
                    *always_on_top = req.always_on_top;
                    effects.push(AuxWindowEffect::ApplyAlwaysOnTop(req.always_on_top));
                    moved = true;
                }
                if *click_through != req.click_through {
                    *click_through = req.click_through;
                    effects.push(AuxWindowEffect::ApplyClickThrough(req.click_through));
                    moved = true;
                }
                if let (Some(nx), Some(ny)) = (req.x, req.y) {
                    *x = Some(nx);
                    *y = Some(ny);
                    effects.push(AuxWindowEffect::ApplyPosition(nx, ny));
                }
                if (*width - req.width).abs() > 0.5 || (*height - req.height).abs() > 0.5 {
                    *width = req.width;
                    *height = req.height;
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
            AuxWindowPhase::Open { title, always_on_top, click_through, width, height, .. } => {
                let mut moved = false;
                if *title != req.title {
                    *title = req.title.clone();
                    effects.push(AuxWindowEffect::ApplyTitle(req.title));
                    moved = true;
                }
                if *always_on_top != req.always_on_top {
                    *always_on_top = req.always_on_top;
                    effects.push(AuxWindowEffect::ApplyAlwaysOnTop(req.always_on_top));
                    moved = true;
                }
                if *click_through != req.click_through {
                    *click_through = req.click_through;
                    effects.push(AuxWindowEffect::ApplyClickThrough(req.click_through));
                    moved = true;
                }
                if let (Some(nx), Some(ny)) = (req.x, req.y) {
                    effects.push(AuxWindowEffect::ApplyPosition(nx, ny));
                }
                if (*width - req.width).abs() > 0.5 || (*height - req.height).abs() > 0.5 {
                    *width = req.width;
                    *height = req.height;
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
        },
        AuxWindowEvent::Created { mailbox_key } => {
            if let AuxWindowPhase::Opening { mailbox_key: cur, title, always_on_top, click_through, width, height, .. } = phase
                && *cur == mailbox_key
            {
                *phase = AuxWindowPhase::Open {
                    mailbox_key,
                    title: title.clone(),
                    always_on_top: *always_on_top,
                    click_through: *click_through,
                    focused: false,
                    width: *width,
                    height: *height,
                };
                effects.push(AuxWindowEffect::EmitChanged);
            }
        }
        AuxWindowEvent::FocusChanged { mailbox_key, focused } => match phase {
            AuxWindowPhase::Opening { mailbox_key: cur, title, always_on_top, click_through, width, height, .. }
                if *cur == mailbox_key =>
            {
                *phase = AuxWindowPhase::Open {
                    mailbox_key,
                    title: title.clone(),
                    always_on_top: *always_on_top,
                    click_through: *click_through,
                    focused,
                    width: *width,
                    height: *height,
                };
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
            AuxWindowPhase::Opening { mailbox_key: cur, width: w, height: h, .. }
            | AuxWindowPhase::Open { mailbox_key: cur, width: w, height: h, .. }
                if *cur == mailbox_key =>
            {
                if (*w - width).abs() > 0.5 || (*h - height).abs() > 0.5 {
                    *w = width;
                    *h = height;
                    effects.push(AuxWindowEffect::EmitChanged);
                }
            }
            _ => {}
        },
        AuxWindowEvent::SetTitle(title) => match phase {
            AuxWindowPhase::Opening { title: cur, .. } | AuxWindowPhase::Open { title: cur, .. } => {
                if *cur != title {
                    *cur = title.clone();
                    effects.push(AuxWindowEffect::ApplyTitle(title));
                    effects.push(AuxWindowEffect::EmitChanged);
                }
            }
            AuxWindowPhase::Closing { reopen: Some(req), .. } => {
                req.title = title;
            }
            AuxWindowPhase::Closed | AuxWindowPhase::Closing { reopen: None, .. } => {}
        },
        AuxWindowEvent::SetAlwaysOnTop(always_on_top) => match phase {
            AuxWindowPhase::Opening { always_on_top: cur, .. }
            | AuxWindowPhase::Open { always_on_top: cur, .. } => {
                if *cur != always_on_top {
                    *cur = always_on_top;
                    effects.push(AuxWindowEffect::ApplyAlwaysOnTop(always_on_top));
                    effects.push(AuxWindowEffect::EmitChanged);
                }
            }
            AuxWindowPhase::Closing { reopen: Some(req), .. } => {
                req.always_on_top = always_on_top;
            }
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
            AuxWindowPhase::Closing { reopen, .. } => {
                *reopen = None;
            }
            AuxWindowPhase::Closed => {}
        },
        AuxWindowEvent::Closed { mailbox_key } => match phase {
            AuxWindowPhase::Opening { mailbox_key: cur, .. }
            | AuxWindowPhase::Open { mailbox_key: cur, .. }
                if *cur == mailbox_key =>
            {
                *phase = AuxWindowPhase::Closed;
                effects.push(AuxWindowEffect::FireOnClose { mailbox_key });
                effects.push(AuxWindowEffect::EmitChanged);
            }
            AuxWindowPhase::Closing { mailbox_key: cur, reopen } if *cur == mailbox_key => {
                let next_req = reopen.take();
                if let Some(req) = next_req {
                    let new_key = alloc_mailbox_key();
                    *phase = AuxWindowPhase::Opening {
                        mailbox_key: new_key,
                        title: req.title.clone(),
                        always_on_top: req.always_on_top,
                        click_through: req.click_through,
                        x: req.x,
                        y: req.y,
                        width: req.width,
                        height: req.height,
                    };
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
