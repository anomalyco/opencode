//! Settings › Plugins: each plugin with where it runs from, its state, Reload and its switch,
//! then the settings rows each running plugin registered, under its name.

use rune::{El, Tx, col, row, text};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::icons::intern;
use crate::plugin_host::{Life, Plugin, dormant, reload, toggle};
use crate::view::UI_MED;

/// Settings › Plugins. Nothing when no plugin is installed.
pub fn settings_section(s: &App, p: &Pal) -> Option<El> {
    let plugins = &s.plugins.list;
    if plugins.is_empty() {
        return None;
    }
    let titles: Vec<String> = plugins.iter().map(|lp| format!("{} {}", lp.manifest.name, lp.manifest.version)).collect();
    let rows = plugins.iter().zip(&titles).map(|(lp, title)| (format!("plugin-{}", lp.manifest.id), title.as_str(), status(lp), controls(p, lp)));
    let list = crate::settings::settings_card(p, "plugins-list", rows);
    let own = (0..plugins.len()).filter_map(|i| plugin_rows(s, p, i));
    Some(col().key("plugins-settings").w_full().gap(32.0).child(crate::settings::section(p, "Plugins", list)).children(own))
}

fn status(lp: &Plugin) -> String {
    let mut meta = format!("{} · JS {} · {}", lp.tier.label(), lp.manifest.contract, lp.life.label());
    let mem = lp.memory_bytes();
    if mem > 0 {
        meta.push_str(" · ");
        meta.push_str(&format_memory(mem));
    }
    let mut parts = vec![meta];
    parts.extend(lp.manifest.description.clone().filter(|d| !d.is_empty()));
    parts.extend(lp.life.why().map(str::to_owned));
    parts.push(lp.origin.describe());
    parts.join("\n")
}

fn format_memory(bytes: usize) -> String {
    let kb = (bytes as f64 / 1024.0).round() as u64;
    if kb >= 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", kb.max(1))
    }
}

fn controls(p: &Pal, lp: &Plugin) -> El {
    let id = lp.manifest.id.clone();
    let switchable = matches!(lp.life, Life::Running(_) | Life::Reloading(_) | Life::Disabled | Life::Errored { .. } | Life::AwaitingTrust | Life::Dormant);
    let toggle = switchable.then(|| {
        let id = id.clone();
        crate::settings::switch(p, &format!("plugin-switch-{id}"), lp.life.listed()).on_press_tx(move |app: &mut App, tx: &mut Tx| toggle(app, &id, tx))
    });
    let inspect = {
        let id = id.clone();
        let label = opencode_i18n::t!("rune.plugins.inspect");
        row()
            .key(format!("plugin-inspect-{id}"))
            .role("button")
            .label(label)
            .h(28.0)
            .px(10.0)
            .center()
            .radius(6.0)
            .border(0.5, p.border)
            .hover(p.hover)
            .press(p.pressed)
            .on_press_tx(move |app: &mut App, tx: &mut Tx| {
                super::inspector::open(app, id.clone(), tx);
            })
            .child(text(label).font(UI_MED).color(p.text))
    };
    let reload = matches!(lp.life, Life::Running(_) | Life::Errored { .. } | Life::Dormant).then(|| {
        let label = opencode_i18n::t!("rune.plugins.reload");
        row()
            .key(format!("plugin-reload-{id}"))
            .role("button")
            .label(label)
            .h(28.0)
            .px(10.0)
            .center()
            .radius(6.0)
            .border(0.5, p.border)
            .hover(p.hover)
            .press(p.pressed)
            .on_press_tx(move |app: &mut App, tx: &mut Tx| {
                tx.instant();
                // A dormant one starts: what Reload gives a running one, its files' current setup.
                if dormant::wake(app, &id, dormant::Why::Use) {
                    return;
                }
                if let Some(i) = app.plugins.find(&id) {
                    reload(app, i, None);
                }
            })
            .child(text(label).font(UI_MED).color(p.text))
    });
    row().gap(8.0).center_y().child(inspect).children(reload).children(toggle)
}

/// The settings rows plugin `i` registered, under its name.
fn plugin_rows(s: &App, p: &Pal, i: usize) -> Option<El> {
    let lp = &s.plugins.list[i];
    if !lp.running() {
        return None;
    }
    let rows = super::surfaces::setting_rows(s, p, i);
    if rows.is_empty() {
        return None;
    }
    let card = crate::settings::settings_card(p, &format!("plugin-{}-settings", lp.manifest.id), rows.iter().map(|(k, t, d, c)| (k.clone(), t.as_str(), d.clone(), c.clone())));
    Some(crate::settings::section(p, intern(&lp.manifest.name), card))
}
