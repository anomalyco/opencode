//! OpenCode Console extension sources and link components for Settings › Extensions and
//! Project › Extensions (`packages/app/src/settings/providers/console-link.tsx`,
//! `anomalyco/opencode#63125`).

use opencode_i18n::t;
use opencode_kit::integration::{McpServer, McpStatus};
use opencode_kit::model::{ConsoleMcp, ConsoleMcpLinks, ConsoleWorkspace, SkillInfo, console_mcp_links, console_skill_link, console_workspace};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets;
use rune::{Cursor, El, Icon, Span, TextStyle, Tx, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};

use super::{BODY, NAME, NAME_REGULAR};
use crate::host::SettingsHost;

/// `packages/ui/src/icons/catalog.ts` `"arrow-up-right"`.
pub(crate) static ARROW_UP_RIGHT: Icon = Icon {
    name: "arrow-up-right",
    view: 16.0,
    body: r#"<path d="M11 9.56V5H6.44M11 5L5 11" stroke="currentColor"/>"#,
};

/// Loaded Console-managed MCP servers for one Extensions page.
/// `None` = loading, `Some(Ok(_))` = ready (or unsupported on older servers), `Some(Err(()))` = failed.
#[derive(Clone, Debug, Default)]
pub struct ConsoleSources {
    pub read: Option<Result<Vec<ConsoleMcp>, ()>>,
}

impl ConsoleSources {
    pub fn apply(&mut self, result: Result<Vec<ConsoleMcp>, ()>) {
        self.read = Some(result);
    }

    pub fn mcps(&self) -> &[ConsoleMcp] {
        match &self.read {
            Some(Ok(items)) => items,
            _ => &[],
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self.read, Some(Err(())))
    }

    pub fn mcp(&self, name: &str) -> Option<&ConsoleMcp> {
        self.mcps().iter().find(|item| item.name == name)
    }

    /// Console's managed entry for `name` when NOT replaced by the user's config.
    pub fn managed(&self, name: &str) -> Option<&ConsoleMcp> {
        self.mcp(name).filter(|item| !item.overridden)
    }

    pub fn links(&self, name: &str) -> Option<ConsoleMcpLinks> {
        self.mcp(name).map(console_mcp_links)
    }

    /// Connect URL for a Console MCP server whose account isn't connected yet (`protocol: 2026-07-28`).
    pub fn connect(&self, name: &str) -> Option<String> {
        let managed = self.managed(name)?;
        managed.needs_connection.then(|| console_mcp_links(managed).connect)
    }

    pub fn workspace(&self) -> Option<ConsoleWorkspace> {
        console_workspace(self.mcps())
    }

    pub fn skill(&self, skill: &SkillInfo, signed_in: bool) -> Option<String> {
        console_skill_link(&skill.id, &skill.path, self.workspace().as_ref(), signed_in)
    }
}

/// Whether the user has an active OpenCode Console credential on the server (`console-link.tsx:47`).
pub fn console_signed_in(s: &dyn SettingsHost, dir: Option<&str>) -> bool {
    let list = s.integrations(dir).or_else(|| dir.and_then(|_| s.integrations(None)));
    list.is_some_and(|items| {
        items
            .iter()
            .find(|i| i.id == "opencode")
            .is_some_and(|i| i.connections.iter().any(|c| c.credential))
    })
}

fn wire_open_press<H: SettingsHost + 'static>(el: El, href: String) -> El {
    el.on_press(move |s: &mut H, tx: &mut Tx| crate::open_external(s, &href, tx))
}

fn wire_open_btn<H: SettingsHost + 'static>(btn: Button, href: String) -> Button {
    btn.on_press(move |s: &mut H, tx: &mut Tx| crate::open_external(s, &href, tx))
}

#[cfg(not(target_arch = "wasm32"))]
fn wire_open_link<H: SettingsHost + 'static>(el: El) -> El {
    el.on_link(|s: &mut H, url: &str, tx: &mut Tx| crate::open_external(s, url, tx))
}

// Associated functions only (no `self` receiver): the `wasm32` blanket impl covers every
// `H: 'static`, so call sites use explicit UFCS `<H as ConsoleHost>::...` to avoid E0521.
pub(super) trait ConsoleHost: 'static + Sized {
    fn open_press(el: El, href: String) -> El;
    fn open_btn(btn: Button, href: String) -> Button;
    fn open_link(el: El) -> El;
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost));
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + 'static> ConsoleHost for H {
    #[inline]
    fn open_press(el: El, href: String) -> El { wire_open_press::<H>(el, href) }
    #[inline]
    fn open_btn(btn: Button, href: String) -> Button { wire_open_btn::<H>(btn, href) }
    #[inline]
    fn open_link(el: El) -> El { wire_open_link::<H>(el) }
    #[inline]
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost)) { f(host); }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ConsoleHost for H {
    #[inline]
    fn open_press(el: El, href: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            super::extensions::split_bridge::with_settings_host_mut(s, |h| {
                super::extensions::split_bridge::open_external(h, &href, tx);
            });
        })
    }
    #[inline]
    fn open_btn(btn: Button, href: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            super::extensions::split_bridge::with_settings_host_mut(s, |h| {
                super::extensions::split_bridge::open_external(h, &href, tx);
            });
        })
    }
    #[inline]
    fn open_link(el: El) -> El {
        el.on_link(|s: &mut H, url: &str, tx: &mut Tx| {
            super::extensions::split_bridge::with_settings_host_mut(s, |h| {
                super::extensions::split_bridge::open_external(h, url, tx);
            });
        })
    }
    #[inline]
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SettingsHost)) {
        super::extensions::split_bridge::with_settings_host_mut(host, f);
    }
}

