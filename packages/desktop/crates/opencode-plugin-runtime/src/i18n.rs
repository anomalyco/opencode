//! `I18n`: a plugin's own catalogs (`locales/<id>.json`) in the interface language, and the
//! app's number, date and list formats. Every read calls `on_read_locale`, so a host can record
//! the language dependency for surface redraws.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::PluralCategory;
use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{JsError, JsFn, JsResult, Script};

use crate::bindings::{Encoded, TypedPin, TypedVal, services::i18n as binding};
use crate::catalogs::Catalogs;

/// Desktop's right-to-left languages (`RTL_LOCALES`).
const RTL: &[&str] = &["ar", "he", "ur", "pa", "fa", "dv"];

struct I18nHost {
    catalogs: Rc<RefCell<Catalogs>>,
    texts: RefCell<Texts>,
    on_read_locale: fn(),
}

impl binding::Service for I18nHost {
    fn t(&self, ctx: &mut HostCtx<'_>, key: String, args: Option<Val>) -> JsResult<Encoded<String>> {
        (self.on_read_locale)();
        if args.is_some() {
            return Ok(translate(ctx, &self.catalogs.borrow(), &key, args).into());
        }
        Ok(self
            .texts
            .borrow_mut()
            .get_or(
                ctx,
                |k| k.extend(b"T".iter().chain(key.as_bytes())),
                || translate_no_args(&self.catalogs.borrow(), &key),
            )
            .into())
    }

    fn has(&self, _ctx: &mut HostCtx<'_>, key: String) -> JsResult<bool> {
        (self.on_read_locale)();
        let catalogs = self.catalogs.borrow();
        Ok([opencode_i18n::locale().id(), "en"]
            .iter()
            .any(|l| catalogs.get(l, &key).is_some()))
    }

    fn locale(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::LocaleInfo>> {
        (self.on_read_locale)();
        locale_snapshot(ctx).map(Into::into)
    }

    fn direction(&self, _ctx: &mut HostCtx<'_>) -> JsResult<spec::TextDirection> {
        (self.on_read_locale)();
        Ok(direction())
    }

    fn plural(&self, _ctx: &mut HostCtx<'_>, count: f64) -> JsResult<spec::PluralCategory> {
        (self.on_read_locale)();
        Ok(category(count))
    }

    fn number(
        &self,
        ctx: &mut HostCtx<'_>,
        value: f64,
        format: Option<spec::NumberFormat>,
    ) -> JsResult<Encoded<String>> {
        (self.on_read_locale)();
        let format = format.unwrap_or_default();
        Ok(self
            .texts
            .borrow_mut()
            .get_or(
                ctx,
                |k| {
                    k.push(b'N');
                    k.extend(value.to_bits().to_le_bytes());
                    k.extend([
                        format.style.map_or(0, |s| s as u8 + 1),
                        format.notation.map_or(0, |n| n as u8 + 1),
                        u8::from(format.locale_pattern == Some(true)),
                    ]);
                    k.extend(format.max_fraction.unwrap_or(-1).to_le_bytes());
                    k.extend(format.currency.as_deref().unwrap_or_default().as_bytes());
                },
                || number(value, &format),
            )
            .into())
    }

    fn date(
        &self,
        ctx: &mut HostCtx<'_>,
        ms: f64,
        style: spec::DateStyle,
    ) -> JsResult<Encoded<String>> {
        (self.on_read_locale)();
        Ok(self
            .texts
            .borrow_mut()
            .get_or(
                ctx,
                |k| {
                    k.extend([b'D', style as u8]);
                    k.extend(ms.to_bits().to_le_bytes());
                },
                || date(ms as i64, style),
            )
            .into())
    }

    fn relative_time(
        &self,
        _ctx: &mut HostCtx<'_>,
        value: f64,
        unit: spec::TimeUnit,
    ) -> JsResult<Encoded<String>> {
        (self.on_read_locale)();
        use opencode_i18n::date::Unit as U;
        let unit = match unit {
            spec::TimeUnit::Second => U::Second,
            spec::TimeUnit::Minute => U::Minute,
            spec::TimeUnit::Hour => U::Hour,
            spec::TimeUnit::Day => U::Day,
            spec::TimeUnit::Week => U::Week,
            spec::TimeUnit::Month => U::Month,
            spec::TimeUnit::Year => U::Year,
        };
        Ok(opencode_i18n::date::relative(value.round() as i64, unit).into())
    }

    fn relative_day(&self, _ctx: &mut HostCtx<'_>, days: f64) -> JsResult<Option<String>> {
        (self.on_read_locale)();
        Ok(opencode_i18n::date::relative_day(days.round() as i64).map(str::to_owned))
    }

    fn list(&self, _ctx: &mut HostCtx<'_>, items: Vec<String>) -> JsResult<Encoded<String>> {
        (self.on_read_locale)();
        Ok(opencode_i18n::list(&items).into())
    }
}

/// Populates the `I18n` service methods on `obj` (`T`, `Has`, `Locale`, `Direction`, `Plural`,
/// `Number`, `Date`, `RelativeTime`, `RelativeDay`, `List`). The caller attaches the lazy
/// `Changed` signal separately.
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    catalogs: Rc<RefCell<Catalogs>>,
    is_window: bool,
    on_read_locale: fn(),
) -> JsResult<()> {
    let half = if is_window { spec::Half::Window } else { spec::Half::App };
    binding::register(
        ctx,
        obj,
        half,
        Rc::new(I18nHost { catalogs, texts: RefCell::default(), on_read_locale }),
    )?;
    if is_window {
        remembered(ctx, obj)?;
    }
    Ok(())
}

