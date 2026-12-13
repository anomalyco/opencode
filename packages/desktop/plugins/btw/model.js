const ui = require("@opencode/ui");

const trigger = Object.freeze({
    role: "button", h: 28, pl: 8, pr: 4, radius: 6, gap: 4, align: "center",
    hover: "surface-hover", press: "surface-press", hoverTransition: "instant",
});
const label = Object.freeze({ size: 13, lineHeight: 20, color: "text-muted", shrink: true, minW: 0, truncate: true });
const chevron = Object.freeze({ size: 16, color: "icon-weak" });

function variantName(env, id) {
    if (id === "default") return env.I18n.T("thread.default");
    if (id === "xhigh") return "XHigh";
    return id.split(/[-_]/).map((word) => word.slice(0, 1).toUpperCase() + word.slice(1)).join(" ");
}

// Composer.SetModel targets the main conversation. Send changes to the fork's own
// session instead; the session projection remains the source of truth on reopen.
module.exports = function pickers(env, tab, model, compact, update) {
    const info = model && env.Models.Get(model.providerID, model.id);
    const name = info?.modelName || model?.id || env.I18n.T("thread.model");
    const provider = info?.providerName || model?.providerID;
    const disabled = tab.phase !== "ready";
    const select = (next) => update({ type: "submit", route: "model", body: { model: next } });

    async function chooseModel() {
        const models = env.Models.List();
        const key = (entry) => `${entry.providerId}/${entry.modelId}`;
        const selected = model && `${model.providerID}/${model.id}`;
        const value = await env.Dialog.SelectAsync({
            title: env.I18n.T("thread.model"),
            placeholder: env.I18n.T("thread.search"),
            value: selected,
            options: models.map((entry) => ({
                value: key(entry),
                label: entry.name,
                description: entry.providerName || entry.providerId,
            })),
        });
        if (!value || value === selected) return;
        const entry = models.find((item) => key(item) === value);
        if (entry) select({ providerID: entry.providerId, id: entry.modelId });
    }

    const controls = [
        ui.row(trigger, {
            key: `btw-model-${tab.id}`, label: env.I18n.T("thread.model"),
            help: provider ? `${provider} / ${name}` : name,
            shrink: true, minW: 0, disabled, onPress: chooseModel,
        }, [
            ui.text(provider && !compact ? `${provider} / ${name}` : name, label),
            ui.icon("select-chevron", chevron),
        ]),
    ];
    if (!info?.variants?.length) return controls;

    const current = model.variant || "default";
    const anchorKey = `btw-variant-${tab.id}`;
    const title = env.I18n.T("thread.variant");
    controls.push(ui.row(trigger, {
        key: anchorKey, label: title, help: title, disabled, menuTrigger: true,
        onPress: async () => {
            const picked = await env.Menu.OpenAsync({
                anchorKey, label: title, side: "top", minWidth: 150,
                items: ["default", ...info.variants].map((id) => ({
                    id, title: variantName(env, id), checked: id === current,
                })),
            });
            if (picked && picked !== current) select({ ...model, variant: picked });
        },
    }, [
        ui.text(variantName(env, current), label),
        ui.icon("select-chevron", chevron),
    ]));
    return controls;
};