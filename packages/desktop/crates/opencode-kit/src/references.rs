//! A project's reference roots through `GET /api/reference` (`Reference.Service.list`): the
//! named directories a server's config `references` map adds to a project, each resolved by the
//! server to one absolute path (a local folder; `git`-typed entries resolve to the server's
//! cache clone and carry no project files of their own). References are per location: the
//! endpoint runs inside the request location's instance, so `directory` selects whose config's
//! references are listed. The response is the standard `{ location, data }` envelope.

use serde::Deserialize;

use crate::client::Server;
use crate::json;
use crate::wire_error::{WireError, WireKind};

/// How a reference resolves (`Reference.Source`), tagged by `type`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type")]
pub enum ReferenceSource {
    /// A folder on the server's disk; `Info.path` is its absolute path.
    #[serde(rename = "local")]
    Local,
    /// A remote repository the server clones into its cache (`Repository.cachePath`) and
    /// refreshes daily; `path` points inside that clone, so it is not a project folder.
    #[serde(rename = "git")]
    Git {
        #[serde(default)]
        repository: String,
        #[serde(default)]
        branch: Option<String>,
    },
}

/// One named reference (`Reference.Info`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReferenceInfo {
    pub name: String,
    /// The server-resolved absolute path (a local folder, or a git reference's cache clone).
    pub path: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default = "default_local_source")]
    pub source: ReferenceSource,
}

/// Servers older than the typed `source` field answered plain `{ name, path }` entries; those
/// entries are local folders by definition.
fn default_local_source() -> ReferenceSource {
    ReferenceSource::Local
}

/// A reference root a panel can list: a local, non-hidden reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalRoot {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
}

impl LocalRoot {
    /// The section subtitle: the configured description, else the path's basename.
    pub fn label(&self) -> &str {
        self.description.as_deref().unwrap_or_else(|| crate::path::basename(&self.path))
    }
}

/// `GET /api/reference` for `directory`'s project: every named reference, hidden and git-typed
/// entries included (callers filter through [`local_roots`]).
pub async fn list(server: &Server, directory: &str) -> Result<Vec<ReferenceInfo>, WireError> {
    let url = format!(
        "/api/reference?location%5Bdirectory%5D={}",
        crate::client::encode_component(directory),
    );
    let bytes = server.get_bytes(&url).await?;
    let envelope: Envelope = json::from_slice(&bytes)
        .map_err(|error| WireError::new("GET", "/api/reference", WireKind::Shape(error.to_string())))?;
    envelope
        .data
        .ok_or_else(|| WireError::new("GET", "/api/reference", WireKind::Shape("no data".to_owned())))
}

/// The references a panel shows as roots: `type: "local"`, not `hidden`, ordered by name.
pub fn local_roots(infos: &[ReferenceInfo]) -> Vec<LocalRoot> {
    let mut roots: Vec<LocalRoot> = infos
        .iter()
        .filter(|info| {
            if info.hidden == Some(true) {
                return false;
            }
            matches!(info.source, ReferenceSource::Local)
        })
        .map(|info| LocalRoot {
            name: info.name.clone(),
            path: info.path.clone(),
            description: info.description.clone(),
        })
        .collect();
    roots.sort_by(|left, right| left.name.cmp(&right.name));
    roots
}

/// The main root's display name: its directory's basename (`…/performance-dsp` →
/// `performance-dsp`, `main` when empty). It never yields to a reference root (Asa, slice 3г).
pub fn main_display(directory: &str) -> String {
    let base = crate::path::basename(directory);
    if base.is_empty() { "main".to_owned() } else { base.to_owned() }
}

/// Panel-visible reference root names, unique among themselves and against `reserved` (the
/// main root's display name): each root's basename, else its configured alias, else the alias
/// with a numeric suffix. Pairs stay in `roots` order; the chain is deterministic.
pub fn display_names<'a>(roots: &'a [LocalRoot], reserved: &str) -> Vec<(String, &'a LocalRoot)> {
    let mut chosen: Vec<String> = Vec::with_capacity(roots.len());
    let mut out = Vec::with_capacity(roots.len());
    for root in roots {
        let base = crate::path::basename(&root.path).to_owned();
        let free = |name: &str| !name.is_empty() && name != reserved && !chosen.iter().any(|c| c == name);
        let name = if free(&base) {
            base
        } else if free(&root.name) {
            root.name.clone()
        } else {
            let mut n = 2u32;
            loop {
                let candidate = format!("{}-{n}", root.name);
                if free(&candidate) {
                    break candidate;
                }
                n += 1;
            }
        };
        chosen.push(name.clone());
        out.push((name, root));
    }
    out
}

