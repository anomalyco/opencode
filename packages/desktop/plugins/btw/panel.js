// A side question's tab (`panel.tsx`): the question as a prompt with its agent, model and time,
// then Working while it runs, the answer as a reply with Copy and its agent, model and duration,
// or why it failed with Retry. Its label in the strip is the question beside the comment icon.

const ui = require("@opencode/ui");
const machine = require("./machine");
const picker = require("./picker");

const panel = {};

// `md:max-w-session`: the timeline's width.
const SESSION_W = 744;
// A prompt bubble's widest (`min(82%, 64ch)` at 14 pt Inter, as the timeline's).
const BUBBLE_MAX = 565;

function capitalize(s) {
    if (s == null || s === "") {
        return "";
    }
    return s.slice(0, 1).toUpperCase() + s.slice(1);
}

// The model's name in the catalog (else its id), with a variant other than default after it.
function modelLabel(env, m) {
    if (m == null) {
        return "";
    }
    const name = env.Models.Get(m.providerID, m.id).modelName || m.id;
    if (m.variant == null || m.variant === "" || m.variant === "default") {
        return name;
    }
    return env.I18n.T("modelVariant", { model: name, variant: capitalize(m.variant) });
}

const LABEL_ICON = Object.freeze({ size: 16, color: "text-muted" });
const LABEL_TEXT = Object.freeze({
    size: 13,
    weight: "regular",
    lineHeight: 20,
    color: "text-muted",
    truncate: true,
    shrink: true,
    minW: 0,
});

panel.label = function (env, view, props) {
    const id = props.instance ?? "";
    const session = env.owner(props.sessionId, id);
    const title =
        machine.tab(env.state, env.saved(session), session, id) ??
        env.I18n.T("tab.title");
    // A label of its own keeps the trigger's ink, selected or not (`flex items-center gap-1.5`).
    const unread = env.unread(session, id);
    return view.Memo(`btw-label-${id}`, unread ? `${title}\n` : title, () => {
        const children = [
            ui.icon("comment", LABEL_ICON),
            ui.text(title, LABEL_TEXT),
        ];
        if (unread) {
            // `size-1.5 shrink-0 rounded-full bg-v2-state-fg-info`, named for a reader.
            children.push(
                ui.box({
                    role: "img",
                    label: env.I18n.T("tab.unread"),
                    w: 6,
                    h: 6,
                    radius: 3,
                    fill: "status-info",
                })
            );
        }
        return ui.row({ shrink: true, minW: 0, gap: 6, align: "center" }, children);
    });
};

// Desktop's `IconButton size="normal" variant="ghost-muted"` with the copy glyph (a check once
// copied) at 14, its tooltip above.
const COPY = Object.freeze({
    role: "button",
    helpSide: "top",
    w: 24,
    h: 24,
    center: true,
    radius: 6,
    hover: "surface-hover",
    press: "surface-press",
    hoverTransition: "instant",
});
const COPY_ICON = Object.freeze({ size: 14, color: "icon-weak" });

// `COPY_FEEDBACK_MS`: how long the check and "Copied" stay after a press.
const COPIED_S = 2;
// Each mark's press, so a press again restarts its time.
const presses = {};

// Marks chat `id`'s `field` Copy as having copied `text` for `COPIED_S` (`createCopyFeedback`).
function markCopied(env, id, field, text) {
    const m = env.copied[id] || {};
    if (field === "question") {
        m.question = text;
    } else {
        m.answer = text;
    }
    env.copied[id] = m;
    const slot = `${id}/${field}`;
    const press = (presses[slot] ?? 0) + 1;
    presses[slot] = press;
    env.refresh();
    task.delay(COPIED_S, () => {
        const now = env.copied[id];
        if (presses[slot] !== press || now == null) {
            return;
        }
        if (field === "question") {
            now.question = null;
        } else {
            now.answer = null;
        }
        env.refresh();
    });
}

