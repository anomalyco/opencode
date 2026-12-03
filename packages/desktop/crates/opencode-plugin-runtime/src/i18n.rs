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
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{JsError, JsFn, JsResult, JsVal, Script};

use crate::catalogs::Catalogs;
use crate::js::{arg_f64, arg_str, arg_str_vec, arg_val, method, record, snapshot};

/// Desktop's right-to-left languages (`RTL_LOCALES`).
const RTL: &[&str] = &["ar", "he", "ur", "pa", "fa", "dv"];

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
    let texts: Rc<RefCell<Texts>> = Rc::default();
    let cats = catalogs.clone();
    let cache = texts.clone();
    method(ctx, obj, "T", move |ctx, args| {
        on_read_locale();
        let key = arg_str(ctx, args, 0)?;
        let raw_args = arg_val(args, 1);
        if !raw_args.is_nullish() {
            let s = translate(ctx, &cats.borrow(), &key, Some(raw_args));
            return Ok(ctx.new_str(&s));
        }
        Ok(cache.borrow_mut().get_or(
            ctx,
            |k| k.extend(b"T".iter().chain(key.as_bytes())),
            || translate_no_args(&cats.borrow(), &key),
        ))
    });
    let cats = catalogs;
    method(ctx, obj, "Has", move |ctx, args| {
        on_read_locale();
        let key = arg_str(ctx, args, 0)?;
        let catalogs = cats.borrow();
        let has = [opencode_i18n::locale().id(), "en"]
            .iter()
            .any(|l| catalogs.get(l, &key).is_some());
        Ok(Val::bool(has))
    });
    method(ctx, obj, "Locale", move |ctx, _| {
        on_read_locale();
        locale_value(ctx)
    });
    method(ctx, obj, "Direction", move |ctx, _| {
        on_read_locale();
        Ok(ctx.new_str(direction().as_str()))
    });
    method(ctx, obj, "Plural", move |ctx, args| {
        on_read_locale();
        let count = arg_f64(args, 0)?;
        Ok(ctx.new_str(category(count)))
    });
    let cache = texts.clone();
    method(ctx, obj, "Number", move |ctx, args| {
        on_read_locale();
        let value = arg_f64(args, 0)?;
        let fmt_val = arg_val(args, 1);
        let format = if fmt_val.is_nullish() {
            spec::NumberFormat::default()
        } else {
            number_format(ctx, fmt_val)?
        };
        Ok(cache.borrow_mut().get_or(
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
        ))
    });
    let cache = texts;
    method(ctx, obj, "Date", move |ctx, args| {
        on_read_locale();
        let ms = arg_f64(args, 0)?;
        let style_str = arg_str(ctx, args, 1)?;
        let style = spec::DateStyle::parse(&style_str)
            .ok_or_else(|| JsError::runtime(format!("unknown DateStyle {style_str:?}")))?;
        Ok(cache.borrow_mut().get_or(
            ctx,
            |k| {
                k.extend([b'D', style as u8]);
                k.extend(ms.to_bits().to_le_bytes());
            },
            || date(ms as i64, style),
        ))
    });
    if is_window {
        remembered(ctx, obj)?;
    }
    method(ctx, obj, "RelativeTime", move |ctx, args| {
        on_read_locale();
        let value = arg_f64(args, 0)?;
        let unit = arg_str(ctx, args, 1)?;
        use opencode_i18n::date::Unit as U;
        let unit = match spec::TimeUnit::parse(&unit)
            .ok_or_else(|| JsError::runtime(format!("unknown TimeUnit {unit:?}")))?
        {
            spec::TimeUnit::Second => U::Second,
            spec::TimeUnit::Minute => U::Minute,
            spec::TimeUnit::Hour => U::Hour,
            spec::TimeUnit::Day => U::Day,
            spec::TimeUnit::Week => U::Week,
            spec::TimeUnit::Month => U::Month,
            spec::TimeUnit::Year => U::Year,
        };
        let s = opencode_i18n::date::relative(value.round() as i64, unit);
        Ok(ctx.new_str(&s))
    });
    method(ctx, obj, "RelativeDay", move |ctx, args| {
        on_read_locale();
        let days = arg_f64(args, 0)?;
        Ok(match opencode_i18n::date::relative_day(days.round() as i64) {
            Some(s) => ctx.new_str(s),
            None => Val::NULL,
        })
    });
    method(ctx, obj, "List", move |ctx, args| {
        on_read_locale();
        let items = arg_str_vec(ctx, args, 0)?;
        let s = opencode_i18n::list(&items);
        Ok(ctx.new_str(&s))
    });
    Ok(())
}

