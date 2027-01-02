//! The index itself: the root sessions as the UI thread copied them ([`Snapshot`]), and what the
//! worker builds from them ([`Built`]).

use std::sync::Mutex;

use opencode_search::{Narrowed, SearchArena};

use super::{FIRST, RECENT, Scope, Version};

#[derive(Clone, Copy)]
pub(super) struct Row {
    pub(super) active_ms: i64,
    pub(super) archived: bool,
    pub(super) automation: bool,
    /// Index into `Built::projects`; `u32::MAX` for none.
    pub(super) project: u32,
}

/// The sessions as the UI thread copied them: each root's `title\0project` end to end, and its
/// id packed into one contiguous buffer (`id_data` + `id_ends`) to avoid per-session heap
/// allocations on the UI thread and inside `Built`.
/// An id is never matched: official matches a palette query against titles (`shell/commands/palette.ts:439-440`,
/// and the server's `title LIKE`, `core/src/session/store.ts:162`) and Home's against title and project
/// (`home/sessions/search.ts:80`); only Home looks a whole typed id up (`lookup`).
pub(super) struct Snapshot {
    pub(super) version: Version,
    pub(super) text: String,
    pub(super) id_data: String,
    pub(super) id_ends: Vec<u32>,
    pub(super) ends: Vec<u32>,
    pub(super) rows: Vec<Row>,
    pub(super) projects: Vec<Box<str>>,
}

type FirstLetterIndex = Box<[Box<[(i32, i64, u32)]>; 26]>;
pub(crate) struct Built {
    pub(super) version: Version,
    id_data: Box<str>,
    id_ends: Box<[u32]>,
    rows: Box<[Row]>,
    projects: Box<[Box<str>]>,
    arena: SearchArena,
    /// Newest first, automations left out: `[unarchived, archived]`.
    recent: [Box<[u32]>; 2],
    /// The palette's best rows for each first letter typed (unarchived), made on the worker so a
    /// one-letter query doesn't rank every row on the key.
    first: Option<FirstLetterIndex>,
    /// The rows the last query of a surface may match, so each key typed after it ranks only
    /// those (one bit a row).
    narrowed: Mutex<Option<(Scope, Narrowed)>>,
}