function copyButton(key, copied, tip, onPress) {
    // `forceOpen`: "Copied" stays up while the check shows, though the press hid the tooltip.
    return ui.row(COPY, { key, label: tip, help: tip, helpOpen: copied, onPress }, [
        ui.icon(copied ? "check" : "outline-copy", COPY_ICON),
    ]);
}

// Props every use shares, frozen: the host decodes a frozen object once and copies the node.
const META = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 18,
    tracking: 0.05,
    color: "text-faint",
    noWrap: true,
});
const META_CUT = Object.freeze({
    size: 12,
    weight: "regular",
    lineHeight: 18,
    tracking: 0.05,
    color: "text-faint",
    noWrap: true,
    truncate: true,
    shrink: true,
    minW: 0,
});
const QUESTION = Object.freeze({
    size: 14,
    weight: "regular",
    lineHeight: 21,
    color: "text-chrome",
    wrap: true,
    selectable: true,
    // `user-message-text` is `dir="auto"`: a question in Arabic reads from the right.
    dir: "auto",
});

const PROMPT_ROW = Object.freeze({ w: "full", justify: "end" });
// Matches the timeline's user bubble container (`min(82%, 64ch)`, `message-part.css`).
const BUBBLE_SLOT = Object.freeze({ w: "82%", justify: "end" });
const PROMPT = Object.freeze({ w: "full", align: "end", hoverGroup: true });
const BUBBLE = Object.freeze({
    key: "btw-question",
    maxW: BUBBLE_MAX,
    shrink: true,
    px: 12,
    py: 8,
    radius: 10,
    fill: "surface-2",
});
const PROMPT_FOOTER = Object.freeze({
    key: "btw-question-footer",
    w: "full",
    h: 20,
    mt: 8,
    gap: 8,
    align: "center",
    revealOnHover: true,
});
const PROMPT_META = Object.freeze({ key: "btw-question-meta", minW: 0, shrink: true, align: "center" });
const ANSWER = Object.freeze({ key: "btw-answer", w: "full", mt: 24, hoverGroup: true });
const ANSWER_COPY = Object.freeze({ ml: -2 });
const ANSWER_FOOTER = Object.freeze({
    key: "btw-answer-footer",
    h: 20,
    mt: 8,
    gap: 4,
    align: "center",
    revealOnHover: true,
});
const PANEL = Object.freeze({ key: "session-btw-panel", w: "full", h: "full", fill: "bg-base" });
const SCROLL = Object.freeze({
    key: "btw-scroll",
    w: "full",
    grow: 1,
    minH: 0,
    scrollY: true,
    align: "center",
});
const CONTENT = Object.freeze({ key: "btw-content", w: "full", maxW: SESSION_W, px: 24, pt: 24, pb: 32 });
const WORKING = Object.freeze({ key: "btw-working", role: "status", h: 36, pt: 12, align: "center" });
const WORKING_TEXT = Object.freeze({ size: 13, weight: "medium", lineHeight: 16 });

function meta(words, truncate) {
    return ui.text(words, truncate ? META_CUT : META);
}

