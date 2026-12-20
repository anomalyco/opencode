// OpenCode v2 (`oc-2`) theme palette resolver (`Theme.Resolve` returns sRGB `#RRGGBBAA` hex).
// For all structural `ui.*` surfaces, prefer semantic token strings (`"bg-base"`, `"surface-1"`,
// `"surface-2"`, `"surface-3"`, `"border-base"`, `"border-weak"`, `"surface-inverse"`, etc.).

function clamp(x) {
    if (x < 0) return 0;
    if (x > 255) return 255;
    return Math.round(x);
}

function parseRaw(hex) {
    if (typeof hex !== "string") return { r: 128, g: 128, b: 128, a: 255 };
    const s = hex.startsWith("#") ? hex.slice(1) : hex;
    if (s.length === 6) {
        return {
            r: parseInt(s.slice(0, 2), 16) || 0,
            g: parseInt(s.slice(2, 4), 16) || 0,
            b: parseInt(s.slice(4, 6), 16) || 0,
            a: 255,
        };
    }
    if (s.length >= 8) {
        return {
            r: parseInt(s.slice(0, 2), 16) || 0,
            g: parseInt(s.slice(2, 4), 16) || 0,
            b: parseInt(s.slice(4, 6), 16) || 0,
            a: parseInt(s.slice(6, 8), 16),
        };
    }
    return { r: 128, g: 128, b: 128, a: 255 };
}

function over(fg, bg) {
    const a = (Number.isFinite(fg.a) ? fg.a : 255) / 255;
    const inv = 1 - a;
    return {
        r: clamp(fg.r * a + bg.r * inv),
        g: clamp(fg.g * a + bg.g * inv),
        b: clamp(fg.b * a + bg.b * inv),
        a: 255,
    };
}

function mix(a, b, t) {
    const u = Math.max(0, Math.min(1, t));
    const inv = 1 - u;
    return {
        r: clamp(a.r * inv + b.r * u),
        g: clamp(a.g * inv + b.g * u),
        b: clamp(a.b * inv + b.b * u),
        a: 255,
    };
}

function h2(n) {
    const s = clamp(n).toString(16);
    return s.length < 2 ? "0" + s : s;
}

function hex(c) {
    return "#" + h2(c.r) + h2(c.g) + h2(c.b) + h2(c.a === undefined ? 255 : c.a);
}

function rgbHex(c) {
    return "#" + h2(c.r) + h2(c.g) + h2(c.b);
}

function srgbLin(b) {
    const u = Math.max(0, Math.min(1, b / 255));
    return u <= 0.04045 ? u / 12.92 : Math.pow((u + 0.055) / 1.055, 2.4);
}

function relLuma(c) {
    return 0.2126 * srgbLin(c.r) + 0.7152 * srgbLin(c.g) + 0.0722 * srgbLin(c.b);
}

function contrastRatio(a, b) {
    const la = relLuma(a), lb = relLuma(b);
    return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}

// Lift `fg` toward `target` (white in dark mode, near-black in light mode) until it meets
// `minRatio` against `bg` (including tile top sheen), keeping category hue tint uniform!
function ensureContrast(fg, bg, target, minRatio) {
    if (contrastRatio(fg, bg) >= minRatio) return fg;
    let lo = 0, hi = 1, best = target;
    for (let i = 0; i < 10; i++) {
        const mid = (lo + hi) * 0.5;
        const cand = mix(fg, target, mid);
        if (contrastRatio(cand, bg) >= minRatio) { best = cand; hi = mid; }
        else lo = mid;
    }
    return best;
}

function makeCat(id, labelKey, shortKey, dot, fill, edge, target, minIconContrast, trayBg) {
    // Account for ~6% white top sheen sitting behind icons at the top of Map tiles.
    const topBg = target.r > 128 ? mix(fill, { r: 255, g: 255, b: 255, a: 255 }, 0.06) : fill;
    const icon = ensureContrast(dot, topBg, target, minIconContrast || 6.4);
    const fillDimHover = mix(trayBg, fill, 0.62);
    const fillDimSel = mix(trayBg, fill, 0.42);
    return {
        id,
        labelKey,
        shortKey,
        dot,
        icon,
        fill,
        edge,
        dotHex: hex(dot),
        dotRgb: rgbHex(dot),
        iconHex: hex(icon),
        iconRgb: rgbHex(icon),
        fillHex: hex(fill),
        fillDimHoverHex: hex(fillDimHover),
        fillDimSelHex: hex(fillDimSel),
        fillRgb: rgbHex(fill),
        edgeHex: hex(edge),
        edgeRgb: rgbHex(edge),
    };
}