/// `T` without arguments, `Number` (plain, or with one `style` or `notation`) and `Date`
/// answered from maps in the VM: a render asks for the same few strings every time it runs,
/// and a map lookup costs far less than a call into the host. [`clear_vm`] empties them when
/// the interface language changes.
#[cfg(not(target_arch = "wasm32"))]
const REMEMBERED: &str = r#"
return (function(hostT, hostN, hostD) {
  let texts = new Map();
  let plain = new Map();
  let numbers = new Map();
  let dates = new Map();
  let made = 0;
  function made1() {
    made += 1;
    if (made > 4096) {
      texts = new Map();
      plain = new Map();
      numbers = new Map();
      dates = new Map();
      made = 0;
    }
  }
  return {
    T(key, args) {
      if (args != null || typeof key !== "string") {
        return hostT(key, args);
      }
      let v = texts.get(key);
      if (v === undefined) {
        v = hostT(key);
        made1();
        texts.set(key, v);
      }
      return v;
    },
    Number(value, format) {
      if (typeof value !== "number" || value !== value) {
        return hostN(value, format);
      }
      let bucket = plain;
      if (format != null) {
        const style = format.style;
        const notation = format.notation;
        const by = notation == null ? style : (style == null ? notation : null);
        if (by == null || format.currency != null || format.maxFraction != null || format.localePattern != null) {
          return hostN(value, format);
        }
        bucket = numbers.get(by);
        if (bucket === undefined) {
          bucket = new Map();
          numbers.set(by, bucket);
        }
      }
      let v = bucket.get(value);
      if (v === undefined) {
        v = hostN(value, format);
        made1();
        bucket.set(value, v);
      }
      return v;
    },
    Date(ms, style) {
      if (typeof ms !== "number" || ms !== ms || typeof style !== "string") {
        return hostD(ms, style);
      }
      let bucket = dates.get(style);
      if (bucket === undefined) {
        bucket = new Map();
        dates.set(style, bucket);
      }
      let v = bucket.get(ms);
      if (v === undefined) {
        v = hostD(ms, style);
        made1();
        bucket.set(ms, v);
      }
      return v;
    },
    clear() {
      texts = new Map();
      plain = new Map();
      numbers = new Map();
      dates = new Map();
      made = 0;
    },
  };
});
"#;

#[derive(Clone)]
struct I18nClear(JsFn);