// The question (`user-message`): its bubble at the end, and under it, while hovered, its agent,
// model and time with Copy message.
function prompt(env, view, id, info, agent, model, stamp) {
    const I18n = env.I18n;
    const marks = env.copied[id];
    const copied = marks != null && marks.question === info.question;
    const parts = [];
    for (const s of [agent, model]) {
        if (s !== "") {
            parts.push(s);
        }
    }
    const userMeta = parts.join("\u00a0\u00b7\u00a0");
    const line = [];
    if (userMeta !== "") {
        line.push(meta(userMeta, true));
    }
    if (userMeta !== "" && stamp !== "") {
        line.push(meta("\u00a0\u00b7\u00a0"));
    }
    if (stamp !== "") {
        line.push(meta(stamp));
    }
    const tip = I18n.T(copied ? "copied" : "copyMessage");
    const question = info.question;
    // Column container lets wrapped text constrain along the cross axis (matching
    // `session-view`'s `user_bubble`), whereas a `row` keeps non-shrinking text on one line.
    return ui.col(PROMPT, { key: `btw-prompt-${id}` }, [
        ui.row(PROMPT_ROW, [
            ui.row(BUBBLE_SLOT, [
                ui.col(BUBBLE, [ui.text(question, QUESTION)]),
            ]),
        ]),
        ui.row(PROMPT_FOOTER, [
            ui.spacer(),
            ui.row(PROMPT_META, line),
            copyButton(
                "btw-copy-question",
                copied,
                tip,
                () => {
                    env.System.CopyText(question);
                    markCopied(env, id, "question", question);
                }
            ),
        ]),
    ]);
}

// The answer (`text-part`): Markdown at 14, and under it, while hovered, Copy answer with its
// agent, model and duration.
function answered(env, view, id, answer, agent, model, duration) {
    const I18n = env.I18n;
    const marks = env.copied[id];
    const copied = marks != null && marks.answer === answer;
    let dur = "";
    if (duration != null && duration >= 0) {
        const total = Math.round(duration / 1000);
        dur =
            total < 60
                ? I18n.T("duration.seconds", { count: I18n.Number(total) })
                : I18n.T("duration.minutesSeconds", {
                      minutes: I18n.Number(Math.floor(total / 60)),
                      seconds: I18n.Number(total % 60),
                  });
    }
    const parts = [];
    for (const s of [agent, model, dur]) {
        if (s !== "") {
            parts.push(s);
        }
    }
    const footer = [
        ui.box(ANSWER_COPY, [
            copyButton(
                "btw-copy-answer",
                copied,
                I18n.T(copied ? "copied" : "copy"),
                () => {
                    env.System.CopyText(answer);
                    markCopied(env, id, "answer", answer);
                }
            ),
        ]),
    ];
    if (parts.length > 0) {
        footer.push(meta(parts.join(" \u00b7 "), true));
    }
    return ui.col(ANSWER, [
        ui.markdown({ source: answer, lineHeight: 25.2, w: "full" }),
        ui.row(ANSWER_FOOTER, footer),
    ]);
}

// Why it failed, and Retry (`flex flex-col items-start gap-3 pt-4`).
function failed(env, view, session, id, failure) {
    const I18n = env.I18n;
    let detail = null;
    if (failure.reason === "empty") {
        detail = I18n.T("error.empty");
    } else if (failure.reason === "error") {
        detail = failure.message;
    }
    const words = [
        ui.text(I18n.T("error"), { size: 13, weight: "regular", lineHeight: 19.5, color: "text-weak" }),
    ];
    if (detail) {
        words.push(
            ui.text(detail, { size: 12, weight: "regular", lineHeight: 18, color: "text-weak", wrap: true })
        );
    }
    return ui.col({ key: "btw-failed", w: "full", gap: 12, pt: 16 }, [
        ui.col({ gap: 4 }, words),
        ui.row({}, [
            ui.button({
                key: "btw-retry",
                text: I18n.T("retry"),
                variant: "outline",
                size: "small",
                onPress: () => {
                    env.retry(session, id);
                },
            }),
        ]),
    ]);
}

