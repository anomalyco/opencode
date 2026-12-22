//! A project's Extensions (`packages/app/src/settings/workspaces/project-extensions.tsx`):
//! MCPs, Plugins, Skills and LSPs under pill tabs. Each of the first three lists what the
//! project's folder adds to the server's own ("Added to this project", or empty copy), then
//! "Shared with all projects" folded under its count. Console-managed MCPs and virtual skills
//! link to Console and show "Replaces OpenCode Console" when overridden locally
//! (`anomalyco/opencode#63125`).

use opencode_i18n::t;
use opencode_kit::integration::{McpServer, McpStatus};
use opencode_kit::model::{ConsoleMcp, Project, SkillInfo};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Icon, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use super::console_link::{ConsoleHost, ConsoleSources, console_signed_in, load_failed_with, mcp_row_parts, skill_name};
use super::Page;
#[cfg(not(target_arch = "wasm32"))]
use super::{catalog, header, page};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

const TAB: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const HEAD: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
const NAME: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const STATUS: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Mcps,
    Plugins,
    Skills,
    Lsps,
}

/// A language server the configuration names (`configuredLanguageServers`).
#[derive(Clone, Debug)]
pub struct Lsp {
    pub name: String,
    pub disabled: bool,
    pub extensions: Vec<String>,
}

/// `(server_skills, project_skills)` loaded for a project's Extensions tab.
pub type SkillPairs = (Vec<SkillInfo>, Vec<SkillInfo>);

#[derive(Default)]
pub struct State {
    pub server: Option<ServerKey>,
    pub dir: String,
    pub tab: Tab,
    /// "Shared with all projects" unfolded.
    pub shared: bool,
    /// (the server's, the folder's), loading (`None`), or failed (`Some(Err(()))`).
    plugins: Option<Result<(Vec<String>, Vec<String>), ()>>,
    /// (the server's, the folder's)
    skills: Option<SkillPairs>,
    /// Console-managed MCP sources for this project folder.
    sources: ConsoleSources,
    /// The folder's configured servers, whether LSP is off, or a failed read.
    lsps: Option<Result<(bool, Vec<Lsp>), ()>>,
}

impl State {
    pub(crate) fn apply_loaded(
        &mut self,
        plugins: Result<(Vec<String>, Vec<String>), ()>,
        skills: Option<SkillPairs>,
        sources: Result<Vec<ConsoleMcp>, ()>,
        lsps: Result<(bool, Vec<Lsp>), ()>,
    ) {
        self.plugins = Some(plugins);
        // A failed read keeps the lists already read, as Desktop's location data does.
        self.skills = skills.or(self.skills.take());
        self.sources.apply(sources);
        self.lsps = Some(lsps);
    }
}

/// Reads the folder's and the server's extensions.
pub fn load(s: &mut dyn SettingsHost, dir: &str) {
    let server = s.active_server_key();
    let st = &s.settings_pages().project.extensions;
    if st.server.as_ref() != Some(&server) || st.dir != dir {
        s.settings_pages_mut().project.extensions = State { server: Some(server.clone()), dir: dir.to_owned(), ..State::default() };
    }
    s.sync_mcp("");
    s.sync_mcp(dir);
    s.sync_catalogs(Some(dir));
    let default_dir = s.server_directory().filter(|d| !d.is_empty()).map(str::to_owned);
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::LoadProjectExtensions { server, dir: dir.to_owned(), default_dir },
    });
}

/// Refreshes project extensions when `plugin.updated` or `config.updated` arrives for this folder.
pub fn on_updated(s: &mut dyn SettingsHost, event_dir: Option<&str>) {
    if !s.settings_open() {
        return;
    }
    let Page::Project(dir, super::project::Tab::Extensions) = &s.settings_pages().page else {
        return;
    };
    if let Some(loc) = event_dir
        && loc != dir
    {
        return;
    }
    let server = s.active_server_key();
    if s.settings_pages().project.server.as_ref() != Some(&server) {
        return;
    }
    let dir = dir.clone();
    let default_dir = s.server_directory().filter(|d| !d.is_empty()).map(str::to_owned);
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::LoadProjectExtensions { server, dir, default_dir },
    });
}

