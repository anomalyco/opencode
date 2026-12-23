//! Reads the canonical contract type strings contract.json uses: signatures, optionals,
//! function types, named type references, and TypeScript declaration mapping.

pub const BUILTINS: [&str; 13] = ["string", "number", "boolean", "any", "nil", "buffer", "integer", "unknown", "never", "Promise", "Readonly", "false", "true"];

pub struct Param {
    /// None for a bare type or a pack (`T...`, `...any`).
    pub name: Option<String>,
    pub ty: String,
}

pub struct Sig {
    pub params: Vec<Param>,
    pub ret: String,
}

/// Visits each top-level `sep`-delimited slice of `s` outside brackets and string/template literals.
fn for_each_top_part<'a>(s: &'a str, sep: char, mut visit: impl FnMut(&'a str)) {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    if sep.is_ascii() {
        let sep_b = sep as u8;
        let bytes = s.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            match (quote, b) {
                (Some(q), ch) if ch == q => quote = None,
                (None, b'"' | b'`') => quote = Some(b),
                (None, b'(' | b'{' | b'<' | b'[') => depth += 1,
                (None, b')' | b'}' | b']') => depth -= 1,
                // `->` and `=>` are not closing brackets.
                (None, b'>') if i > 0 && bytes[i - 1] != b'-' && bytes[i - 1] != b'=' => depth -= 1,
                _ => {}
            }
            if b == sep_b && depth == 0 && quote.is_none() {
                visit(s[start..i].trim());
                start = i + 1;
            }
        }
    } else {
        let mut prev = None;
        for (i, c) in s.char_indices() {
            match (quote, c) {
                (Some(q), ch) if ch == char::from(q) => quote = None,
                (None, '"') => quote = Some(b'"'),
                (None, '`') => quote = Some(b'`'),
                (None, '(' | '{' | '<' | '[') => depth += 1,
                (None, ')' | '}' | ']') => depth -= 1,
                // `->` and `=>` are not closing brackets.
                (None, '>') if prev.is_some_and(|p| p != '-' && p != '=') => depth -= 1,
                _ => {}
            }
            if c == sep && depth == 0 && quote.is_none() {
                visit(s[start..i].trim());
                start = i + c.len_utf8();
            }
            prev = Some(c);
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        visit(tail);
    }
}

fn has_multiple_top_parts(s: &str, sep: char) -> bool {
    let mut count = 0usize;
    for_each_top_part(s, sep, |_| count += 1);
    count > 1
}

/// Splits `s` on `sep` outside brackets and string/template literals.
pub fn split_top(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    for_each_top_part(s, sep, |part| parts.push(part.to_owned()));
    parts
}

/// The index of the bracket that closes the one at `open`.
fn closing(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    for (offset, &b) in s.as_bytes().get(open..)?.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        if b == b'"' || b == b'`' {
            quote = Some(b);
            continue;
        }
        match b {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn parse_sig(sig: &str) -> Result<Sig, String> {
    let sig = sig.trim();
    if !sig.starts_with('(') {
        return Err(format!("signature must start with `(`: {sig}"));
    }
    let close = closing(sig, 0).ok_or_else(|| format!("unbalanced signature: {sig}"))?;
    let rest = sig[close + 1..].trim();
    let ret = rest.strip_prefix("->").ok_or_else(|| format!("signature needs `-> returns`: {sig}"))?.trim().to_owned();
    let mut params = Vec::new();
    for_each_top_part(&sig[1..close], ',', |p| {
        let param = match p.split_once(':') {
            Some((name, ty)) if !name.contains(['(', '{', '"', '.']) => Param { name: Some(name.trim().to_owned()), ty: ty.trim().to_owned() },
            _ => Param { name: None, ty: p.to_owned() },
        };
        params.push(param);
    });
    Ok(Sig { params, ret })
}

/// Strips one or more layers of wrapping parentheses: `((a) -> b)` is `(a) -> b`.
pub fn unwrap_parens(ty: &str) -> &str {
    let ty = ty.trim();
    if ty.starts_with('(') && closing(ty, 0) == Some(ty.len() - 1) {
        return unwrap_parens(&ty[1..ty.len() - 1]);
    }
    ty
}

/// `T?` is (`T`, true). Does not strip `?` from the return type of a bare function `(a) -> R?`.
pub fn strip_optional(ty: &str) -> (&str, bool) {
    let ty = ty.trim();
    if is_function_raw(ty) {
        return (ty, false);
    }
    match ty.strip_suffix('?') {
        Some(inner) => (unwrap_parens(inner), true),
        None => (ty, false),
    }
}

/// True when `ty` itself is `(params) -> ret` (not wrapped in outer parens or `?`).
pub fn is_function_raw(ty: &str) -> bool {
    let ty = ty.trim();
    ty.starts_with('(') && closing(ty, 0).is_some_and(|c| ty[c + 1..].trim_start().starts_with("->"))
}

pub fn is_function(ty: &str) -> bool {
    let inner = unwrap_parens(strip_optional(ty).0);
    is_function_raw(inner)
}

/// The named types a type string refers to, without parameter names or string/template literals.
pub fn identifiers(ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut quote: Option<u8> = None;
    let bytes = ty.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'`' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let tail = &ty[i..];
            let next = tail.trim_start().as_bytes().first().copied();
            let pack = tail.starts_with("...");
            if next != Some(b':') && !pack {
                out.push(ty[start..i].to_owned());
            }
            continue;
        }
        i += 1;
    }
    out
}