let cached = null;

function resolve(theme) {
    const info = theme.Current();
    const dark = theme.IsDark();
    const key = `${info.id}:${dark}`;
    if (cached && cached.key === key) return cached;

    const tok = (name) => parseRaw(theme.Resolve(name));

    const bg = tok("bg-base");
    const flat = (name) => over(tok(name), bg);

    const layer1 = flat("surface-1");
    const layer2 = flat("surface-2");
    const layer3 = flat("surface-3");

    const borderWeak = flat("border-weak");
    const borderBase = flat("border-base");
    const textStrong = flat("text-chrome");
    const textMuted = flat("text-muted");
    const textFaint = flat("text-faint");
    const accent = flat("accent");
    const warning = flat("status-warning");
    const danger = flat("status-danger");
    const success = flat("status-success");
    const infoCol = flat("status-info");

    const avBlue = flat("avatar-blue");
    const avCyan = flat("avatar-cyan");
    const avPurple = flat("avatar-purple");
    const avPink = flat("avatar-pink");
    const avOrange = flat("avatar-orange");
    const avYellow = flat("avatar-yellow");

    // Restrained Swiss / OpenCode v2 tinting: true warm charcoal base (`layer1`/`layer2`)
    // kissed with gentle desaturated theme pigment — never neon, never pitch black.
    const dotLift = dark ? textStrong : { r: 22, g: 22, b: 22, a: 255 };
    function tone(seed, lift, wash) {
        const dot = mix(seed, dotLift, dark ? lift : lift * 0.25);
        const base = dark ? mix(layer1, layer2, 0.45) : layer1;
        const fill = mix(base, dot, dark ? wash : wash * 0.7);
        const edge = mix(borderBase, dot, dark ? 0.20 : 0.18);
        return [dot, fill, edge];
    }

    // Harmonious, quiet OpenCode v2 tokens:
    const [shDot, shFill, shEdge] = tone(success, 0.10, 0.13);
    const [agDot, agFill, agEdge] = tone(avPurple, 0.42, 0.14);
    const [cmDot, cmFill, cmEdge] = tone(mix(textMuted, infoCol, 0.35), 0.12, 0.11);
    const [flDot, flFill, flEdge] = tone(infoCol, 0.12, 0.13);
    const [skDot, skFill, skEdge] = tone(avPink, 0.42, 0.15);
    const [ggDot, ggFill, ggEdge] = tone(avOrange, 0.38, 0.15);
    const [glDot, glFill, glEdge] = tone(avYellow, 0.34, 0.14);
    const [mcDot, mcFill, mcEdge] = tone(avCyan, 0.40, 0.14);
    const [ccDot, ccFill, ccEdge] = tone(avBlue, 0.40, 0.13);
    const [mdDot, mdFill, mdEdge] = tone(avOrange, 0.28, 0.12);
    const [cpDot, cpFill, cpEdge] = tone(mix(textMuted, avCyan, 0.22), 0.20, 0.10);
    const [ntDot, ntFill, ntEdge] = tone(mix(textFaint, textMuted, 0.5), 0.15, 0.08);

    const chDot = mix(textStrong, textMuted, 0.35);
    const chFill = mix(layer2, textStrong, dark ? 0.08 : 0.06);
    const chEdge = borderBase;

    const rsDot = mix(warning, dotLift, dark ? 0.25 : 0.10);
    const rsFill = mix(dark ? layer1 : layer1, warning, dark ? 0.12 : 0.09);
    const rsEdge = borderWeak;

    const syDot = textFaint;
    const syFill = layer2;
    const syEdge = borderWeak;

    const unDot = textFaint;
    const unFill = dark ? mix(bg, layer1, 0.85) : mix(bg, layer1, 0.65);
    const unEdge = borderWeak;

    const frFill = dark ? { r: 34, g: 34, b: 34, a: 255 } : mix(bg, layer2, 0.65);
    const rvFill = mix(frFill, warning, dark ? 0.10 : 0.12);

    // Keep tile fills slightly darker & crisper on dark oc-2 so lifted tinted icons pop cleanly across every hue.
    const cats = {
        shell: makeCat("shell", "category.shell", "category.shell", shDot, shFill, shEdge, dotLift, 6.4, layer1),
        agents: makeCat("agents", "category.subagents", "category.subagents", agDot, agFill, agEdge, dotLift, 6.4, layer1),
        codemode: makeCat("codemode", "category.codeMode", "category.codeMode", cmDot, cmFill, cmEdge, dotLift, 6.4, layer1),
        files: makeCat("files", "category.files", "category.files", flDot, flFill, flEdge, dotLift, 6.4, layer1),
        skills: makeCat("skills", "category.skills", "category.skills", skDot, skFill, skEdge, dotLift, 6.4, layer1),
        agents_global: makeCat("agents_global", "category.agentsGlobal", "category.agentsGlobalShort", ggDot, ggFill, ggEdge, dotLift, 6.4, layer1),
        agents_local: makeCat("agents_local", "category.agentsLocal", "category.agentsLocalShort", glDot, glFill, glEdge, dotLift, 6.4, layer1),
        mcp: makeCat("mcp", "category.mcp", "category.mcpShort", mcDot, mcFill, mcEdge, dotLift, 6.4, layer1),
        cm_catalog: makeCat("cm_catalog", "category.toolCatalog", "category.toolCatalogShort", ccDot, ccFill, ccEdge, dotLift, 6.4, layer1),
        baseline: makeCat("baseline", "category.system", "category.system", syDot, syFill, syEdge, dotLift, 5.8, layer1),
        chat: makeCat("chat", "category.messages", "category.messages", chDot, chFill, chEdge, dotLift, 6.8, layer1),
        reasoning: makeCat("reasoning", "category.thinking", "category.thinking", rsDot, rsFill, rsEdge, dotLift, 6.4, layer1),
        media: makeCat("media", "category.images", "category.images", mdDot, mdFill, mdEdge, dotLift, 6.4, layer1),
        compaction: makeCat("compaction", "category.checkpoint", "category.checkpoint", cpDot, cpFill, cpEdge, dotLift, 6.0, layer1),
        notices: makeCat("notices", "category.notices", "category.notices", ntDot, ntFill, ntEdge, dotLift, 5.8, layer1),
        unattributed: makeCat("unattributed", "category.unattributed", "category.unattributed", unDot, unFill, unEdge, dotLift, 6.2, layer1),
        free: makeCat("free", "category.free", "category.free", textFaint, frFill, borderWeak, dotLift, 3.0, layer1),
        reserve: makeCat("reserve", "category.reserve", "category.reserve", warning, rvFill, borderWeak, dotLift, 3.0, layer1),
    };

    cached = {
        key,
        dark,
        bg,
        layer1,
        layer2,
        layer3,
        borderWeak,
        borderBase,
        textStrong,
        textMuted,
        textFaint,
        accent,
        warning,
        danger,
        info: infoCol,
        bgRgb: rgbHex(bg),
        layer1Rgb: rgbHex(layer1),
        layer2Rgb: rgbHex(layer2),
        layer3Rgb: rgbHex(layer3),
        borderWeakRgb: rgbHex(borderWeak),
        borderBaseRgb: rgbHex(borderBase),
        borderDimHoverHex: hex(mix(layer1, borderBase, 0.62)),
        borderDimSelHex: hex(mix(layer1, borderBase, 0.42)),
        trackDimHoverHex: hex(mix(bg, layer3, 0.70)),
        trackDimSelHex: hex(mix(bg, layer3, 0.54)),
        trackDimOtherHex: hex(mix(bg, layer3, 0.52)),
        textStrongRgb: rgbHex(textStrong),
        textMutedRgb: rgbHex(textMuted),
        textFaintRgb: rgbHex(textFaint),
        accentRgb: rgbHex(accent),
        warningRgb: rgbHex(warning),
        infoRgb: rgbHex(infoCol),
        cats,
    };
    return cached;
}

function cat(pal, id) {
    return pal.cats[id] || pal.cats.unattributed;
}

function catLabel(env, entry) {
    return env.I18n.T(entry.labelKey);
}

function catShort(env, entry) {
    return env.I18n.T(entry.shortKey);
}

module.exports = { mix, hex, rgbHex, resolve, cat, catLabel, catShort };