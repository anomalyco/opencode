// The pane's offer to bring sign-ins, and with them the history, from the browser the person
// already uses (official `import-prompt.tsx:16-265` `SignInOffer`), until they import or decline
// once (`welcomed`). A `bar` sits above a page, where a signed-out site is the reason to import; a
// `card` sits on the new tab page. Once an import brought something, the offer says so in its place
// for 5 s or until closed. Nothing shows where no other browser is installed.

const ui = require("@opencode/ui");

const signins = {};

// `choices.tsx` `profileChoices` / `choiceLabel`: one choice per profile, the browser used last
// first; the profile's name only for a browser with several.
signins.choices = function (sources) {
    const out = [];
    for (const source of sources) {
        for (const profile of source.profiles) {
            out.push({
                sourceId: source.id,
                sourceName: source.name,
                profileId: profile.id,
                label: source.profiles.length > 1 ? `${source.name} · ${profile.name}` : source.name,
                profileName: source.profiles.length > 1 ? profile.name : null,
            });
        }
    }
    return out;
};

const BODY = Object.freeze({ size: 13, weight: "regular", lineHeight: 16, color: "text-base", wrap: true });
const NAME = Object.freeze({ size: 13, weight: "medium", lineHeight: 16, color: "text-base", truncate: true });

// Exact multiples of `RESIZE_BUCKET_PX` (32 pt in `panels.rs`) so active divider drags switch
// before a single row runs tight (~192 pt fixed chrome for icon, padding, gaps, and buttons, plus
// room for localized "Import" labels or the loading spinner and readable wrapped text).
const BAR_STACK_W = 384;
// Below this pane width, align stacked actions flush with the left padding so longer localized
// labels + spinner + menu trigger keep the full inner width.
const BAR_FLUSH_ACTIONS_W = 224;

function isNarrow(width) {
    return typeof width === "number" && width > 0 && width < BAR_STACK_W;
}

// `choices.tsx` `Glyph`: the browser's own icon at 20 (16 in a menu), or the muted globe.
function glyph(env, sourceId) {
    const fallback = ui.row({ w: 20, h: 20, center: true, shrink: false }, [
        ui.icon("outline-globe", { size: 16, color: "icon-weak" }),
    ]);
    const image = sourceId ? env.icon(sourceId) : null;
    if (image != null) {
        return ui.image({ image, w: 20, h: 20, fit: "contain", shrink: false }, fallback);
    }
    return fallback;
}

function messageText(message, props) {
    const style = {
        ...BODY,
        ...props,
        role: message.error ? "alert" : "status",
        color: message.error ? "status-danger" : "text-base",
    };
    return ui.text(message.text, style);
}

// Clip horizontal overflow from unbroken tokens (e.g. long profile names) without painting over
// adjacent controls, while keeping vertical padding so 13/16 descenders stay unclipped.
function textSlot(node, pt, pb) {
    return ui.col({ grow: 1, shrink: true, minW: 0, pt, pb, clip: true }, [node]);
}

// The bar's frame (`border-b-[0.5px] border-v2-border-border-muted bg-layer-01 px-3 py-2`) or the
// card's (`rounded-[8px] inset 0.5 border-muted`, inside a 608 column 48 from the top).
function frame(variant, key, role, label, children, opts) {
    const row = ui.row({
        key,
        role: role ?? undefined,
        label: label ?? undefined,
        w: "full",
        minW: 0,
        gap: opts && opts.gap != null ? opts.gap : 12,
        px: 12,
        py: 8,
        align: opts && opts.align ? opts.align : "center",
        fill: "surface-1",
        clip: variant === "bar",
        radius: variant === "card" ? 8 : undefined,
        border: variant === "card" ? "border-weak" : undefined,
        borderWidth: variant === "card" ? 0.5 : undefined,
    }, children);
    if (variant === "card") {
        return ui.col({ w: "full", maxW: 608, px: 24, pt: 48 }, [row]);
    }
    return ui.col({ w: "full", minW: 0, shrink: false }, [row, ui.divider({ color: "border-weak" })]);
}