#[inline(never)]
fn console_link_button(p: &Pal, key: String, name: &str, href: String, content: El, wire: fn(El, String) -> El) -> El {
    let label = t!("settings.extensions.console.manage", name = name);
    let base = row()
        .key(key)
        .role("button")
        .label(label)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .center_y()
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .hover(p.hover);
    wire(base, href)
        .child(content)
        .child(icon(&ARROW_UP_RIGHT, 16.0).color(p.icon_muted).group_color(p.icon))
}

#[inline(never)]
fn console_name_inner(p: &Pal, key: String, name: &str, href: String, muted: bool, wire: fn(El, String) -> El) -> El {
    let ink = if muted { p.muted } else { p.text };
    let text_el = text(name.to_owned())
        .font(NAME)
        .color(ink)
        .group_color(p.text)
        .spans(vec![Span::new(0, name.len()).underline(p.q.border_strong)])
        .truncate()
        .help_when_truncated(name.to_owned())
        .help_above()
        .shrink()
        .min_w(0.0);
    console_link_button(p, key, name, href, text_el, wire)
}

/// `.settings-console-name`: an extension's name that opens where OpenCode Console manages it.
#[inline]
pub fn console_name<H: SettingsHost + 'static>(p: &Pal, key: String, name: &str, href: String, muted: bool) -> El {
    console_name_inner(p, key, name, href, muted, wire_open_press::<H>)
}

#[inline(never)]
fn console_replaced_inner(p: &Pal, key: String, name: &str, href: String, wire: fn(El, String) -> El) -> El {
    let words = t!("settings.extensions.console.replaced");
    let text_el = text(words).font(NAME_REGULAR).color(p.muted).group_color(p.text).truncate().shrink().min_w(0.0);
    console_link_button(p, key, name, href, text_el, wire)
}

/// `.settings-mcp-source`: shown after a locally overridden MCP server, linking to Console's entry.
#[inline]
pub fn console_replaced<H: SettingsHost + 'static>(p: &Pal, key: String, name: &str, href: String) -> El {
    console_replaced_inner(p, key, name, href, wire_open_press::<H>)
}

#[inline(never)]
fn skills_link_inner(p: &Pal, font: TextStyle, wire: fn(El) -> El) -> El {
    let words = t!("settings.extensions.addSkills");
    const URL: &str = "https://opencode.ai/docs/skills";
    wire(
        text(words)
            .key("settings-extension-link")
            .font(font)
            .color(p.accent)
            .spans(vec![Span::new(0, words.len()).underline(p.accent)])
            .link(rune::Link::new(0..words.len(), URL).role("link").label(words).hover(rune::LinkPaint::new().color(p.accent_hover).underline(p.accent_hover))),
    )
}

/// `.settings-extension-link`: underlined in `text-accent`, `text-accent-hover` under the pointer.
#[inline]
pub(super) fn skills_link<H: ConsoleHost>(p: &Pal, font: TextStyle) -> El {
    skills_link_inner(p, font, <H as ConsoleHost>::open_link)
}

struct McpRowArgs<'a> {
    dir: &'a str,
    sources: &'a ConsoleSources,
    key_prefix: &'a str,
    server: &'a McpServer,
    name_font: TextStyle,
    wrap_temporary: bool,
}

#[inline(never)]
fn mcp_row_parts_inner(
    s: &dyn SettingsHost,
    p: &Pal,
    args: McpRowArgs<'_>,
    wire_press: fn(El, String) -> El,
    wire_btn: fn(Button, String) -> Button,
) -> (El, El, Option<El>, El) {
    let McpRowArgs { dir, sources, key_prefix, server, name_font, wrap_temporary } = args;
    let name = &server.name;
    let disabled = server.status == McpStatus::Disabled;
    let managed = sources.managed(name);
    let links = sources.links(name);
    let dot_status = if managed.is_some_and(|c| c.needs_connection) && server.status == McpStatus::Connected {
        "needs_auth"
    } else {
        server.status.name()
    };
    let name_el = match (managed, &links) {
        (Some(_), Some(l)) => console_name_inner(p, format!("{key_prefix}-console-{name}"), name, l.manage.clone(), disabled, wire_press),
        _ => text(name.clone())
            .font(name_font)
            .color(if disabled { p.muted } else { p.text })
            .truncate()
            .help_when_truncated(name.clone())
            .help_above()
            .shrink()
            .min_w(0.0),
    };
    let badge = sources
        .mcp(name)
        .filter(|c| c.overridden)
        .and(links.as_ref())
        .map(|l| console_replaced_inner(p, format!("{key_prefix}-replaced-{name}"), name, l.manage.clone(), wire_press));
    let trailing = match sources.connect(name) {
        Some(connect_url) => console_connect_button_inner(p, format!("{key_prefix}-connect-{name}"), name, connect_url, wire_btn),
        None => {
            let ctl = s.mcp_row_trailing(p, dir, server);
            if wrap_temporary && managed.is_some() {
                row()
                    .label(format!("{name}: {}", t!("settings.extensions.console.temporary")))
                    .center_y()
                    .child(ctl)
            } else {
                ctl
            }
        }
    };
    (widgets::status_dot(p, dot_status), name_el, badge, trailing)
}