/// Puts the remembering `T`, `Number` and `Date` in front of the host's on service `obj`.
fn remembered(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    const KEY_CLEAR: Key = Key::new("clear");
    let host_t = ctx.obj_get(obj, binding::KEY_T).unwrap_or(Val::UNDEFINED);
    let host_n = ctx.obj_get(obj, binding::KEY_NUMBER).unwrap_or(Val::UNDEFINED);
    let host_d = ctx.obj_get(obj, binding::KEY_DATE).unwrap_or(Val::UNDEFINED);
    #[cfg(not(target_arch = "wasm32"))]
    let out = crate::chunk::eval_call(ctx, "=I18n", REMEMBERED, &[host_t, host_n, host_d])?;
    #[cfg(target_arch = "wasm32")]
    let out = crate::chunk::eval_call_precompiled(ctx, "=I18n", &[host_t, host_n, host_d])?;
    for k in [binding::KEY_T, binding::KEY_NUMBER, binding::KEY_DATE] {
        let m = ctx
            .obj_get(out, k)
            .ok_or_else(|| JsError::runtime(format!("I18n wrapper missing {}", k.as_str())))?;
        ctx.obj_set(obj, k, m);
    }
    if let Some(clear_val) = ctx.obj_get(out, KEY_CLEAR)
        && let Some(clear_fn) = JsFn::pin(ctx, clear_val)
    {
        ctx.set_user_data(I18nClear(clear_fn));
    }
    Ok(())
}

/// Clears the remembered `I18n` strings cached inside `script`'s JS VM after a locale change.
pub fn clear_vm(script: &Script) {
    script.with_ctx(|ctx| {
        if let Some(clear) = ctx.get_user_data::<I18nClear>() {
            let f = clear.0.val(ctx);
            ctx.call_fn_val(f, Val::UNDEFINED, &[]).ok();
        }
    });
}

/// The VM's strings `T` (without arguments), `Number` and `Date` made in the current language,
/// by what they were made from: a surface that rebuilds asks for the same few again and again.
#[derive(Default)]
struct Texts {
    locale: String,
    made: HashMap<Box<[u8]>, TypedPin<String>>,
    key: Vec<u8>,
}

impl Texts {
    /// The string `make` gives for the key `key` writes, made once per language.
    fn get_or(
        &mut self,
        ctx: &mut HostCtx<'_>,
        key: impl FnOnce(&mut Vec<u8>),
        make: impl FnOnce() -> String,
    ) -> TypedVal<String> {
        let locale = opencode_i18n::locale().id();
        if self.locale != locale || self.made.len() >= 4096 {
            self.made.clear();
            locale.clone_into(&mut self.locale);
        }
        self.key.clear();
        key(&mut self.key);
        if let Some(s) = self.made.get(self.key.as_slice()) {
            return s.val(ctx);
        }
        let val = TypedVal::encode(ctx, make());
        if let Some(pin) = TypedPin::pin(ctx, val) {
            self.made.insert(self.key.as_slice().into(), pin);
        }
        val
    }
}

fn locale_snapshot(ctx: &mut HostCtx<'_>) -> JsResult<TypedVal<spec::LocaleInfo>> {
    let l = opencode_i18n::locale();
    let mut h = std::hash::DefaultHasher::new();
    l.id().hash(&mut h);
    TypedVal::snapshot(ctx, "locale", h.finish(), || {
        Ok(spec::LocaleInfo {
            id: l.id().to_owned(),
            tag: l.tag().to_owned(),
            name: l.label().to_owned(),
            direction: direction(),
        })
    })
}

pub fn direction() -> spec::TextDirection {
    let l = opencode_i18n::locale();
    if l.rtl() || RTL.contains(&l.id()) {
        spec::TextDirection::Rtl
    } else {
        spec::TextDirection::Ltr
    }
}

fn category(count: f64) -> spec::PluralCategory {
    match opencode_i18n::plural_category(count.abs().round() as u64) {
        PluralCategory::Zero => spec::PluralCategory::Zero,
        PluralCategory::One => spec::PluralCategory::One,
        PluralCategory::Two => spec::PluralCategory::Two,
        PluralCategory::Few => spec::PluralCategory::Few,
        PluralCategory::Many => spec::PluralCategory::Many,
        _ => spec::PluralCategory::Other,
    }
}