/// The canonical panel path of a file under reference `alias`: `@<alias>/<rel>` (an empty `rel`
/// names the root itself). Server aliases never contain `/`, whitespace, a backtick, or a comma
/// (`validAlias`, config/plugin/reference.ts:54), so the first `/` after `@` always ends the
/// alias; `parse` is the inverse. Main-root files never carry the prefix.
pub fn format_reference_path(alias: &str, rel: &str) -> String {
    if rel.is_empty() {
        format!("@{alias}/")
    } else {
        format!("@{alias}/{rel}")
    }
}

/// Splits `@<alias>/<rel>` into `(alias, rel)`. `None` for anything else — a `@x` with no `/`,
/// or a path without the `@` prefix — which the caller treats as a main-root path.
pub fn parse_reference_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix('@')?;
    let (alias, rel) = rest.split_once('/')?;
    Some((alias, rel))
}

/// One panel's reference catalog for one `(server, directory)` (Asa Q3): the fetched roots,
/// their revision, and an explicit load state. Fetching stays with the holder — the feature
/// spawns its request and feeds the answer back through [`ReferenceCatalog::load`]; the catalog
/// owns the state machine and the revision the panel reacts to.
#[derive(Debug, Default)]
pub struct ReferenceCatalog {
    state: CatalogState,
    roots: Vec<LocalRoot>,
    rev: u64,
    /// A `reference.updated` arrived after the in-flight fetch was asked: its answer still
    /// lands (best-known roots apply), but the catalog returns to `Idle` so the next shown
    /// panel pass refetches past the event.
    dirty: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

impl ReferenceCatalog {
    /// The catalog is empty and nothing is in flight: the holder should fetch when shown.
    pub fn is_idle(&self) -> bool {
        self.state == CatalogState::Idle
    }

    pub fn is_loading(&self) -> bool {
        self.state == CatalogState::Loading
    }

    pub fn is_ready(&self) -> bool {
        self.state == CatalogState::Ready
    }

    pub fn is_failed(&self) -> bool {
        self.state == CatalogState::Failed
    }

    /// Marks a fetch as started; the holder spawns it.
    pub fn mark_loading(&mut self) {
        self.state = CatalogState::Loading;
    }

    /// Marks the last fetch failed; the holder may retry (panel reopen, reconnect, event).
    pub fn mark_failed(&mut self) {
        self.state = CatalogState::Failed;
    }

    /// Lands a server answer: applies [`local_roots`]' filter exactly once and bumps `rev`. A
    /// catalog an event marked [`ReferenceCatalog::invalidate`]-dirty goes back to `Idle`
    /// instead of `Ready`, so the holder refetches past the event on its next pass.
    pub fn load(&mut self, infos: &[ReferenceInfo]) {
        self.roots = local_roots(infos);
        self.rev = self.rev.wrapping_add(1).max(1);
        self.state = if self.dirty {
            self.dirty = false;
            CatalogState::Idle
        } else {
            CatalogState::Ready
        };
    }

    /// `reference.updated` arrived: `rev` bumps so holders observing the revision drop caches
    /// keyed on it, and the catalog re-asks — now when idle, after the in-flight answer lands
    /// when one was in flight. Returns whether a refetch is wanted right away.
    pub fn invalidate(&mut self) -> bool {
        self.rev = self.rev.wrapping_add(1).max(1);
        self.dirty = true;
        if self.state == CatalogState::Loading {
            return false;
        }
        self.state = CatalogState::Idle;
        true
    }

    /// The visible reference roots (local, non-hidden, name-ordered).
    pub fn roots(&self) -> &[LocalRoot] {
        &self.roots
    }

    /// The local root named `alias`, if the server listed one.
    pub fn root(&self, alias: &str) -> Option<&LocalRoot> {
        self.roots.iter().find(|root| root.name == alias)
    }

    /// Monotonic revision of the loaded root set; a holder's derived state keyed on it rebuilds
    /// when the revision changes.
    pub fn rev(&self) -> u64 {
        self.rev
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    data: Option<Vec<ReferenceInfo>>,
}
