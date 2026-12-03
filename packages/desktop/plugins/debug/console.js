// The Studio console, as Roblox Studio's Output and command bar: every plugin's `print`, `warn`,
// errors and reloads, newest last, an error as a card with its source location (a link that
// opens the file at that line) and its traceback; the target plugin's live costs; and a command
// bar that runs JS in the target plugin's VM.

const ui = require("@opencode/ui");

const console = {};

const MONO = { size: 11, weight: "regular", lineHeight: 16, mono: true };

function summary(env, lines) {
    let errors = 0;
    for (const l of lines) {
        if (l.level === "error") {
            errors += 1;
        }
    }
    return env.I18n.T("console.summary", {
        lines: env.I18n.T("console.lines", { count: lines.length }),
        errors: env.I18n.T("console.errors", { count: errors }),
    });
}

function card(env, view, n, l) {
    let ink = "text-muted";
    let fill = "surface-1";
    let border = "border-weak";
    if (l.level === "error") {
        ink = "status-danger";
        fill = "surface-1";
        border = "status-danger";
    } else if (l.level === "warn") {
        ink = "status-warning";
    }
    const nl = l.message.indexOf("\n");
    const first = nl === -1 ? l.message : l.message.slice(0, nl);
    const rest = nl === -1 ? "" : l.message.slice(nl + 1);
    const head = [ui.text(l.plugin, { size: 12, weight: "regular", lineHeight: 16, color: ink })];
    if (l.file && l.line != null) {
        const at = `${l.file}:${l.line}`;
        const href = l.href;
        head.push(
            ui.row(
                {
                    key: `plugin-console-at-${n}`,
                    role: href ? "link" : null,
                    label: at,
                    onPress: href
                        ? view.Handler(() => {
                              env.Links.Open({ href });
                          })
                        : null,
                },
                [ui.text(at, { size: 12, weight: "regular", lineHeight: 16, color: "text-interactive" })]
            )
        );
    }
    if (l.count > 1) {
        head.push(
            ui.text(`\u00d7${l.count}`, { size: 12, weight: "regular", lineHeight: 16, color: "text-faint" })
        );
    }
    const body = [
        ui.row({ w: "full", gap: 8, align: "center" }, head),
        ui.text(first, {
            size: 13,
            weight: "regular",
            lineHeight: 18,
            color: "text-strong",
            wrap: true,
            selectable: true,
        }),
    ];
    const trace = rest.replace(/\n\s*\n/g, "\n");
    if (/\S/.test(trace)) {
        body.push(
            ui.text(trace, {
                size: MONO.size,
                weight: MONO.weight,
                lineHeight: MONO.lineHeight,
                mono: true,
                color: "text-faint",
                wrap: true,
                selectable: true,
            })
        );
    }
    return ui.col(
        { key: `plugin-console-${n}`, w: "full", px: 12, py: 8, gap: 4, radius: 6, fill, border },
        body
    );
}

// The target plugin's live costs: its heap, the cost of a render and the memo hit rate.
function costs(env, target) {
    const m = env.Diagnostics.Metrics(target);
    const words = m
        ? env.I18n.T("console.costs", {
              plugin: target,
              kb: env.I18n.Number(Math.round(m.memoryKb)),
              us: env.I18n.Number(Math.round(m.renderUs)),
              hits: env.I18n.Number(m.memoHitRate, { style: "percent" }),
          })
        : env.I18n.T("console.stopped", { plugin: target });
    return ui.text(words, {
        size: MONO.size,
        weight: MONO.weight,
        lineHeight: MONO.lineHeight,
        mono: true,
        color: "text-faint",
        truncate: true,
        shrink: true,
        minW: 0,
    });
}

// Runs the command bar's text in the target plugin and writes the result to the console.
console.submit = function (env, text) {
    const source = (text || "").trim();
    const target = env.state.target;
    if (source === "" || target == null) {
        return;
    }
    env.Console.Log(`> ${source}`);
    const result = env.Console.Eval(target, source);
    if (result.ok) {
        env.Console.Log(result.value ?? "undefined");
    } else if (target === env.own) {
        env.Console.Error(result.error ?? "error");
    }
    env.editor.SetText("");
};

console.render = function (env, view, props) {
    const lines = env.Console.Lines();
    const plugins = env.Diagnostics.Plugins();
    let target = env.state.target;
    if (target == null || !plugins.includes(target)) {
        target = plugins[0] ?? null;
        env.state.target = target;
    }
    const cards = [];
    for (let n = 0; n < lines.length; n++) {
        cards.push(card(env, view, n + 1, lines[n]));
    }
    const head = ui.row({ w: "full", align: "center", gap: 8 }, [
        ui.text(summary(env, lines), { size: 13, weight: "regular", lineHeight: 18, color: "text-faint" }),
        ui.spacer(),
        ui.row(
            {
                key: "plugin-console-clear",
                role: "button",
                label: env.I18n.T("console.clear"),
                h: 24,
                px: 8,
                radius: 4,
                center: true,
                hover: "surface-hover",
                hoverTransition: "instant",
                onPress: view.Handler(() => {
                    env.Console.Clear();
                }),
            },
            [
                ui.text(env.I18n.T("console.clear"), {
                    size: 13,
                    weight: "regular",
                    lineHeight: 18,
                    color: "text-muted",
                }),
            ]
        ),
    ]);
    const bar = [];
    if (target) {
        const current = target;
        bar.push(
            ui.row(
                {
                    key: "plugin-console-target",
                    role: "button",
                    label: env.I18n.T("console.target", { plugin: current }),
                    help: env.I18n.T("console.target.tip"),
                    helpSide: "top",
                    h: 28,
                    px: 8,
                    radius: 6,
                    center: true,
                    border: "border-weak",
                    hover: "surface-hover",
                    hoverTransition: "instant",
                    onPress: view.Handler(() => {
                        const i = plugins.indexOf(current);
                        env.state.target = plugins.length > 0 ? plugins[(i + 1) % plugins.length] : null;
                        env.refresh();
                    }),
                },
                [
                    ui.text(current, {
                        size: MONO.size,
                        weight: MONO.weight,
                        lineHeight: MONO.lineHeight,
                        mono: true,
                        color: "text-strong",
                    }),
                ]
            )
        );
        bar.push(
            ui.field({
                key: "plugin-console-input",
                editor: env.editor,
                placeholder: env.I18n.T("console.placeholder"),
                grow: 1,
                minW: 0,
            })
        );
    }
    return ui.col(
        { key: "plugin-console", w: "full", h: "full", pt: props.placement === "mobile" ? 0 : 8 },
        [
            ui.col(
                {
                    key: "plugin-console-scroll",
                    w: "full",
                    grow: 1,
                    minH: 0,
                    scrollY: true,
                    stickBottom: true,
                },
                [ui.col({ w: "full", px: 16, py: 12, gap: 8 }, [head, ...cards])]
            ),
            ui.col({ key: "plugin-console-bar", w: "full", px: 16, py: 8, gap: 6 }, [
                target ? costs(env, target) : ui.spacer(),
                ui.row({ w: "full", gap: 8, align: "center" }, bar),
            ]),
        ]
    );
};

module.exports = console;