/// `T` without arguments, `Number` (plain, or with one `style` or `notation`) and `Date`
/// answered from maps in the VM: a render asks for the same few strings every time it runs,
/// and a map lookup costs far less than a call into the host. [`clear_vm`] empties them when
/// the interface language changes.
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
    let k_t = ctx.key("T");
    let k_n = ctx.key("Number");
    let k_d = ctx.key("Date");
    let host_t = ctx.obj_get(obj, k_t).unwrap_or(Val::UNDEFINED);
    let host_n = ctx.obj_get(obj, k_n).unwrap_or(Val::UNDEFINED);
    let host_d = ctx.obj_get(obj, k_d).unwrap_or(Val::UNDEFINED);
    let out = crate::chunk::eval_call(ctx, "=I18n", REMEMBERED, &[host_t, host_n, host_d])?;
    for (k, name) in [(k_t, "T"), (k_n, "Number"), (k_d, "Date")] {
        let m = ctx
            .obj_get(out, k)
            .ok_or_else(|| JsError::runtime(format!("I18n wrapper missing {name}")))?;
        ctx.obj_set(obj, k, m);
    }
    let k_clear = ctx.key("clear");
    if let Some(clear_val) = ctx.obj_get(out, k_clear)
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
            let _ = ctx.call_fn_val(f, Val::UNDEFINED, &[]);
        }
    });
}

/// The VM's strings `T` (without arguments), `Number` and `Date` made in the current language,
/// by what they were made from: a surface that rebuilds asks for the same few again and again.
#[derive(Default)]
struct Texts {
    locale: String,
    made: HashMap<Box<[u8]>, JsVal>,
    key: Vec<u8>,
}

impl Texts {
    /// The string `make` gives for the key `key` writes, made once per language.
    fn get_or(
        &mut self,
        ctx: &mut HostCtx<'_>,
        key: impl FnOnce(&mut Vec<u8>),
        make: impl FnOnce() -> String,
    ) -> Val {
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
        let val = ctx.new_str(&make());
        if let Some(pin) = JsVal::pin(ctx, val) {
            self.made.insert(self.key.as_slice().into(), pin);
        }
        val
    }
}

/// A `NumberFormat` off its JS object, read field by field.
fn number_format(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<spec::NumberFormat> {
    let pick_str = |ctx: &mut HostCtx<'_>, field: &str| -> Option<String> {
        let k = ctx.key(field);
        ctx.obj_get(obj, k).and_then(|v| ctx.to_string_lossy(v))
    };
    let bad = |what: &str, v: &str| JsError::runtime(format!("NumberFormat: unknown {what} {v:?}"));
    let mut f = spec::NumberFormat::default();
    f.style = pick_str(ctx, "style")
        .map(|s| spec::NumberStyle::parse(&s).ok_or_else(|| bad("style", &s)))
        .transpose()?;
    f.notation = pick_str(ctx, "notation")
        .map(|s| spec::NumberNotation::parse(&s).ok_or_else(|| bad("notation", &s)))
        .transpose()?;
    f.currency = pick_str(ctx, "currency");
    let k_mf = ctx.key("maxFraction");
    f.max_fraction = ctx.obj_get_f64(obj, k_mf).map(|n| n as i64);
    let k_lp = ctx.key("localePattern");
    f.locale_pattern = ctx.obj_get(obj, k_lp).and_then(Val::as_bool);
    Ok(f)
}

/// The interface language as a `LocaleInfo`: built once per language, then copied.
pub fn locale_value(ctx: &mut HostCtx<'_>) -> JsResult<Val> {
    let l = opencode_i18n::locale();
    let mut h = std::hash::DefaultHasher::new();
    l.id().hash(&mut h);
    snapshot(ctx, "locale", h.finish(), |ctx| {
        Ok(record(ctx, 4, |info| {
            info.str("id", l.id());
            info.str("tag", l.tag());
            info.str("name", l.label());
            info.str("direction", direction().as_str());
        }))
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

fn category(count: f64) -> &'static str {
    match opencode_i18n::plural_category(count.abs().round() as u64) {
        PluralCategory::Zero => "zero",
        PluralCategory::One => "one",
        PluralCategory::Two => "two",
        PluralCategory::Few => "few",
        PluralCategory::Many => "many",
        _ => "other",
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
    let k_count = ctx.key("count");
    let count = args.and_then(|a| ctx.obj_get_f64(a, k_count));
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
    let text = count
        .and_then(|n| {
            own(&format!("{key}.{}", category(n)))
                .or_else(|| own(&format!("{key}.other")))
                .or_else(|| host_plural(n))
        })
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
        let k = ctx.key(name);
        if let Some(v) = args.and_then(|a| ctx.obj_get(a, k)) {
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
    let digits = if r >= 10_000 {
        opencode_i18n::integer(r as i64)
    } else {
        r.to_string()
    };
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
    let scale = 10u128.pow(u32::from(fraction));
    let units = scaled(v.abs(), i32::from(fraction));
    let digits = opencode_i18n::integer((units / scale) as i64);
    if fraction == 0 {
        return format!("{sign}{symbol}{digits}");
    }
    let point = opencode_i18n::decimal(0.5, 1).chars().nth(1).unwrap_or('.');
    format!(
        "{sign}{symbol}{digits}{point}{:0width$}",
        units % scale,
        width = usize::from(fraction)
    )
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