/// The language servers a configuration's documents name, a later document's entry over an
/// earlier one's and `lsp: false` (or `true`) replacing them all.
pub fn configured_lsps_entries(entries: &[Value]) -> (bool, Vec<Lsp>) {
    let mut disabled = false;
    let mut servers: Vec<Lsp> = Vec::new();
    for e in entries.iter().filter(|e| e["type"] == "document") {
        let lsp = &e["info"]["lsp"];
        if let Some(on) = lsp.as_bool() {
            disabled = !on;
            servers.clear();
            continue;
        }
        let Some(map) = lsp.as_object() else { continue };
        disabled = false;
        for (name, server) in map {
            let before = servers.iter().position(|x| &x.name == name).map(|i| servers.remove(i));
            servers.push(Lsp {
                name: name.clone(),
                disabled: server["disabled"].as_bool().or(before.as_ref().map(|b| b.disabled)).unwrap_or(false),
                extensions: server["extensions"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                    .or(before.map(|b| b.extensions))
                    .unwrap_or_default(),
            });
        }
    }
    servers.sort_by(|a, b| rune::text::compare_names(&a.name, &b.name));
    (disabled, servers)
}

fn select_tab(s: &mut dyn SettingsHost, tab: Tab, tx: &mut Tx) {
    tx.instant();
    s.settings_pages_mut().project.extensions.tab = tab;
}

fn toggle_shared(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    let st = &mut s.settings_pages_mut().project.extensions;
    st.shared = !st.shared;
}

#[cfg(not(target_arch = "wasm32"))]
fn catalog_card(p: &Pal, key: &str, rows: Vec<El>) -> El { catalog(p, key, rows) }
#[cfg(target_arch = "wasm32")]
fn catalog_card(p: &Pal, key: &str, rows: Vec<El>) -> El { super::extensions::split_bridge::catalog_with(p, key, rows, true) }

#[cfg(not(target_arch = "wasm32"))]
fn header_bar(p: &Pal, title: &str, description: &str) -> El { header(p, title, description) }
#[cfg(target_arch = "wasm32")]
fn header_bar(p: &Pal, title: &str, description: &str) -> El { super::extensions::split_bridge::header_with_ops(p, title, description, None) }

#[cfg(not(target_arch = "wasm32"))]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { page(p, key, head, body) }
#[cfg(target_arch = "wasm32")]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { super::extensions::split_bridge::page_ops(p, key, head, body) }

#[cfg(not(target_arch = "wasm32"))]
fn folder_missing_banner(p: &Pal, dir: &str) -> El { super::project::folder_missing(p, dir) }
#[cfg(target_arch = "wasm32")]
fn folder_missing_banner(p: &Pal, dir: &str) -> El { super::extensions::split_bridge::folder_missing(p, dir) }

#[cfg(not(target_arch = "wasm32"))]
fn reload_project(s: &mut dyn SettingsHost, dir: &str) { load(s, dir); }
#[cfg(target_arch = "wasm32")]
fn reload_project(s: &mut dyn SettingsHost, dir: &str) { super::extensions::split_bridge::load_project_extensions(s, dir); }

// Associated function only (no `self` receiver); call sites use explicit UFCS to avoid E0521.
trait ProjectExtensionsHost: ConsoleHost {
    fn count_fold_trigger(p: &Pal, key: &'static str, title: &'static str, count: usize, open: bool, press: fn(&mut dyn SettingsHost, &mut Tx)) -> El;
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + 'static> ProjectExtensionsHost for H {
    #[inline]
    fn count_fold_trigger(p: &Pal, key: &'static str, title: &'static str, count: usize, open: bool, press: fn(&mut dyn SettingsHost, &mut Tx)) -> El {
        crate::count_fold_trigger::<H>(p, key, title, count, open, press)
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ProjectExtensionsHost for H {
    #[inline]
    fn count_fold_trigger(p: &Pal, key: &'static str, title: &'static str, count: usize, open: bool, press: fn(&mut dyn SettingsHost, &mut Tx)) -> El {
        super::extensions::split_bridge::count_fold_trigger(p, key, title, count, open, press)
    }
}

fn retry_project(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    let dir = s.settings_pages().project.extensions.dir.clone();
    s.settings_pages_mut().project.extensions.dir.clear();
    reload_project(s, &dir);
}

struct SectionArgs<'a> {
    kind: &'a str,
    action: El,
    empty: bool,
    status: Option<El>,
    cards: Cards,
    sources_failed: bool,
}

mod view_ops {
    #[cfg(target_arch = "wasm32")]
    use std::marker::PhantomData;

    use opencode_i18n::t;
    use opencode_kit::model::SkillInfo;
    use opencode_ui::palette::Pal;
    use rune::El;

    use super::super::console_link::{ConsoleSources, load_failed_with, skills_link};
    use super::{BODY, Lsp, SectionArgs, Tab, lsps, mcp_row, retry_project, section_with, skill_row, tabs};
    use crate::host::SettingsHost;

    pub(super) trait ProjectExtensionsOps: 'static {
        fn mcp_row(&self, s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, prefix: &str, name: &str) -> El;
        fn skill_row(&self, p: &Pal, sources: &ConsoleSources, signed_in: bool, key: &str, skill: &SkillInfo) -> El;
        fn section(&self, s: &dyn SettingsHost, p: &Pal, a: SectionArgs<'_>) -> El;
        fn plugins_failed(&self, p: &Pal) -> El;
        fn skills_link(&self, p: &Pal) -> El;
        fn lsps(&self, p: &Pal, read: Option<&Result<(bool, Vec<Lsp>), ()>>) -> El;
        fn tabs(&self, p: &Pal, on: Tab) -> El;
    }

    const _: Option<&dyn ProjectExtensionsOps> = None;

    #[cfg(not(target_arch = "wasm32"))]
    impl<H: SettingsHost + 'static> ProjectExtensionsOps for H {
        fn mcp_row(&self, s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, prefix: &str, name: &str) -> El { mcp_row::<H>(s, p, dir, sources, prefix, name) }
        fn skill_row(&self, p: &Pal, sources: &ConsoleSources, signed_in: bool, key: &str, skill: &SkillInfo) -> El { skill_row::<H>(p, sources, signed_in, key, skill) }
        fn section(&self, s: &dyn SettingsHost, p: &Pal, a: SectionArgs<'_>) -> El { section_with::<H>(s, p, a.kind, a.action, a.empty, a.status, a.cards, a.sources_failed) }
        fn plugins_failed(&self, p: &Pal) -> El { load_failed_with::<H>(p, "project-plugins-failed", t!("settings.extensions.plugins.loadFailed"), t!("common.retry"), retry_project) }
        fn skills_link(&self, p: &Pal) -> El { skills_link::<H>(p, BODY) }
        fn lsps(&self, p: &Pal, read: Option<&Result<(bool, Vec<Lsp>), ()>>) -> El { lsps::<H>(p, read) }
        fn tabs(&self, p: &Pal, on: Tab) -> El { tabs::<H>(p, on) }
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) struct WasmOps<H>(pub(super) PhantomData<fn() -> H>);

    #[cfg(target_arch = "wasm32")]
    impl<H: 'static> ProjectExtensionsOps for WasmOps<H> {
        fn mcp_row(&self, s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, prefix: &str, name: &str) -> El { mcp_row::<H>(s, p, dir, sources, prefix, name) }
        fn skill_row(&self, p: &Pal, sources: &ConsoleSources, signed_in: bool, key: &str, skill: &SkillInfo) -> El { skill_row::<H>(p, sources, signed_in, key, skill) }
        fn section(&self, s: &dyn SettingsHost, p: &Pal, a: SectionArgs<'_>) -> El { section_with::<H>(s, p, a.kind, a.action, a.empty, a.status, a.cards, a.sources_failed) }
        fn plugins_failed(&self, p: &Pal) -> El { load_failed_with::<H>(p, "project-plugins-failed", t!("settings.extensions.plugins.loadFailed"), t!("common.retry"), retry_project) }
        fn skills_link(&self, p: &Pal) -> El { skills_link::<H>(p, BODY) }
        fn lsps(&self, p: &Pal, read: Option<&Result<(bool, Vec<Lsp>), ()>>) -> El { lsps::<H>(p, read) }
        fn tabs(&self, p: &Pal, on: Tab) -> El { tabs::<H>(p, on) }
    }
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn view_ops::ProjectExtensionsOps, p: &Pal, x: &Project) -> El {
    let st = &s.settings_pages().project.extensions;
    let signed_in = console_signed_in(s, Some(&x.directory));
    let body = match st.tab {
        Tab::Mcps => {
            let shared = names(s.mcp_servers("").unwrap_or_default().iter().map(|m| m.name.clone()).collect());
            // `shared` is sorted and deduplicated by `names`, so membership is a binary search.
            let own = names(s.mcp_servers(&x.directory).unwrap_or_default().iter().filter(|m| shared.binary_search(&m.name).is_err()).map(|m| m.name.clone()).collect());
            let make_rows = |list: &[String], key: &str| catalog_card(p, key, list.iter().map(|name| ops.mcp_row(s, p, &x.directory, &st.sources, key, name)).collect());
            ops.section(s, p, SectionArgs { kind: "mcps", action: manage(p), empty: own.is_empty(), status: None, cards: split("mcps", &own, &shared, make_rows), sources_failed: st.sources.failed() })
        }
        Tab::Plugins => {
            let loaded = st.plugins.as_ref().and_then(|r| r.as_ref().ok());
            let (shared, mut own) = loaded.cloned().unwrap_or_default();
            own.retain(|n| !shared.contains(n));
            let make_rows = |list: &[String], key: &str| catalog_card(p, key, list.iter().map(|n| plain_row(p, &format!("{key}-{n}"), &ic::CUBE, n)).collect());
            let status = match &st.plugins {
                None => Some(text(t!("common.loading")).font(BODY).color(p.muted)),
                Some(Err(())) => Some(ops.plugins_failed(p)),
                Some(Ok(_)) => None,
            };
            ops.section(s, p, SectionArgs { kind: "plugins", action: manage(p), empty: loaded.is_some() && own.is_empty(), status, cards: split("plugins", &own, &shared, make_rows), sources_failed: false })
        }
        Tab::Skills => {
            let (shared, mut own) = st.skills.clone().unwrap_or_default();
            own.retain(|sk| !shared.iter().any(|sh| sh.name == sk.name && sh.path == sk.path));
            let make_rows = |list: &[SkillInfo], key: &str| {
                catalog_card(p, key, list.iter().map(|sk| ops.skill_row(p, &st.sources, signed_in, &format!("{key}-{}", sk.name), sk)).collect())
            };
            ops.section(s, p, SectionArgs { kind: "skills", action: ops.skills_link(p), empty: own.is_empty(), status: None, cards: split("skills", &own, &shared, make_rows), sources_failed: st.sources.failed() })
        }
        Tab::Lsps => ops.lsps(p, st.lsps.as_ref()),
    };
    let content = col()
        .key("settings-project-extensions")
        .w_full()
        .gap(16.0)
        .children(s.settings_pages().project.missing.then(|| folder_missing_banner(p, &x.directory)))
        .child(
            col().w_full().child(ops.tabs(p, st.tab)).child(
                col()
                    .key("settings-project-extensions-panel")
                    .role("tabpanel")
                    .labelled_by(format!(
                        "settings-project-extensions-tab-{}",
                        match st.tab {
                            Tab::Mcps => "mcps",
                            Tab::Plugins => "plugins",
                            Tab::Skills => "skills",
                            Tab::Lsps => "lsps",
                        }
                    ))
                    .w_full()
                    .pt(24.0)
                    .child(body),
            ),
        );
    page_shell(
        p,
        "settings-project-extensions-page",
        header_bar(p, t!("settings.tab.extensions"), t!("project.settings.extensions.description")),
        content,
    )
}

/// A project's Extensions tab (delegates through `extensions::split_bridge` on `wasm32`).
#[inline]
pub fn view<H: SettingsHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        super::extensions::split_bridge::project_view(s, p, x)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view_impl(s, p, x)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn view_impl<H: SettingsHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    view_inner(s, s, p, x)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn view_any<H: 'static>(host: &dyn Any, p: &Pal, x: &Project) -> El {
    let Some(s) = super::extensions::split_bridge::as_settings_host(host) else { return rune::el() };
    view_inner(s, &view_ops::WasmOps::<H>(std::marker::PhantomData), p, x)
}

fn mcp_row<H: ConsoleHost>(s: &dyn SettingsHost, p: &Pal, dir: &str, sources: &ConsoleSources, prefix: &str, name: &str) -> El {
    let find = |dir: &str| s.mcp_servers(dir).and_then(|l| l.iter().find(|m| m.name == name));
    let pending = || McpServer { name: name.to_owned(), status: McpStatus::Pending, integration: None };
    let server = find(dir).or_else(|| find("")).cloned().unwrap_or_else(pending);
    let (dot, name_el, badge, trailing) = mcp_row_parts::<H>(s, p, dir, sources, prefix, &server, NAME, false);
    let lead = row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(dot).child(name_el).children(badge);
    line(format!("{prefix}-{name}"), 16.0).child(lead).child(trailing)
}

fn skill_row<H: ConsoleHost>(p: &Pal, sources: &ConsoleSources, signed_in: bool, key: &str, skill: &SkillInfo) -> El {
    let name_el = skill_name::<H>(p, sources, signed_in, format!("{key}-console"), skill, NAME);
    line(key.to_owned(), 8.0).child(icon(&ic::POST_SKILL, 16.0).color(p.icon_muted)).child(name_el)
}

/// A catalog row, 56 tall at least, with its items centred.
fn line(key: String, gap: f32) -> El {
    row().key(key).w_full().min_h(56.0).py(16.0).gap(gap).center_y()
}

/// A tab's own card, how many the server shares, and their card, each keyed
/// `settings-project-{kind}` and `settings-project-shared-{kind}` and absent when empty.
type Cards = (Option<El>, usize, Option<El>);

fn split<T>(kind: &str, own: &[T], shared: &[T], make_rows: impl Fn(&[T], &str) -> El) -> Cards {
    let card = |list: &[T], infix: &str| (!list.is_empty()).then(|| make_rows(list, &format!("settings-project-{infix}{kind}")));
    (card(own, ""), shared.len(), card(shared, "shared-"))
}

fn names(mut v: Vec<String>) -> Vec<String> {
    // Equal `String`s are indistinguishable, so an unstable sort gives the same result.
    v.sort_unstable();
    v.dedup();
    v
}

/// Pill tabs, as Extensions' (`tabs-v2` pill).
fn tabs<H: ConsoleHost>(p: &Pal, on: Tab) -> El {
    let mut list = row().key("settings-project-extensions-tabs").role("tablist").label_static(t!("settings.tab.extensions")).focus_group().gap(6.0).pb(8.0);
    for (tab, id, label) in [
        (Tab::Mcps, "mcps", t!("settings.extensions.tab.mcps")),
        (Tab::Plugins, "plugins", t!("settings.extensions.tab.plugins")),
        (Tab::Skills, "skills", t!("settings.extensions.tab.skills")),
        (Tab::Lsps, "lsps", t!("project.settings.extensions.tab.lsps")),
    ] {
        let picked = tab == on;
        let pill = with_prefixed_key("settings-project-extensions-tab-", id, |k| row().key(k))
            .role("tab")
            .label(label)
            .focus_selected(picked)
            .controls(if picked {
                "settings-project-extensions-panel"
            } else {
                ""
            })
            .focus_default(p)
            .h(24.0)
            .px(8.0)
            .center()
            .radius(6.0)
            .on_press(move |s: &mut H, tx: &mut Tx| <H as ConsoleHost>::with_host_mut(s, |h| select_tab(h, tab, tx)))
            .child(text(label).font(TAB).color(if picked { p.text } else { p.muted }));
        list = list.child(if picked { pill.fill(p.layer3).box_shadow(Pal::ring_in(p.border_muted)) } else { pill.hover(p.hover) });
    }
    list
}

#[allow(clippy::too_many_arguments)]
fn section_with<H: ProjectExtensionsHost>(s: &dyn SettingsHost, p: &Pal, kind: &str, action: El, empty: bool, status: Option<El>, cards: Cards, sources_failed: bool) -> El {
    let (own_card, shared_count, shared_card) = cards;
    let (none, none_about) = match kind {
        "mcps" => (t!("project.settings.extensions.empty.mcps.title"), t!("project.settings.extensions.empty.mcps.description")),
        "plugins" => (t!("project.settings.extensions.empty.plugins.title"), t!("project.settings.extensions.empty.plugins.description")),
        _ => (t!("project.settings.extensions.empty.skills.title"), t!("project.settings.extensions.empty.skills.description")),
    };
    let title = if empty { none } else { t!("project.settings.extensions.added") };
    let head = section_header(p, title, empty.then_some(none_about), action).key("project-settings-extension-section-header");
    let mut c = with_prefixed_key("project-settings-extension-", kind, |k| col().key(k)).w_full().gap(16.0).child(head).children(status).children(own_card);
    if shared_count > 0 {
        let open = s.settings_pages().project.extensions.shared;
        let trigger = <H as ProjectExtensionsHost>::count_fold_trigger(p, "project-settings-shared-trigger", t!("project.settings.extensions.shared"), shared_count, open, toggle_shared);
        c = c.child(col().w_full().gap(12.0).mt(16.0).child(trigger).children(open.then_some(shared_card).flatten()));
    }
    let failed = || load_failed_with::<H>(p, "project-settings-sources-failed", t!("settings.extensions.sources.loadFailed"), t!("common.retry"), retry_project);
    c.children(sources_failed.then(failed))
}

fn section_header(p: &Pal, title: &'static str, about: Option<&'static str>, action: El) -> El {
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .child(text(title).font(HEAD).color(p.text).wrap())
        .children(about.map(|a| text(a).font(BODY).color(p.muted).wrap()));
    row().w_full().gap(16.0).items_start().child(copy).child(action)
}

fn plain_row(p: &Pal, key: &str, glyph: &'static Icon, name: &str) -> El {
    let label = text(name.to_owned()).font(NAME).color(p.text).truncate().help_when_truncated(name.to_owned()).help_above().shrink().min_w(0.0);
    line(key.to_owned(), 8.0).child(icon(glyph, 16.0).color(p.icon_muted)).child(label)
}

fn manage(p: &Pal) -> El {
    text(t!("settings.extensions.manageConfig")).font(BODY).color(p.muted)
}

fn lsps<H: ConsoleHost>(p: &Pal, read: Option<&Result<(bool, Vec<Lsp>), ()>>) -> El {
    let (disabled, servers) = match read {
        Some(Ok((d, list))) => (*d, list.as_slice()),
        _ => (false, &[][..]),
    };
    let empty = servers.is_empty();
    let (title, about) = match (empty, disabled) {
        (true, true) => (t!("project.settings.extensions.lsp.disabled.title"), Some(t!("project.settings.extensions.lsp.disabled.description"))),
        (true, false) => (t!("project.settings.extensions.lsp.empty.title"), Some(t!("project.settings.extensions.lsp.empty.description"))),
        _ => (t!("project.settings.extensions.lsp.configured"), None),
    };
    let head = section_header(p, title, about, text(t!("project.settings.extensions.lsp.description")).font(BODY).color(p.muted));
    let mut c = col().key("project-settings-extension-lsps").w_full().gap(16.0).child(head);
    match read {
        None => c = c.child(text(t!("common.loading")).font(BODY).color(p.muted)),
        Some(Err(())) => {
            let (failed, retry) = (t!("project.settings.extensions.lsp.loadFailed"), t!("project.settings.extensions.lsp.retry"));
            c = c.child(load_failed_with::<H>(p, "project-lsp-failed", failed, retry, retry_project));
        }
        Some(Ok(_)) if !empty => {
            let rows = servers
                .iter()
                .map(|l| {
                    let copy = col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(text(l.name.clone()).font(NAME).color(p.text).truncate().help_when_truncated(l.name.clone()).help_above())
                        .children((!l.extensions.is_empty()).then(|| text(l.extensions.join(", ")).font(BODY).color(p.muted).wrap()));
                    let status = if l.disabled { t!("project.settings.extensions.lsp.status.disabled") } else { t!("project.settings.extensions.lsp.status.enabled") };
                    line(format!("settings-project-lsp-{}", l.name), 16.0)
                        .child(row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(icon(&ic::CODE, 16.0).color(p.icon_muted)).child(copy))
                        .child(row().gap(6.0).center_y().child(text(status).font(STATUS).color(p.muted)))
                })
                .collect();
            c = c.child(catalog_card(p, "settings-project-lsps", rows));
        }
        _ => {}
    }
    c
}