/// True when a rendered TS type has a top-level arrow `=>`.
fn has_top_arrow(ts: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let bytes = ts.as_bytes();
    for i in 0..bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'`' => quote = Some(b),
            b'(' | b'{' | b'[' | b'<' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b'>' if i > 0 && bytes[i - 1] == b'=' => {
                if depth == 0 {
                    return true;
                }
            }
            b'>' if i == 0 || bytes[i - 1] != b'-' => depth -= 1,
            _ => {}
        }
    }
    false
}

fn needs_union_parens(ts: &str) -> bool {
    has_top_arrow(ts) || has_multiple_top_parts(ts, '&')
}

fn needs_array_parens(ts: &str) -> bool {
    has_top_arrow(ts) || has_multiple_top_parts(ts, '|') || has_multiple_top_parts(ts, '&')
}

/// Maps a parameter name that collides with a JS/TS reserved keyword.
pub fn ts_param_name(name: &str) -> &str {
    match name {
        "default" => "defaultValue",
        other => other,
    }
}

/// Converts a contract generic parameter list (`"T"`, `"T..."`, `"A..., R..."`) to TypeScript.
pub fn ts_generics(generics: Option<&str>, default_any_pack: bool) -> String {
    let Some(g) = generics else { return String::new() };
    let params: Vec<String> = g
        .split(',')
        .map(|raw| {
            let p = raw.trim();
            if let Some(name) = p.strip_suffix("...") {
                if name == "R" {
                    "R = unknown".to_owned()
                } else if default_any_pack {
                    format!("{name} extends unknown[] = any[]")
                } else if name == "T" {
                    "T extends unknown[] = []".to_owned()
                } else {
                    format!("{name} extends unknown[]")
                }
            } else {
                p.to_owned()
            }
        })
        .collect();
    format!("<{}>", params.join(", "))
}

/// Converts a signal payload list (`"()"`, `"string"`, `"ProcessStream, string"`, `"T..."`)
/// to the tuple type argument of `Signal<...>` / `ScriptSignal<...>`.
pub fn ts_signal_payload(payload: &str) -> String {
    let payload = payload.trim();
    if payload.is_empty() || payload == "()" {
        return "[]".to_owned();
    }
    if let Some(pack) = payload.strip_suffix("...") {
        return pack.trim().to_owned();
    }
    let mut items = Vec::new();
    for_each_top_part(payload, ',', |p| items.push(ts_type(p)));
    format!("[{}]", items.join(", "))
}

