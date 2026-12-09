//! Typed PsychoScript host service traits, static key tables, and registrars.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    EncodeVal, Encoded, TypedCompleter, arg_enum, arg_opt_enum, arg_opt_record, arg_opt_val,
    check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_f64, arg_opt_i64,
    arg_opt_str, arg_str, arg_str_vec, async_method, method,
};

/// Typed host bindings for the `Popover` service.
pub mod popover {
    use super::*;

    pub const SERVICE: &str = "Popover";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_OPEN: Key = Key::new("Open");
    pub const KEY_TOGGLE: Key = Key::new("Toggle");
    pub const KEY_CLOSE: Key = Key::new("Close");
    pub const KEY_IS_OPEN: Key = Key::new("IsOpen");

    /// Typed host implementation trait for `Popover`.
    pub trait Service: 'static {
        /// Opens a popover beside an element, closing any other of this plugin's.
        fn open(&self, ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()>;
        /// Opens it, or closes it when it is open.
        fn toggle(&self, ctx: &mut HostCtx<'_>, spec: spec::PopoverOpenSpec) -> JsResult<()>;
        /// Closes this plugin's open popover.
        fn close(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
        /// Whether a popover is open.
        fn is_open(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    }

    /// Registers all `Popover` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
            let p0 = arg_decode::<spec::PopoverOpenSpec>(ctx, args, 0, "PopoverOpenSpec")?;
            Ok(svc_0.open(ctx, p0)?.encode_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        method(ctx, obj, KEY_TOGGLE.as_str(), move |ctx, args| {
            let p0 = arg_decode::<spec::PopoverOpenSpec>(ctx, args, 0, "PopoverOpenSpec")?;
            Ok(svc_1.toggle(ctx, p0)?.encode_val(ctx))
        });
        let svc_2 = Rc::clone(&svc);
        method(ctx, obj, KEY_CLOSE.as_str(), move |ctx, _args| {
            Ok(svc_2.close(ctx)?.encode_val(ctx))
        });
        method(ctx, obj, KEY_IS_OPEN.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc.is_open(ctx, p0)?.encode_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `Links` service.
pub mod links {
    use super::*;

    pub const SERVICE: &str = "Links";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_OPEN: Key = Key::new("Open");
    pub const KEY_EXISTS: Key = Key::new("Exists");

    /// Typed host implementation trait for `Links`.
    pub trait Service: 'static {
        /// Opens a link with the best handler. False when no handler matches.
        fn open(&self, ctx: &mut HostCtx<'_>, link: spec::Link) -> JsResult<bool>;
        /// Whether a handler matches and says the target exists.
        fn exists(&self, ctx: &mut HostCtx<'_>, link: spec::Link) -> JsResult<bool>;
    }

    /// Registers all `Links` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_OPEN.as_str(), move |ctx, args| {
            let p0 = arg_decode::<spec::Link>(ctx, args, 0, "Link")?;
            Ok(svc_0.open(ctx, p0)?.encode_val(ctx))
        });
        method(ctx, obj, KEY_EXISTS.as_str(), move |ctx, args| {
            let p0 = arg_decode::<spec::Link>(ctx, args, 0, "Link")?;
            Ok(svc.exists(ctx, p0)?.encode_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `Commands` service.
pub mod commands {
    use super::*;

    pub const SERVICE: &str = "Commands";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_RUN: Key = Key::new("Run");
    pub const KEY_KEYBIND: Key = Key::new("Keybind");

    /// Typed host implementation trait for `Commands`.
    pub trait Service: 'static {
        /// Runs a command by id: `<plugin>.<id>` or one of the app's. False when it is unknown or disabled.
        fn run(&self, ctx: &mut HostCtx<'_>, command_id: String, input: Option<String>) -> JsResult<bool>;
        /// A command's effective keybind.
        fn keybind(&self, ctx: &mut HostCtx<'_>, command_id: String) -> JsResult<Option<String>>;
    }

    /// Registers all `Commands` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_RUN.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            let p1 = arg_opt_str(ctx, args, 1)?;
            Ok(svc_0.run(ctx, p0, p1)?.encode_val(ctx))
        });
        method(ctx, obj, KEY_KEYBIND.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc.keybind(ctx, p0)?.encode_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `System` service.
pub mod system {
    use super::*;

    pub const SERVICE: &str = "System";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_COPY_TEXT: Key = Key::new("CopyText");
    pub const KEY_CLIPBOARD_IMAGE_ASYNC: Key = Key::new("ClipboardImageAsync");
    pub const HALVES_CLIPBOARD_IMAGE_ASYNC: &[spec::Half] = &[spec::Half::Window];
    pub const KEY_OPEN_EXTERNAL: Key = Key::new("OpenExternal");
    pub const KEY_REVEAL: Key = Key::new("Reveal");
    pub const KEY_NOW: Key = Key::new("Now");
    pub const KEY_UTC_OFFSET: Key = Key::new("UtcOffset");
    pub const KEY_FREE_PORT: Key = Key::new("FreePort");
    pub const KEY_RANDOM_ID: Key = Key::new("RandomId");
    pub const KEY_OPEN_PATH: Key = Key::new("OpenPath");

    /// Typed host implementation trait for `System`.
    pub trait Service: 'static {
        /// Puts text on the clipboard.
        fn copy_text(&self, ctx: &mut HostCtx<'_>, text: String) -> JsResult<()>;
        /// Reads an image from the system clipboard into this plugin's `Images` store, returning its handle and pixel dimensions, or `null | undefined` when the clipboard has no image. Window half only.
        fn clipboard_image_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Data>) -> JsResult<()>;
        /// Opens a URL in the system's browser.
        fn open_external(&self, ctx: &mut HostCtx<'_>, url: String) -> JsResult<()>;
        /// Shows a path in the system's file manager.
        fn reveal(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<()>;
        /// The wall clock in milliseconds since the Unix epoch.
        fn now(&self, ctx: &mut HostCtx<'_>) -> JsResult<f64>;
        /// The local time zone's offset from UTC in seconds, at that time.
        fn utc_offset(&self, ctx: &mut HostCtx<'_>, ms: f64) -> JsResult<f64>;
        /// A TCP port nothing listens on now on the loopback address, for a server or tunnel a plugin starts. `null | undefined` when the system has none.
        fn free_port(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<f64>>;
        /// A random version 4 UUID from the system's secure source, for passwords and tokens.
        fn random_id(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
        /// Opens a file or folder confined to the active workspace, this plugin's data dir, or this plugin's temp dir using the OS default application.
        fn open_path(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<bool>;
    }

    /// Registers all `System` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_COPY_TEXT.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc_0.copy_text(ctx, p0)?.encode_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        async_method(ctx, obj, KEY_CLIPBOARD_IMAGE_ASYNC.as_str(), move |ctx, _args, done| {
            check_method_half(SERVICE, KEY_CLIPBOARD_IMAGE_ASYNC.as_str(), HALVES, HALVES_CLIPBOARD_IMAGE_ASYNC, half)?;
            svc_1.clipboard_image_async(ctx, TypedCompleter::new(done))
        })?;
        let svc_2 = Rc::clone(&svc);
        method(ctx, obj, KEY_OPEN_EXTERNAL.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc_2.open_external(ctx, p0)?.encode_val(ctx))
        });
        let svc_3 = Rc::clone(&svc);
        method(ctx, obj, KEY_REVEAL.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc_3.reveal(ctx, p0)?.encode_val(ctx))
        });
        let svc_4 = Rc::clone(&svc);
        method(ctx, obj, KEY_NOW.as_str(), move |ctx, _args| {
            Ok(svc_4.now(ctx)?.encode_val(ctx))
        });
        let svc_5 = Rc::clone(&svc);
        method(ctx, obj, KEY_UTC_OFFSET.as_str(), move |ctx, args| {
            let p0 = arg_f64(args, 0)?;
            Ok(svc_5.utc_offset(ctx, p0)?.encode_val(ctx))
        });
        let svc_6 = Rc::clone(&svc);
        method(ctx, obj, KEY_FREE_PORT.as_str(), move |ctx, _args| {
            Ok(svc_6.free_port(ctx)?.encode_val(ctx))
        });
        let svc_7 = Rc::clone(&svc);
        method(ctx, obj, KEY_RANDOM_ID.as_str(), move |ctx, _args| {
            Ok(svc_7.random_id(ctx)?.into_val(ctx))
        });
        method(ctx, obj, KEY_OPEN_PATH.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc.open_path(ctx, p0)?.encode_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `Updater` service.
pub mod updater {
    use super::*;

    pub const SERVICE: &str = "Updater";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
    pub const SIGNALS: &[&str] = &["StateChanged"];
    pub const KEY_STATE: Key = Key::new("State");
    pub const KEY_CHECK_ASYNC: Key = Key::new("CheckAsync");
    pub const KEY_INSTALL_ASYNC: Key = Key::new("InstallAsync");

    /// Typed host implementation trait for `Updater`.
    pub trait Service: 'static {
        /// Where it stands; `null | undefined` when no updater runs in this build. Read in a render, it redraws as it moves.
        fn state(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::UpdaterState>>>;
        /// Checks for a newer version now, joining a check already running, and resolves with the state the check settled on: `up-to-date`, `ready`, `download-required`, `error`, or the work under way.
        fn check_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<spec::UpdaterState>) -> JsResult<()>;
        /// Restarts into the ready version, or opens a required download's page: resolves with `null | undefined` once it handed off (a restart then quits the app on its own), else why it could not.
        fn install_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<Option<String>>) -> JsResult<()>;
    }

    /// Registers all `Updater` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_STATE.as_str(), move |ctx, _args| {
            Ok(svc_0.state(ctx)?.into_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        async_method(ctx, obj, KEY_CHECK_ASYNC.as_str(), move |ctx, _args, done| {
            svc_1.check_async(ctx, TypedCompleter::new(done))
        })?;
        async_method(ctx, obj, KEY_INSTALL_ASYNC.as_str(), move |ctx, _args, done| {
            svc.install_async(ctx, TypedCompleter::new(done))
        })?;
        Ok(())
    }
}

/// Typed host bindings for the `Qr` service.
pub mod qr {
    use super::*;

    pub const SERVICE: &str = "Qr";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_ENCODE: Key = Key::new("Encode");

    /// Typed host implementation trait for `Qr`.
    pub trait Service: 'static {
        /// Encodes text as UTF-8 bytes at low error correction, in the smallest version that fits.
        fn encode(&self, ctx: &mut HostCtx<'_>, text: String) -> JsResult<Encoded<spec::QrCode>>;
    }

    /// Registers all `Qr` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        method(ctx, obj, KEY_ENCODE.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc.encode(ctx, p0)?.into_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `I18n` service.
pub mod i18n {
    use super::*;

    pub const SERVICE: &str = "I18n";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
    pub const SIGNALS: &[&str] = &["Changed"];
    pub const KEY_T: Key = Key::new("T");
    pub const KEY_HAS: Key = Key::new("Has");
    pub const KEY_LOCALE: Key = Key::new("Locale");
    pub const KEY_DIRECTION: Key = Key::new("Direction");
    pub const KEY_PLURAL: Key = Key::new("Plural");
    pub const KEY_NUMBER: Key = Key::new("Number");
    pub const KEY_DATE: Key = Key::new("Date");
    pub const KEY_RELATIVE_TIME: Key = Key::new("RelativeTime");
    pub const KEY_RELATIVE_DAY: Key = Key::new("RelativeDay");
    pub const KEY_LIST: Key = Key::new("List");

    /// Typed host implementation trait for `I18n`.
    pub trait Service: 'static {
        /// Message `key` in the interface language, else in `locales/en.json`, else the key itself. `{{name}}` placeholders take `args`, and a missing one reads empty. With a number `args.count`, the form `key.<category>` for the count's plural category is used when the catalog has it, else `key.other`, else `key`.
        fn t(&self, ctx: &mut HostCtx<'_>, key: String, args: Option<Val>) -> JsResult<Encoded<String>>;
        /// The interface language's catalog, or the English one, has message `key`.
        fn has(&self, ctx: &mut HostCtx<'_>, key: String) -> JsResult<bool>;
        /// The interface language.
        fn locale(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::LocaleInfo>>;
        /// Which way the interface language reads. Lay out rows from the reading start; the host mirrors its own layout.
        fn direction(&self, ctx: &mut HostCtx<'_>) -> JsResult<spec::TextDirection>;
        /// The plural category the interface language uses for `count`.
        fn plural(&self, ctx: &mut HostCtx<'_>, count: f64) -> JsResult<spec::PluralCategory>;
        /// `value` with the language's digits, separators and signs.
        fn number(&self, ctx: &mut HostCtx<'_>, value: f64, format: Option<spec::NumberFormat>) -> JsResult<Encoded<String>>;
        /// The moment `ms` (milliseconds since the Unix epoch) in local time, in `style`.
        fn date(&self, ctx: &mut HostCtx<'_>, ms: f64, style: spec::DateStyle) -> JsResult<Encoded<String>>;
        /// A relative time: `-3, "day"` reads "3 days ago", `2, "hour"` "in 2 hours".
        fn relative_time(&self, ctx: &mut HostCtx<'_>, value: f64, unit: spec::TimeUnit) -> JsResult<Encoded<String>>;
        /// "today", "yesterday" or "tomorrow" for 0, -1 and 1 days from today, in the language. `null | undefined` for other days.
        fn relative_day(&self, ctx: &mut HostCtx<'_>, days: f64) -> JsResult<Option<String>>;
        /// Items joined as the language's long conjunction: "a, b, and c".
        fn list(&self, ctx: &mut HostCtx<'_>, items: Vec<String>) -> JsResult<Encoded<String>>;
    }

    /// Registers all `I18n` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_T.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            let p1 = arg_opt_val(args, 1);
            Ok(svc_0.t(ctx, p0, p1)?.into_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        method(ctx, obj, KEY_HAS.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc_1.has(ctx, p0)?.encode_val(ctx))
        });
        let svc_2 = Rc::clone(&svc);
        method(ctx, obj, KEY_LOCALE.as_str(), move |ctx, _args| {
            Ok(svc_2.locale(ctx)?.into_val(ctx))
        });
        let svc_3 = Rc::clone(&svc);
        method(ctx, obj, KEY_DIRECTION.as_str(), move |ctx, _args| {
            Ok(svc_3.direction(ctx)?.encode_val(ctx))
        });
        let svc_4 = Rc::clone(&svc);
        method(ctx, obj, KEY_PLURAL.as_str(), move |ctx, args| {
            let p0 = arg_f64(args, 0)?;
            Ok(svc_4.plural(ctx, p0)?.encode_val(ctx))
        });
        let svc_5 = Rc::clone(&svc);
        method(ctx, obj, KEY_NUMBER.as_str(), move |ctx, args| {
            let p0 = arg_f64(args, 0)?;
            let p1 = arg_opt_val(args, 1).map(|v| records::number_format::decode_fields(ctx, v)).transpose()?;
            Ok(svc_5.number(ctx, p0, p1)?.into_val(ctx))
        });
        let svc_6 = Rc::clone(&svc);
        method(ctx, obj, KEY_DATE.as_str(), move |ctx, args| {
            let p0 = arg_f64(args, 0)?;
            let p1 = arg_enum(ctx, args, 1, "DateStyle", spec::DateStyle::parse)?;
            Ok(svc_6.date(ctx, p0, p1)?.into_val(ctx))
        });
        let svc_7 = Rc::clone(&svc);
        method(ctx, obj, KEY_RELATIVE_TIME.as_str(), move |ctx, args| {
            let p0 = arg_f64(args, 0)?;
            let p1 = arg_enum(ctx, args, 1, "TimeUnit", spec::TimeUnit::parse)?;
            Ok(svc_7.relative_time(ctx, p0, p1)?.into_val(ctx))
        });
        let svc_8 = Rc::clone(&svc);
        method(ctx, obj, KEY_RELATIVE_DAY.as_str(), move |ctx, args| {
            let p0 = arg_f64(args, 0)?;
            Ok(svc_8.relative_day(ctx, p0)?.encode_val(ctx))
        });
        method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
            let p0 = arg_str_vec(ctx, args, 0)?;
            Ok(svc.list(ctx, p0)?.into_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `Plugins` service.
pub mod plugins {
    use super::*;

    pub const SERVICE: &str = "Plugins";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_LIST_ASYNC: Key = Key::new("ListAsync");
    pub const KEY_CHECK_UPDATES_ASYNC: Key = Key::new("CheckUpdatesAsync");
    pub const KEY_UPDATE_ASYNC: Key = Key::new("UpdateAsync");

    /// Typed host implementation trait for `Plugins`.
    pub trait Service: 'static {
        /// Lists plugins loaded by the active server (optionally scoped to `dir`). Returns an empty list if unsupported, offline, or failed.
        fn list_async(&self, ctx: &mut HostCtx<'_>, dir: Option<String>, done: TypedCompleter<Vec<spec::ServerPluginInfo>>) -> JsResult<()>;
        /// Checks one or all package plugins for available updates. Returns an empty list if unsupported, offline, or failed.
        fn check_updates_async(&self, ctx: &mut HostCtx<'_>, target: Option<String>, done: TypedCompleter<Vec<spec::ServerPluginInfo>>) -> JsResult<()>;
        /// Installs updates for the given package targets and reloads affected locations. Returns false when `targets` is empty, unsupported, offline, or failed.
        fn update_async(&self, ctx: &mut HostCtx<'_>, targets: Vec<String>, done: TypedCompleter<bool>) -> JsResult<()>;
    }

    /// Registers all `Plugins` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        async_method(ctx, obj, KEY_LIST_ASYNC.as_str(), move |ctx, args, done| {
            let p0 = arg_opt_str(ctx, args, 0)?;
            svc_0.list_async(ctx, p0, TypedCompleter::new(done))
        })?;
        let svc_1 = Rc::clone(&svc);
        async_method(ctx, obj, KEY_CHECK_UPDATES_ASYNC.as_str(), move |ctx, args, done| {
            let p0 = arg_opt_str(ctx, args, 0)?;
            svc_1.check_updates_async(ctx, p0, TypedCompleter::new(done))
        })?;
        async_method(ctx, obj, KEY_UPDATE_ASYNC.as_str(), move |ctx, args, done| {
            let p0 = arg_str_vec(ctx, args, 0)?;
            svc.update_async(ctx, p0, TypedCompleter::new(done))
        })?;
        Ok(())
    }
}

/// Typed host bindings for the `Timeline` service.
pub mod timeline {
    use super::*;

    pub const SERVICE: &str = "Timeline";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window];
    pub const SIGNALS: &[&str] = &["Changed", "ActiveMessageChanged"];
    pub const KEY_TURNS: Key = Key::new("Turns");
    pub const KEY_ACTIVE_MESSAGE: Key = Key::new("ActiveMessage");
    pub const KEY_SCROLL_TO_MESSAGE: Key = Key::new("ScrollToMessage");

    /// Typed host implementation trait for `Timeline`.
    pub trait Service: 'static {
        /// Returns ordered user and assistant turn summaries for the active or specified session.
        fn turns(&self, ctx: &mut HostCtx<'_>, session_id: Option<String>) -> JsResult<Encoded<Vec<spec::TurnSummary>>>;
        /// Returns the message id currently anchored or visible at the top of the active session timeline.
        fn active_message(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
        /// Scrolls the session timeline to `messageId` (switching to `sessionId` when known, paging older history, and applying sticky-header clearance and optional pulse highlight). Returns false when `messageId` is empty or `sessionId` is unknown.
        fn scroll_to_message(&self, ctx: &mut HostCtx<'_>, session_id: String, message_id: String, opts: Option<spec::TimelineScrollOptions>) -> JsResult<bool>;
    }

    /// Registers all `Timeline` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_TURNS.as_str(), move |ctx, args| {
            let p0 = arg_opt_str(ctx, args, 0)?;
            Ok(svc_0.turns(ctx, p0)?.into_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        method(ctx, obj, KEY_ACTIVE_MESSAGE.as_str(), move |ctx, _args| {
            Ok(svc_1.active_message(ctx)?.encode_val(ctx))
        });
        method(ctx, obj, KEY_SCROLL_TO_MESSAGE.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            let p1 = arg_str(ctx, args, 1)?;
            let p2 = arg_opt_record::<spec::TimelineScrollOptions>(ctx, args, 2, "TimelineScrollOptions")?;
            Ok(svc.scroll_to_message(ctx, p0, p1, p2)?.encode_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `Comments` service.
pub mod comments {
    use super::*;

    pub const SERVICE: &str = "Comments";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window];
    pub const SIGNALS: &[&str] = &["Changed"];
    pub const KEY_LIST: Key = Key::new("List");
    pub const KEY_ADD: Key = Key::new("Add");
    pub const KEY_UPDATE: Key = Key::new("Update");
    pub const KEY_REMOVE: Key = Key::new("Remove");
    pub const KEY_FOCUSED: Key = Key::new("Focused");
    pub const KEY_SET_FOCUSED: Key = Key::new("SetFocused");

    /// Typed host implementation trait for `Comments`.
    pub trait Service: 'static {
        /// Lists draft comments on the active session, optionally filtered to `file`.
        fn list(&self, ctx: &mut HostCtx<'_>, file: Option<String>) -> JsResult<Encoded<Vec<spec::DraftComment>>>;
        /// Adds a draft line comment on the active session and attaches its card to the composer, returning its id.
        fn add(&self, ctx: &mut HostCtx<'_>, spec: spec::DraftCommentSpec) -> JsResult<Option<String>>;
        /// Updates the text of draft comment `id` on the active session.
        fn update(&self, ctx: &mut HostCtx<'_>, id: String, comment: String) -> JsResult<bool>;
        /// Removes draft comment `id` from the active session and its composer card.
        fn remove(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
        /// Returns the id of the currently focused or active draft comment on the active session.
        fn focused(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
        /// Focuses and reveals draft comment `id` (or clears focus when `null | undefined`).
        fn set_focused(&self, ctx: &mut HostCtx<'_>, id: Option<String>) -> JsResult<()>;
    }

    /// Registers all `Comments` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_LIST.as_str(), move |ctx, args| {
            let p0 = arg_opt_str(ctx, args, 0)?;
            Ok(svc_0.list(ctx, p0)?.into_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        method(ctx, obj, KEY_ADD.as_str(), move |ctx, args| {
            let p0 = arg_decode::<spec::DraftCommentSpec>(ctx, args, 0, "DraftCommentSpec")?;
            Ok(svc_1.add(ctx, p0)?.encode_val(ctx))
        });
        let svc_2 = Rc::clone(&svc);
        method(ctx, obj, KEY_UPDATE.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            let p1 = arg_str(ctx, args, 1)?;
            Ok(svc_2.update(ctx, p0, p1)?.encode_val(ctx))
        });
        let svc_3 = Rc::clone(&svc);
        method(ctx, obj, KEY_REMOVE.as_str(), move |ctx, args| {
            let p0 = arg_str(ctx, args, 0)?;
            Ok(svc_3.remove(ctx, p0)?.encode_val(ctx))
        });
        let svc_4 = Rc::clone(&svc);
        method(ctx, obj, KEY_FOCUSED.as_str(), move |ctx, _args| {
            Ok(svc_4.focused(ctx)?.encode_val(ctx))
        });
        method(ctx, obj, KEY_SET_FOCUSED.as_str(), move |ctx, args| {
            let p0 = arg_opt_str(ctx, args, 0)?;
            Ok(svc.set_focused(ctx, p0)?.encode_val(ctx))
        });
        Ok(())
    }
}

/// Typed host bindings for the `Secrets` service.
pub mod secrets {
    use super::*;

    pub const SERVICE: &str = "Secrets";
    pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
    pub const SIGNALS: &[&str] = &[];
    pub const KEY_AVAILABLE: Key = Key::new("Available");
    pub const KEY_GET_ASYNC: Key = Key::new("GetAsync");
    pub const KEY_SET_ASYNC: Key = Key::new("SetAsync");
    pub const KEY_DELETE_ASYNC: Key = Key::new("DeleteAsync");

    /// Typed host implementation trait for `Secrets`.
    pub trait Service: 'static {
        /// True when an OS keyring backend is available on this platform.
        fn available(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
        /// Reads a secret stored under `key` (`[A-Za-z0-9._-]`, 1..128 bytes) in this plugin's namespace (`opencode.plugin.<id>`), or `null | undefined` when absent or unavailable.
        fn get_async(&self, ctx: &mut HostCtx<'_>, key: String, done: TypedCompleter<Option<String>>) -> JsResult<()>;
        /// Stores a secret (up to 2560 bytes) under `key` (`[A-Za-z0-9._-]`, 1..128 bytes) in this plugin's namespace. Returns false if unavailable, oversized, or refused.
        fn set_async(&self, ctx: &mut HostCtx<'_>, key: String, value: String, done: TypedCompleter<bool>) -> JsResult<()>;
        /// Deletes a secret stored under `key` in this plugin's namespace. Returns false if absent or unavailable.
        fn delete_async(&self, ctx: &mut HostCtx<'_>, key: String, done: TypedCompleter<bool>) -> JsResult<()>;
    }

    /// Registers all `Secrets` methods on `obj` using static keys after checking `half`.
    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
        check_service_half(SERVICE, HALVES, half)?;
        let svc_0 = Rc::clone(&svc);
        method(ctx, obj, KEY_AVAILABLE.as_str(), move |ctx, _args| {
            Ok(svc_0.available(ctx)?.encode_val(ctx))
        });
        let svc_1 = Rc::clone(&svc);
        async_method(ctx, obj, KEY_GET_ASYNC.as_str(), move |ctx, args, done| {
            let p0 = arg_str(ctx, args, 0)?;
            svc_1.get_async(ctx, p0, TypedCompleter::new(done))
        })?;
        let svc_2 = Rc::clone(&svc);
        async_method(ctx, obj, KEY_SET_ASYNC.as_str(), move |ctx, args, done| {
            let p0 = arg_str(ctx, args, 0)?;
            let p1 = arg_str(ctx, args, 1)?;
            svc_2.set_async(ctx, p0, p1, TypedCompleter::new(done))
        })?;
        async_method(ctx, obj, KEY_DELETE_ASYNC.as_str(), move |ctx, args, done| {
            let p0 = arg_str(ctx, args, 0)?;
            svc.delete_async(ctx, p0, TypedCompleter::new(done))
        })?;
        Ok(())
    }
}