function closeButton(env, view, key, label, press) {
    return ui.iconButton({
        key,
        icon: "close",
        variant: "ghost-muted",
        size: "large",
        label,
        help: label,
        helpSide: "top",
        shrink: false,
        onPress: () => {
            press();
        },
    });
}

// `import-prompt.tsx:103-130`: what the import brought, with the browser's icon and a check.
function confirmation(env, view, variant, done, width) {
    const narrow = isNarrow(width);
    const words = ui.text(done.text, BODY, { w: "full", minW: 0 });
    const close = closeButton(env, view, "browser-signins-close", env.I18n.T("common.close"), env.close);
    if (narrow) {
        return frame(variant, "browser-signins", "status", null, [
            ui.box({ mt: 4, shrink: false }, [glyph(env, done.choice ? done.choice.sourceId : null)]),
            ui.box({ mt: 6, shrink: false }, [ui.icon("check", { size: 16, color: "status-success", shrink: false })]),
            textSlot(words, 6, 2),
            close,
        ], { gap: 8, align: "start" });
    }
    return frame(variant, "browser-signins", "status", null, [
        glyph(env, done.choice ? done.choice.sourceId : null),
        ui.icon("check", { size: 16, color: "status-success", shrink: false }),
        textSlot(words, 2, 2),
        close,
    ]);
}

// `import-prompt.tsx:186-261`: the browser used last, Import, the other browsers, Choose sites to
// import and more in a menu, and Not now.
function bar(env, view, choices, width) {
    const first = choices[0];
    const message = env.message();
    const blocked = env.blocked();
    const menuKey = "browser-signins-more";
    const words = message != null
        ? messageText(message, { w: "full", minW: 0 })
        : ui.text(env.I18n.T("signins.bar", { browser: first.label }), BODY, { w: "full", minW: 0 });
    const importBtn = ui.button({
        key: "browser-signins-import",
        text: env.I18n.T("signins.action"),
        size: "small",
        variant: "contrast",
        disabled: blocked,
        loading: env.importing(first),
        shrink: false,
        onPress: () => {
            env.run(first);
        },
    });
    const moreBtn = ui.iconButton({
        key: menuKey,
        icon: "outline-chevron-down",
        variant: "ghost-muted",
        size: "large",
        label: env.I18n.T("signins.other"),
        help: env.I18n.T("signins.other"),
        helpSide: "top",
        menuTrigger: true,
        shrink: false,
        onPress: async () => {
            const items = [];
            for (let i = 1; i < choices.length; i++) {
                items.push({ id: `choice-${i}`, title: choices[i].label, enabled: !blocked });
            }
            if (choices.length > 1) {
                items.push({ kind: "separator" });
            }
            items.push({ id: "choose", title: env.I18n.T("signins.choose"), enabled: !blocked });
            items.push({ id: "more", title: env.I18n.T("signins.more") });
            const picked = await env.Menu.OpenAsync({ anchorKey: menuKey, items, label: env.I18n.T("signins.other"), align: "end", width: 220 });
            if (picked === "choose") {
                env.choose(first);
            } else if (picked === "more") {
                env.more();
            } else if (picked != null) {
                const m = /^choice-(\d+)$/.exec(picked);
                const index = m ? Number(m[1]) : -1;
                const choice = index >= 0 && index < choices.length ? choices[index] : null;
                if (choice) {
                    env.run(choice);
                }
            }
        },
    });
    const dismissBtn = closeButton(env, view, "browser-signins-dismiss", env.I18n.T("signins.dismiss"), env.decline);

    // Narrow panes stack the offer into a top icon+text+close row (keeping close pinned top-right)
    // and an action row below so copy never collides with Import or clips close off the right edge.
    if (isNarrow(width)) {
        const actionsIndent = width < BAR_FLUSH_ACTIONS_W ? 0 : 28;
        const stacked = ui.col({
            key: "browser-signins",
            label: env.I18n.T("signins.title"),
            w: "full",
            minW: 0,
            px: 12,
            py: 8,
            gap: 8,
            fill: "surface-1",
            clip: true,
        }, [
            ui.row({ w: "full", minW: 0, gap: 8, align: "start" }, [
                ui.box({ mt: 4, shrink: false }, [glyph(env, first.sourceId)]),
                textSlot(words, 6, 2),
                dismissBtn,
            ]),
            ui.row({ w: "full", minW: 0, pl: actionsIndent, gap: 4, align: "center", wrap: true }, [
                importBtn,
                moreBtn,
            ]),
        ]);
        return ui.col({ w: "full", minW: 0, shrink: false }, [stacked, ui.divider({ color: "border-weak" })]);
    }

    return frame("bar", "browser-signins", null, env.I18n.T("signins.title"), [
        glyph(env, first.sourceId),
        textSlot(words, 2, 2),
        ui.row({ gap: 4, align: "center", shrink: false }, [importBtn, moreBtn, dismissBtn]),
    ]);
}

