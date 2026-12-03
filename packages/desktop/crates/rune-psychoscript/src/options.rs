//! [`ScriptOptions`]: host configuration for running a PsychoScript plugin VM.

use std::any::Any;
use std::rc::Rc;
use std::time::Duration;

use crate::bridge::{HostCtx, Val};
use rune::{Shadow, TextStyle, Tx};

use crate::error::JsResult;
use crate::script::LogLevel;
use crate::ui::host::HostNode;
use crate::ui::{Palette, default_palette};
use crate::vm::Host;

pub(crate) type LogFn = dyn Fn(LogLevel, &str);
pub(crate) type SetupFn = dyn Fn(&mut Host<'_>) -> JsResult<()>;
pub(crate) type StartFn = dyn Fn(&mut HostCtx<'_>, Val, u64) -> JsResult<()>;
pub(crate) type AroundFn = dyn Fn(&mut dyn Any, Option<&mut Tx>, &mut dyn FnMut(Option<&mut Tx>));
pub(crate) type AroundReadFn = dyn Fn(&dyn Any, &mut dyn FnMut());

/// Maps an elevation name (`raised`, `floating`, `overlay`) to its shadows for light or dark mode.
pub type Shadows = Rc<dyn Fn(&str, bool) -> Option<Vec<Shadow>>>;

/// Host configuration for a [`Script`](crate::Script).
#[derive(Clone)]
pub struct ScriptOptions {
    pub(crate) palette: Palette,
    pub(crate) shadows: Option<Shadows>,
    pub(crate) setup: Option<Rc<SetupFn>>,
    pub(crate) start: Option<Rc<StartFn>>,
    pub(crate) around: Option<Rc<AroundFn>>,
    pub(crate) around_read: Option<Rc<AroundReadFn>>,
    pub(crate) nodes: Vec<HostNode>,
    pub(crate) time_limit: Duration,
    pub(crate) memory_limit: usize,
    pub(crate) on_log: Option<Rc<LogFn>>,
    pub(crate) text: TextStyle,
    pub(crate) weights: [f32; 4],
}

impl Default for ScriptOptions {
    fn default() -> Self {
        ScriptOptions {
            palette: default_palette(),
            shadows: None,
            setup: None,
            start: None,
            around: None,
            around_read: None,
            nodes: Vec::new(),
            time_limit: Duration::from_millis(250),
            memory_limit: 64 << 20,
            on_log: None,
            text: TextStyle::new(13.0, 400.0),
            weights: [400.0, 500.0, 600.0, 700.0],
        }
    }
}

impl ScriptOptions {
    pub fn new() -> Self {
        ScriptOptions::default()
    }

    pub fn palette(mut self, palette: Palette) -> Self {
        self.palette = palette;
        self
    }

    pub fn shadows(mut self, shadows: Shadows) -> Self {
        self.shadows = Some(shadows);
        self
    }

    /// Binds host modules, globals, signals, and async Promise functions into each new VM.
    pub fn setup(mut self, setup: impl Fn(&mut Host<'_>) -> JsResult<()> + 'static) -> Self {
        self.setup = Some(Rc::new(setup));
        self
    }

    /// Runs once a new VM's entry module returns, receiving `(ctx, module_val, vm_id)`.
    pub fn start(mut self, start: impl Fn(&mut HostCtx<'_>, Val, u64) -> JsResult<()> + 'static) -> Self {
        self.start = Some(Rc::new(start));
        self
    }

    /// Wraps UI entries (`onPress`, `onHover`, `onVisibleRows`, error-card Reload).
    pub fn around(
        mut self,
        around: impl Fn(&mut dyn Any, Option<&mut Tx>, &mut dyn FnMut(Option<&mut Tx>)) + 'static,
    ) -> Self {
        self.around = Some(Rc::new(around));
        self
    }

    /// Wraps read-only UI entries (`virtualList` `renderRow` and `rowKey`).
    pub fn around_read(mut self, around: impl Fn(&dyn Any, &mut dyn FnMut()) + 'static) -> Self {
        self.around_read = Some(Rc::new(around));
        self
    }

    /// Registers a custom `ui.<name>` host node.
    pub fn node(mut self, node: HostNode) -> Self {
        self.nodes.push(node);
        self
    }

    /// Base text style and weights `[regular, medium, semibold, bold]`.
    pub fn text(mut self, base: TextStyle, weights: [f32; 4]) -> Self {
        self.text = base;
        self.weights = weights;
        self
    }

    /// Per-entry CPU-time watchdog slice budget (default 250 ms).
    pub fn time_limit(mut self, limit: Duration) -> Self {
        self.time_limit = limit;
        self
    }

    /// Reachable heap memory limit in bytes (default 64 MiB).
    pub fn memory_limit(mut self, bytes: usize) -> Self {
        self.memory_limit = bytes;
        self
    }

    /// Receives `console.{log,warn,error}` and script error lines as they occur.
    pub fn on_log(mut self, f: impl Fn(LogLevel, &str) + 'static) -> Self {
        self.on_log = Some(Rc::new(f));
        self
    }
}