function modelPicker(env, session, id, model) {
    const label = env.I18n.T("ui.promptInput.chooseModel");
    const entry = model && env.Models.Get(model.providerID, model.id);
    const provider = model && (entry.providerName || model.providerID);
    const name = model ? entry.modelName || model.id : label;
    const variant = model?.variant && model.variant !== "default" ? picker.effortLabel(model.variant) : "";
    const key = `btw-model-${id}`;
    return ui.row({
        key,
        role: "button",
        label: model ? `${label}: ${provider} / ${name} ${variant}`.trim() : label,
        align: "center",
        gap: 6,
        h: 28,
        pl: 11,
        pr: 7,
        radius: 6,
        hover: "surface-hover",
        shrink: true,
        minW: 0,
        onPress: () => picker.open(env, session, id, key),
    }, [
        ...(provider ? [ui.text(provider, LABEL_TEXT, { color: "text-faint" }), ui.text("/", LABEL_TEXT, { color: "icon-weaker" })] : []),
        ui.text(name, LABEL_TEXT, { color: "text-chrome" }),
        ...(variant ? [ui.text(variant, LABEL_TEXT)] : []),
        ui.icon("chevron-down", { size: 16, color: "icon-weak" }),
    ]);
}

panel.render = function (env, view, props) {
    const id = props.instance ?? "";
    const session = env.owner(props.sessionId, id);
    const [phase, info] = machine.view(env.state, env.saved(session), session, id);
    if (phase.kind === "draft") {
        const editor = phase.editor;
        const label = env.I18n.T("command.title");
        const submit = () => env.submit(session, id, editor.Text());
        return ui.col(PANEL, { align: "center", justify: "end", px: 16, pb: 12 }, [
            ui.col({
                w: "full", maxW: SESSION_W, radius: 10, shadow: "raised",
                fill: env.Theme.IsDark() ? "surface-1" : "bg-base",
            }, [
                ui.col({ w: "full", px: 16, pt: 16, pb: 8, minH: 46, maxH: 180, scrollY: true }, [
                    ui.field({
                        key: `btw-input-${id}`,
                        editor,
                        label,
                        placeholder: label,
                        variant: "bare",
                        multiline: true,
                        dir: "auto",
                        w: "full",
                        onSubmit: submit,
                    }),
                ]),
                ui.row({ w: "full", h: 44, gap: 2, px: 8, align: "center" }, [
                    modelPicker(env, session, id, info.model),
                    ui.spacer(),
                    ui.button({
                        key: `btw-send-${id}`,
                        icon: "arrow-up",
                        variant: "submit",
                        w: 28,
                        // The button keeps a 6 gap for its (empty) words after the 16 icon.
                        pl: 6,
                        pr: 0,
                        label: env.I18n.T("ui.promptInput.send"),
                        disabled: editor.Text().trim() === "",
                        onPress: submit,
                    }),
                ]),
            ]),
        ]);
    }
    const body = [];
    if (info && phase.kind !== "missing") {
        const agent = capitalize(info.agent);
        const model = modelLabel(env, info.model);
        const stamp = info.created != null ? env.I18n.Date(info.created, "time") : "";
        const look = `${env.Theme.Current().id}:${env.Theme.IsDark()}:${env.I18n.Locale().id}`;
        const marks = env.copied[id];
        // The question and the answer are each built again only when what they show changes:
        // copying one keeps the other.
        const asked = marks != null && marks.question === info.question;
        body.push(
            view.Memo(`btw-prompt-${id}`, `${info.question}:${agent}:${model}:${stamp}:${asked}:${look}`, () => {
                return prompt(env, view, id, info, agent, model, stamp);
            })
        );
        if (phase.kind === "running") {
            body.push(ui.row(WORKING, [ui.shimmer(env.I18n.T("working"), WORKING_TEXT)]));
        } else if (phase.kind === "failed") {
            body.push(failed(env, view, session, id, phase.failure));
        } else if (phase.kind === "answered") {
            const answer = phase.answer;
            const duration = phase.duration;
            const took = marks != null && marks.answer === answer;
            body.push(
                view.Memo(`btw-answer-${id}`, `${answer}:${agent}:${model}:${duration}:${took}:${look}`, () => {
                    return answered(env, view, id, answer, agent, model, duration);
                })
            );
        }
    }
    return ui.col(PANEL, [
        ui.col(SCROLL, [
            ui.col(CONTENT, body),
        ]),
    ]);
};

module.exports = panel;