// `import-prompt.tsx:138-184`: every browser profile as a row with its own Import, then Choose
// sites to import (for the browser used last), Not now and More import options.
function card(env, view, choices) {
    const blocked = env.blocked();
    const rows = [];
    for (let i = 0; i < choices.length; i++) {
        const choice = choices[i];
        rows.push(ui.row({ key: `browser-signins-choice-${i}`, w: "full", h: 44, gap: 12, align: "center" }, [
            glyph(env, choice.sourceId),
            ui.text(choice.label, NAME, { grow: 1, shrink: true, minW: 0 }),
            ui.button({
                key: `browser-signins-choice-btn-${i}`,
                text: env.I18n.T("signins.action"),
                size: "small",
                variant: "neutral",
                disabled: blocked,
                loading: env.importing(choice),
                shrink: false,
                onPress: () => {
                    env.run(choice);
                },
            }),
        ]));
        if (i < choices.length - 1) {
            rows.push(ui.divider({ color: "border-base" }));
        }
    }
    const items = [
        ui.text(env.I18n.T("signins.title"), NAME),
        ui.col({ w: "full", px: 12, radius: 8, fill: "surface-1", border: "border-weak", borderWidth: 0.5 }, rows),
    ];
    const message = env.message();
    if (message != null) {
        items.push(messageText(message, { lineHeight: 20 }));
    }
    items.push(ui.row({ w: "full", gap: 4, align: "center", wrap: true }, [
        ui.button({
            key: "browser-signins-choose",
            text: env.I18n.T("signins.choose"),
            size: "small",
            variant: "ghost",
            disabled: blocked,
            onPress: () => {
                env.choose(choices[0]);
            },
        }),
        ui.button({
            key: "browser-signins-decline",
            text: env.I18n.T("signins.dismiss"),
            size: "small",
            variant: "ghost",
            onPress: () => {
                env.decline();
            },
        }),
        ui.button({
            key: "browser-signins-settings",
            text: env.I18n.T("signins.more"),
            size: "small",
            variant: "ghost-muted",
            onPress: () => {
                env.more();
            },
        }),
    ]));
    return ui.col({ key: "browser-signins", role: "region", label: env.I18n.T("signins.title"), w: "full", maxW: 608, px: 24, pt: 48, gap: 12 }, items);
}

// The offer, its confirmation, or nothing (no other browser, or declined / already imported).
signins.render = function (env, view, variant, offering, width) {
    const done = env.confirmed();
    if (done != null) {
        return confirmation(env, view, variant, done, width);
    }
    if (!offering) {
        return null;
    }
    const choices = env.choices();
    if (choices.length === 0) {
        return null;
    }
    return variant === "bar" ? bar(env, view, choices, width) : card(env, view, choices);
};

module.exports = signins;