fn translate_no_args(catalogs: &Catalogs, key: &str) -> String {
    let lang = opencode_i18n::locale().id();
    let rtl = direction() == spec::TextDirection::Rtl;
    let english = |t: std::borrow::Cow<'static, str>| {
        if rtl {
            format!("\u{2066}{t}\u{2069}")
        } else {
            t.into_owned()
        }
    };
    let own = |k: &str| {
        catalogs
            .get(lang, k)
            .map(|s| s.into_owned())
            .or_else(|| catalogs.get("en", k).map(english))
    };
    let text = own(key)
        .or_else(|| opencode_i18n::lookup(key).map(str::to_owned))
        .unwrap_or_else(|| key.to_owned());
    fill_empty(&text)
}

/// Message `key` of the catalogs in the current language, else English, else the app's own
/// messages (a plugin's `ctx.t` reaches the UI catalog, as Desktop's does), else the key, with
/// `{{name}}`s filled from `args` and a `count` picking the plural form.
fn translate(ctx: &mut HostCtx<'_>, catalogs: &Catalogs, key: &str, args: Option<Val>) -> String {
    let lang = opencode_i18n::locale().id();
    const KEY_COUNT: Key = Key::new("count");
    let count = args.and_then(|a| ctx.obj_get_f64(a, KEY_COUNT));
    let rtl = direction() == spec::TextDirection::Rtl;
    let english = |t: std::borrow::Cow<'static, str>| {
        if rtl {
            format!("\u{2066}{t}\u{2069}")
        } else {
            t.into_owned()
        }
    };
    let own = |k: &str| {
        catalogs
            .get(lang, k)
            .map(|s| s.into_owned())
            .or_else(|| catalogs.get("en", k).map(english))
    };
    let host_plural = |n: f64| {
        opencode_i18n::lookup_plural(key, n.abs().round() as u64).map(str::to_owned)
    };
    let own_plural = |n: f64| {
        let lang_cat = category(n).as_str();
        catalogs
            .get(lang, &format!("{key}.{lang_cat}"))
            .or_else(|| catalogs.get(lang, &format!("{key}.other")))
            .map(|s| s.into_owned())
            .or_else(|| {
                let en_cat = if n.abs().round() as u64 == 1 { "one" } else { "other" };
                catalogs
                    .get("en", &format!("{key}.{en_cat}"))
                    .or_else(|| catalogs.get("en", &format!("{key}.other")))
                    .map(english)
            })
    };
    let text = count
        .and_then(|n| own_plural(n).or_else(|| host_plural(n)))
        .or_else(|| own(key))
        .or_else(|| opencode_i18n::lookup(key).map(str::to_owned))
        .unwrap_or_else(|| key.to_owned());
    fill(ctx, &text, args)
}

fn fill_empty(text: &str) -> String {
    if !text.contains("{{") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        rest = &rest[open + close + 2..];
    }
    out.push_str(rest);
    out
}

/// `{{ name }}` placeholders filled from `args`; a missing one reads empty.
fn fill(ctx: &mut HostCtx<'_>, text: &str, args: Option<Val>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = rest[open + 2..open + close].trim();
        // Use non-interning string lookup so arbitrary template placeholders cannot leak keys (rune#4702).
        if let Some(v) = args.and_then(|a| ctx.obj_get_str(a, name)) {
            if let Some(i) = v.as_i64() {
                out.push_str(&opencode_i18n::integer(i));
            } else if let Some(n) = v.as_f64()
                && n.fract() == 0.0
            {
                out.push_str(&opencode_i18n::integer(n as i64));
            } else if !v.is_nullish() {
                out.push_str(&ctx.format_val(v));
            }
        }
        rest = &rest[open + close + 2..];
    }
    out.push_str(rest);
    out
}

