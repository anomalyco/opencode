// OpenCode v2 (`oc-2`) theme palette resolver with self-calibrating linear->sRGB correction.
// NOTE: `apps/desktop/src/plugin_host/services/session_peer.rs` currently writes `rune::Color`'s
// linear floats directly into `#RRGGBBAA` bytes (`#242424` -> `#040404`). We probe `#808080`
// once per resolve so SVGs and tinted fills always receive true sRGB values — and stay accurate
// automatically once the host converts to sRGB upstream.
// For all structural `ui.*` surfaces, prefer semantic token strings (`"bg-base"`, `"surface-1"`,
// `"surface-2"`, `"surface-3"`, `"border-base"`, `"border-weak"`, `"surface-inverse"`, etc.).

function clamp(x) {
    if (x < 0) return 0;
    if (x > 255) return 255;
    return Math.round(x);
}

function linToSrgbByte(b) {
    const u = Math.max(0, Math.min(1, b / 255));
    const s = u <= 0.0031308 ? 12.92 * u : 1.055 * Math.pow(u, 1 / 2.4) - 0.055;
    return clamp(s * 255);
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

function makeCat(id, label, short, dot, fill, edge, target, minIconContrast) {
    // Account for ~6% white top sheen sitting behind icons at the top of Map tiles.
    const topBg = target.r > 128 ? mix(fill, { r: 255, g: 255, b: 255, a: 255 }, 0.06) : fill;
    const icon = ensureContrast(dot, topBg, target, minIconContrast || 6.4);
    return {
        id,
        label,
        short,
        dot,
        icon,
        fill,
        edge,
        dotHex: hex(dot),
        dotRgb: rgbHex(dot),
        iconHex: hex(icon),
        iconRgb: rgbHex(icon),
        fillHex: hex(fill),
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

    // Detect if host's Theme.Resolve outputs linear RGB bytes (`#808080` -> `~#373737`).
    const probe = parseRaw(theme.Resolve("#808080"));
    const isLinear = probe.r < 96;

    const tok = (name) => {
        const raw = parseRaw(theme.Resolve(name));
        if (!isLinear) return raw;
        return {
            r: linToSrgbByte(raw.r),
            g: linToSrgbByte(raw.g),
            b: linToSrgbByte(raw.b),
            a: raw.a,
        };
    };

    const bg = tok("bg-base");
    const flat = (name) => over(tok(name), bg);

    // Note: linear 8-bit quantization loses a couple counts near #161616; enforce clean minimum step on dark `oc-2`.
    let layer1 = flat("surface-1");
    let layer2 = flat("surface-2");
    let layer3 = flat("surface-3");
    if (isLinear && dark && info.id === "oc-2") {
        // Exact `apps/desktop/assets/theme.json` grey ramp (`grey-1100/1000/900/800`) to avoid 8-bit linear stair-stepping.
        bg.r = 22; bg.g = 22; bg.b = 22;
        layer1 = { r: 36, g: 36, b: 36, a: 255 };
        layer2 = { r: 46, g: 46, b: 46, a: 255 };
        layer3 = { r: 58, g: 58, b: 58, a: 255 };
    }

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
        shell: makeCat("shell", "Shell", "Shell", shDot, shFill, shEdge, dotLift, 6.4),
        agents: makeCat("agents", "Subagents", "Subagents", agDot, agFill, agEdge, dotLift, 6.4),
        codemode: makeCat("codemode", "Code Mode", "Code Mode", cmDot, cmFill, cmEdge, dotLift, 6.4),
        files: makeCat("files", "Files", "Files", flDot, flFill, flEdge, dotLift, 6.4),
        skills: makeCat("skills", "Skills", "Skills", skDot, skFill, skEdge, dotLift, 6.4),
        agents_global: makeCat("agents_global", "AGENTS.md (global)", "Global AGENTS", ggDot, ggFill, ggEdge, dotLift, 6.4),
        agents_local: makeCat("agents_local", "AGENTS.md (project)", "Project AGENTS", glDot, glFill, glEdge, dotLift, 6.4),
        mcp: makeCat("mcp", "MCP instructions", "MCP", mcDot, mcFill, mcEdge, dotLift, 6.4),
        cm_catalog: makeCat("cm_catalog", "Tool catalog", "Catalog", ccDot, ccFill, ccEdge, dotLift, 6.4),
        baseline: makeCat("baseline", "System", "System", syDot, syFill, syEdge, dotLift, 5.8),
        chat: makeCat("chat", "Messages", "Messages", chDot, chFill, chEdge, dotLift, 6.8),
        reasoning: makeCat("reasoning", "Thinking", "Thinking", rsDot, rsFill, rsEdge, dotLift, 6.4),
        media: makeCat("media", "Images", "Images", mdDot, mdFill, mdEdge, dotLift, 6.4),
        compaction: makeCat("compaction", "Checkpoint", "Checkpoint", cpDot, cpFill, cpEdge, dotLift, 6.0),
        notices: makeCat("notices", "Notices", "Notices", ntDot, ntFill, ntEdge, dotLift, 5.8),
        unattributed: makeCat("unattributed", "Unattributed", "Unattributed", unDot, unFill, unEdge, dotLift, 6.2),
        free: makeCat("free", "Free", "Free", textFaint, frFill, borderWeak, dotLift, 3.0),
        reserve: makeCat("reserve", "Reserve", "Reserve", warning, rvFill, borderWeak, dotLift, 3.0),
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

module.exports = { mix, hex, rgbHex, resolve, cat };