impl Built {
    pub(super) fn from(s: Snapshot, prepare: bool) -> Self {
        let mut arena = SearchArena::default();
        let mut start = 0;
        for &end in &s.ends {
            arena.push(&s.text[start..end as usize]);
            start = end as usize;
        }
        arena.compact();
        let mut order: Vec<u32> = (0..s.rows.len() as u32).filter(|&i| !s.rows[i as usize].automation).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(s.rows[i as usize].active_ms));
        let recent = [false, true].map(|archived| {
            order
                .iter()
                .copied()
                .filter(|&i| s.rows[i as usize].archived == archived)
                .take(RECENT)
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let mut built = Built {
            version: s.version,
            id_data: s.id_data.into_boxed_str(),
            id_ends: s.id_ends.into_boxed_slice(),
            rows: s.rows.into_boxed_slice(),
            projects: s.projects.into_boxed_slice(),
            arena,
            recent,
            first: None,
            narrowed: Mutex::new(None),
        };
        if prepare {
            let scope = Scope::Palette { archived: false };
            built.first = Some(Box::new(std::array::from_fn(|i| {
                let letter = char::from(b'a' + i as u8).to_string();
                built
                    .rank(&scope, &letter, FIRST)
                    .into_iter()
                    .map(|(score, updated, row)| (score, updated, row as u32))
                    .collect::<Vec<_>>()
                    .into_boxed_slice()
            })));
        }
        built
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let projects = self.projects.iter().fold(
            self.projects.len().saturating_mul(size_of::<Box<str>>()),
            |a, p| a.saturating_add(p.len()),
        );
        let first = self.first.as_deref().map_or(0, |arr| {
            arr.iter().fold(size_of::<[Box<[(i32, i64, u32)]>; 26]>(), |a, b| {
                a.saturating_add(b.len().saturating_mul(size_of::<(i32, i64, u32)>()))
            })
        });
        let narrowed = self.narrowed.lock().ok().and_then(|n| n.as_ref().map(|(_, n)| n.allocated_bytes())).unwrap_or(0);
        self.id_data.len()
            .saturating_add(self.id_ends.len().saturating_mul(size_of::<u32>()))
            .saturating_add(self.rows.len().saturating_mul(size_of::<Row>()))
            .saturating_add(projects)
            .saturating_add(self.arena.allocated_bytes())
            .saturating_add(self.recent[0].len().saturating_add(self.recent[1].len()).saturating_mul(size_of::<u32>()))
            .saturating_add(first)
            .saturating_add(narrowed)
    }

    fn id(&self, i: usize) -> &str {
        let start = i.checked_sub(1).map_or(0, |p| self.id_ends[p] as usize);
        &self.id_data[start..self.id_ends[i] as usize]
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn is_large(&self) -> bool {
        self.rows.len() >= super::EAGER
    }

    /// Up to `limit` session ids for `q` in `scope`, best first (newest first for an empty query).
    pub(super) fn query(&self, scope: &Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> {
        if q.trim().is_empty() {
            // Recent rows never list an archived session (`palette.ts:435-441`).
            let archived = match scope {
                Scope::CommandTitles | Scope::Sessions => false,
                Scope::Palette { archived } => *archived,
                Scope::Project { .. } | Scope::Home { .. } => return Vec::new(),
            };
            return self.recent[usize::from(archived)].iter().take(limit).map(|&i| (0, self.rows[i as usize].active_ms, self.id(i as usize).into())).collect();
        }
        // One letter of a session search: the prepared rows, and the archived ones ranked here
        // (a row that isn't archived is passed over before it is scored), best first.
        if let (Scope::Sessions, Some(_), [b]) = (scope, &self.first, q.trim().as_bytes())
            && b.is_ascii_alphabetic()
            && limit <= FIRST
        {
            let mut hits = self.query(&Scope::Palette { archived: false }, q, limit);
            hits.extend(self.query(&Scope::Palette { archived: true }, q, limit));
            hits.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
            return hits;
        }
        if let (Scope::Palette { archived: false } | Scope::CommandTitles, Some(first), [b]) = (scope, &self.first, q.trim().as_bytes())
            && b.is_ascii_alphabetic()
            && limit <= FIRST
        {
            return first[usize::from(b.to_ascii_lowercase() - b'a')]
                .iter()
                .take(limit)
                .map(|&(score, updated, row)| (score, updated, self.id(row as usize).into()))
                .collect();
        }
        self.rank(scope, q, limit).into_iter().map(|(score, updated, i)| (score, updated, self.id(i).into())).collect()
    }

    fn rank(&self, scope: &Scope, q: &str, limit: usize) -> Vec<(i32, i64, usize)> {
        let project = match scope {
            Scope::Home { project: Some(p) } | Scope::Project { project: p, .. } => Some(self.projects.iter().position(|x| &**x == p).map_or(u32::MAX - 1, |i| i as u32)),
            _ => None,
        };
        let within = |r: &Row| match scope {
            Scope::CommandTitles => !r.archived,
            Scope::Palette { archived } => r.archived == *archived,
            Scope::Sessions => true,
            Scope::Project { archived, .. } => project.is_some_and(|p| r.project == p) && archived.is_none_or(|a| r.archived == a),
            Scope::Home { .. } => !r.archived && project.is_none_or(|p| r.project == p),
        };
        // The palette matches titles; Home titles and projects.
        let context = |i: usize| within(&self.rows[i]).then(|| (0, self.rows[i].active_ms));
        let mut guard = self.narrowed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Another surface's rows were kept for another context: start over.
        let narrowed = match guard.take() {
            Some((kept, n)) if kept == *scope => n,
            _ => Narrowed::default(),
        };
        let (scope, narrowed) = guard.insert((scope.clone(), narrowed));
        match scope {
            Scope::CommandTitles => self.arena.ranked_titles_narrowed(q, limit, context, narrowed),
            Scope::Palette { .. } | Scope::Sessions | Scope::Project { .. } => self.arena.ranked_scored_in_narrowed(q, limit, 1, context, narrowed),
            Scope::Home { .. } => self.arena.ranked_scored_in_narrowed(q, limit, 2, context, narrowed),
        }
    }
}