/// `value` in `format`: the app's grouping and digits for decimals and percents; currency and
/// compact as English writes them, with the language's separators.
pub fn number(value: f64, format: &spec::NumberFormat) -> String {
    let style = format.style.unwrap_or_default();
    let notation = format.notation.unwrap_or_default();
    match (style, notation) {
        (_, spec::NumberNotation::Compact) => compact(value),
        (spec::NumberStyle::Percent, _) => opencode_i18n::percent(value),
        (spec::NumberStyle::Currency, _) => currency(
            value,
            format.currency.as_deref().unwrap_or("USD"),
            format.max_fraction.unwrap_or(2) as u8,
            format.locale_pattern == Some(true),
        ),
        (spec::NumberStyle::Decimal, _) => opencode_i18n::decimal(
            value,
            format.max_fraction.unwrap_or(3).clamp(0, 20) as u8,
        ),
    }
}

fn compact(v: f64) -> String {
    const UNITS: [&str; 5] = ["", "k", "m", "b", "t"];
    let sign = if v < 0.0 { "-" } else { "" };
    let v = v.abs();
    let mut k = (1..UNITS.len())
        .take_while(|&k| v >= 1000f64.powi(k as i32))
        .last()
        .unwrap_or(0);
    let mut r = scaled(v, -3 * k as i32);
    if r >= 1000 && k + 1 < UNITS.len() {
        k += 1;
        r = scaled(v, -3 * k as i32);
    }
    let digits = opencode_i18n::integer(r.min(i64::MAX as u128) as i64);
    format!("{sign}{digits}{}", UNITS[k])
}

fn currency(v: f64, code: &str, fraction: u8, locale_pattern: bool) -> String {
    if locale_pattern && code == "USD" {
        return opencode_i18n::t!(
            "intl.currency.usd",
            value = opencode_i18n::fraction_digits(v, fraction, fraction)
        );
    }
    let symbol = match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        other => other,
    };
    let sign = if v < 0.0 { "-" } else { "" };
    let mag = if v.is_finite() { v.abs() } else { 0.0 };
    let body = opencode_i18n::fraction_digits(mag, fraction, fraction);
    format!("{sign}{symbol}{body}")
}

fn scaled(v: f64, fraction: i32) -> u128 {
    if !v.is_finite() {
        return 0;
    }
    let text = format!("{v}");
    let (int, frac) = text.split_once('.').unwrap_or((&text, ""));
    let digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
    let keep = int.len() as i32 + fraction;
    if keep < 0 {
        return 0;
    }
    let keep = keep as usize;
    let kept = (0..keep).fold(0u128, |n, i| {
        n.saturating_mul(10)
            .saturating_add(u128::from(digits.get(i).copied().unwrap_or(0)))
    });
    kept.saturating_add(u128::from(digits.get(keep).is_some_and(|d| *d >= 5)))
}

fn date(ms: i64, style: spec::DateStyle) -> String {
    use opencode_i18n::date::Style as S;
    let local = rune::LocalTime::at(ms);
    if style == spec::DateStyle::TimeZone {
        return opencode_i18n::date::zone(local.offset);
    }
    let style = match style {
        spec::DateStyle::Time => S::Time,
        spec::DateStyle::MonthDay => S::MonthDay,
        spec::DateStyle::MonthDayYear => S::MonthDayYear,
        spec::DateStyle::DateTime => S::DateTime,
        spec::DateStyle::MonthDayTime => S::MonthDayTime,
        spec::DateStyle::MonthDayYearTime => S::MonthDayYearTime,
        spec::DateStyle::MonthDayTimeZone => S::MonthDayTimeZone,
        spec::DateStyle::TimeZone => unreachable!(),
    };
    let secs = ms.div_euclid(1000) + i64::from(local.offset);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil(days);
    let at = opencode_i18n::date::Moment {
        year,
        month,
        day,
        hour: (rem / 3600) as u32,
        minute: (rem % 3600 / 60) as u32,
        offset: local.offset,
    };
    opencode_i18n::date::format(style, at)
}

fn civil(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((yoe + era * 400 + i64::from(m <= 2)) as i32, m as u32, d as u32)
}