/// Shared MCP row parts `(status_dot, name, override_badge, trailing)` for Extensions and Project Extensions.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn mcp_row_parts<H: ConsoleHost>(
    s: &dyn SettingsHost,
    p: &Pal,
    dir: &str,
    sources: &ConsoleSources,
    key_prefix: &str,
    server: &McpServer,
    name_font: TextStyle,
    wrap_temporary: bool,
) -> (El, El, Option<El>, El) {
    mcp_row_parts_inner(s, p, McpRowArgs { dir, sources, key_prefix, server, name_font, wrap_temporary }, <H as ConsoleHost>::open_press, <H as ConsoleHost>::open_btn)
}

#[inline(never)]
fn skill_name_inner(
    p: &Pal,
    sources: &ConsoleSources,
    signed_in: bool,
    console_key: String,
    skill: &SkillInfo,
    name_font: TextStyle,
    wire: fn(El, String) -> El,
) -> El {
    match sources.skill(skill, signed_in) {
        Some(href) => console_name_inner(p, console_key, &skill.name, href, false, wire),
        None => text(skill.name.clone())
            .font(name_font)
            .color(p.text)
            .truncate()
            .help_when_truncated(skill.name.clone())
            .help_above()
            .shrink()
            .min_w(0.0),
    }
}

/// Shared skill name element (Console manage link when virtual, else truncated label).
#[inline]
pub(super) fn skill_name<H: ConsoleHost>(
    p: &Pal,
    sources: &ConsoleSources,
    signed_in: bool,
    console_key: String,
    skill: &SkillInfo,
    name_font: TextStyle,
) -> El {
    skill_name_inner(p, sources, signed_in, console_key, skill, name_font, <H as ConsoleHost>::open_press)
}

#[inline(never)]
fn console_connect_button_inner(p: &Pal, key: String, name: &str, href: String, wire: fn(Button, String) -> Button) -> El {
    let a11y = t!("settings.extensions.console.connect", name = name);
    wire(widgets::button(t!("common.connect"), ButtonVariant::GhostMuted).control_size(ControlSize::Regular), href)
        .build(&kit(p))
        .key(key)
        .label(a11y)
}

/// Small `ghost-muted` Connect button shown in a switch's place for Console MCPs needing connection.
#[inline]
pub fn console_connect_button<H: SettingsHost + 'static>(p: &Pal, key: String, name: &str, href: String) -> El {
    console_connect_button_inner(p, key, name, href, wire_open_btn::<H>)
}

#[inline(never)]
fn load_failed_retry_face(p: &Pal, key: &str, retry: &str) -> El {
    with_prefixed_key(key, "-retry", |k| text(retry.to_owned()).key(k))
        .role("button")
        .label(retry.to_owned())
        .font(BODY)
        .color(p.text)
        .spans(vec![Span::new(0, retry.len()).underline(p.text)])
}

#[inline(never)]
fn load_failed_frame(p: &Pal, key: &str, message: &str, retry_btn: El) -> El {
    row()
        .key(key.to_owned())
        .role("alert")
        .gap(8.0)
        .center_y()
        .child(text(message.to_owned()).font(BODY).color(p.danger))
        .child(retry_btn)
}

/// Inline `ExtensionLoadFailed` row (`settings/extension-load.tsx`) with a Retry action.
#[inline]
pub fn load_failed<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    message: &str,
    retry: &str,
    on_retry: impl Fn(&mut dyn SettingsHost, &mut Tx) + 'static,
) -> El {
    let retry_btn = load_failed_retry_face(p, key, retry).on_press(move |s: &mut H, tx: &mut Tx| {
        tx.instant();
        on_retry(s, tx);
    });
    load_failed_frame(p, key, message, retry_btn)
}

/// Split-safe sibling of [`load_failed`] routing host coercion through [`ConsoleHost`].
#[inline]
pub(super) fn load_failed_with<H: ConsoleHost>(
    p: &Pal,
    key: &str,
    message: &str,
    retry: &str,
    on_retry: impl Fn(&mut dyn SettingsHost, &mut Tx) + 'static,
) -> El {
    let retry_btn = load_failed_retry_face(p, key, retry).on_press(move |s: &mut H, tx: &mut Tx| {
        tx.instant();
        <H as ConsoleHost>::with_host_mut(s, |h| on_retry(h, tx));
    });
    load_failed_frame(p, key, message, retry_btn)
}