/// Converts a parsed signature's parameter list into TypeScript parameter syntax.
pub fn ts_params(params: &[Param]) -> String {
    let is_rest = |p: &Param| p.name.is_none() && (p.ty.starts_with("...") || p.ty.ends_with("..."));
    let is_opt = |p: &Param| !is_rest(p) && strip_optional(&p.ty).1;
    params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if p.name.is_none() {
                if let Some(rest) = p.ty.strip_prefix("...") {
                    let elem = ts_type(rest.trim());
                    let arr = if needs_array_parens(&elem) { format!("({elem})[]") } else { format!("{elem}[]") };
                    return format!("...args: {arr}");
                }
                if let Some(pack) = p.ty.strip_suffix("...") {
                    return format!("...args: {}", pack.trim());
                }
            }
            let name = p.name.as_deref().map(ts_param_name).map(str::to_owned).unwrap_or_else(|| format!("arg{i}"));
            let (inner, opt) = strip_optional(&p.ty);
            let trailing_opt = opt && params[i + 1..].iter().all(|q| is_rest(q) || is_opt(q));
            if trailing_opt {
                format!("{name}?: {}", ts_type(inner))
            } else {
                format!("{name}: {}", ts_type(&p.ty))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Converts a signature return type to TypeScript, wrapping yielding methods in `Promise<...>`.
pub fn ts_return(ret: &str, yields: bool, allow_null: bool) -> String {
    let ret = ret.trim();
    let base = if ret == "T..." {
        "T extends [] ? void : T extends [infer Single] ? Single : T".to_owned()
    } else if allow_null {
        let (inner, opt) = strip_optional(ret);
        if opt {
            let converted = ts_type(inner);
            if needs_union_parens(&converted) {
                format!("({converted}) | null | undefined")
            } else {
                format!("{converted} | null | undefined")
            }
        } else {
            ts_type(ret)
        }
    } else {
        let (inner, opt) = strip_optional(ret);
        if opt {
            let converted = ts_type(inner);
            if needs_union_parens(&converted) {
                format!("({converted}) | null")
            } else {
                format!("{converted} | null")
            }
        } else {
            ts_type(ret)
        }
    };
    if yields { format!("Promise<{base}>") } else { base }
}

/// Converts any contract DSL type expression into valid TypeScript.
pub fn ts_type(ty: &str) -> String {
    let ty = ty.trim();
    if ty.is_empty() || ty == "()" {
        return "void".to_owned();
    }
    if is_function_raw(ty)
        && let Ok(s) = parse_sig(ty)
    {
        return format!("({}) => {}", ts_params(&s.params), ts_return(&s.ret, false, true));
    }
    if has_multiple_top_parts(ty, '&') {
        let mut parts = Vec::new();
        for_each_top_part(ty, '&', |p| {
            let t = ts_type(p);
            if has_top_arrow(&t) || has_multiple_top_parts(&t, '|') {
                parts.push(format!("({t})"));
            } else {
                parts.push(t);
            }
        });
        return parts.join(" & ");
    }
    if has_multiple_top_parts(ty, '|') {
        let mut parts = Vec::new();
        for_each_top_part(ty, '|', |p| {
            let t = ts_type(p);
            if needs_union_parens(&t) {
                parts.push(format!("({t})"));
            } else {
                parts.push(t);
            }
        });
        return parts.join(" | ");
    }
    if let Some(inner) = ty.strip_suffix('?') {
        let t = ts_type(unwrap_parens(inner));
        return if needs_union_parens(&t) { format!("({t}) | undefined") } else { format!("{t} | undefined") };
    }
    if ty.starts_with('(') && closing(ty, 0) == Some(ty.len() - 1) {
        return ts_type(&ty[1..ty.len() - 1]);
    }
    if let Some(body) = ty.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        let body = body.trim();
        if body.starts_with('[')
            && let Some(close_br) = closing(body, 0)
            && let Some(val) = body[close_br + 1..].trim_start().strip_prefix(':')
        {
            let key = ts_type(&body[1..close_br]);
            let val = ts_type(val.trim());
            return format!("Record<{key}, {val}>");
        }
        let elem = ts_type(body);
        return if needs_array_parens(&elem) { format!("({elem})[]") } else { format!("{elem}[]") };
    }
    if let Some(lt) = ty.find('<')
        && ty.ends_with('>')
        && ty[..lt].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        let name = &ty[..lt];
        let inner = &ty[lt + 1..ty.len() - 1];
        if name == "Signal" || name == "ScriptSignal" {
            return format!("{name}<{}>", ts_signal_payload(inner));
        }
        let mut args = Vec::new();
        for_each_top_part(inner, ',', |a| args.push(ts_type(a)));
        return format!("{name}<{}>", args.join(", "));
    }
    if ty.starts_with("...") {
        return "any".to_owned();
    }
    if let Some(pack) = ty.strip_suffix("...") {
        return pack.trim().to_owned();
    }
    match ty {
        "integer" => "number".to_owned(),
        "buffer" => "Uint8Array".to_owned(),
        "nil" => "null | undefined".to_owned(),
        other => other.to_owned(),
    }
}
