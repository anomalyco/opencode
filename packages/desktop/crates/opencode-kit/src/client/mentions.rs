//! The files a prompt's comments mention, attached as Desktop attaches them
//! (`composer/submit.ts:831-863`, `composer/request.ts:159-169`). A comment's `@word` may be
//! plain text such as `@here`, and the server rejects a whole prompt that attaches a missing
//! file, so only mentions found in their folder's listing go (`GET /api/fs/list`, which reads
//! no file); the rest stay text.

use std::borrow::Cow;
use std::collections::HashSet;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::Server;
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientString, lenient_arms, strict_drain_seq,
};
use crate::path::{SEPARATORS, absolute, encode_path};
use crate::prompt::{FileInput, Prompt};

impl Server {
    /// `prompt` with the files its comments mention that exist, as `file://` references
    /// under the session's folder: `directory`, else the one `session` is in. Each goes once,
    /// and not when the prompt already attaches it.
    pub(crate) async fn with_mentions<'a>(&self, directory: Option<&str>, session: &str, prompt: &'a Prompt) -> Cow<'a, Prompt> {
        let mentions = crate::quote::mentions(&prompt.comments);
        if mentions.is_empty() || prompt.command.is_some() {
            return Cow::Borrowed(prompt);
        }
        let Some(directory) = (match directory {
            Some(d) => Some(d.to_owned()),
            None => self.session_directory(session).await,
        }) else {
            return Cow::Borrowed(prompt);
        };
        let existing = self.existing(&directory, &mentions).await;
        let mut used: HashSet<String> = prompt.files.iter().map(|f| f.uri.clone()).collect();
        let found: Vec<FileInput> = mentions
            .iter()
            .filter(|m| existing.contains(*m))
            .filter_map(|m| {
                let uri = format!("file://{}", encode_path(&absolute(&directory, m)));
                used.insert(uri.clone()).then(|| FileInput { uri, name: filename(m).to_owned(), mime: Some("text/plain".into()), ..Default::default() })
            })
            .collect();
        if found.is_empty() {
            return Cow::Borrowed(prompt);
        }
        // Desktop sends `[...files, ...context, ...inline]`: these come after the typed mentions
        // and the file context, before the inline images.
        let mut out = prompt.clone();
        let at = out.files.iter().position(|f| f.inline.is_some() || f.uri.starts_with("data:") || f.uri.starts_with("media:")).unwrap_or(out.files.len());
        out.files.splice(at..at, found);
        Cow::Owned(out)
    }

    /// The mentions found in their folder's listing, grouped by normalized `rel_dir` so N mentions
    /// in one folder issue one listing (and at most one native thread) instead of N.
    async fn existing(&self, directory: &str, mentions: &[String]) -> HashSet<String> {
        let mut seen: HashSet<&String> = HashSet::new();
        let mut by_dir: rustc_hash::FxHashMap<String, (String, Vec<(&String, &str)>)> =
            rustc_hash::FxHashMap::default();
        for m in mentions {
            if !seen.insert(m) {
                continue;
            }
            let target = m.trim_end_matches(SEPARATORS);
            // `getDirectory`: segments before the last, joined by `/`, with a trailing `/`.
            let raw_dir = target.rsplit_once(SEPARATORS).map_or_else(String::new, |(parent, _)| {
                let mut dir = parent.replace('\\', "/");
                dir.push('/');
                dir
            });
            let key = crate::servers::fs::normalize_rel_dir(directory, &raw_dir);
            let wire_dir = if key.is_empty() { String::new() } else { raw_dir };
            by_dir.entry(key).or_insert_with(|| (wire_dir, Vec::new())).1.push((m, filename(target)));
        }
        let mut found = HashSet::new();
        #[cfg(target_arch = "wasm32")]
        {
            for (_, (wire_dir, items)) in by_dir {
                for m in self.matching_in_dir(directory, &wire_dir, &items).await {
                    found.insert(m);
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if by_dir.len() <= 1 {
            if let Some((_, (wire_dir, items))) = by_dir.into_iter().next() {
                found.extend(self.matching_in_dir(directory, &wire_dir, &items).await);
            }
        } else {
            let groups: Vec<_> = by_dir.into_values().collect();
            std::thread::scope(|scope| {
                let checks: Vec<_> = groups
                    .iter()
                    .map(|(wire_dir, items)| {
                        scope.spawn(move || {
                            crate::async_task::block_on_fast(self.matching_in_dir(directory, wire_dir, items))
                        })
                    })
                    .collect();
                for check in checks {
                    if let Ok(matches) = check.join() {
                        found.extend(matches);
                    }
                }
            });
        }
        found
    }

    async fn matching_in_dir(&self, directory: &str, rel_dir: &str, items: &[(&String, &str)]) -> Vec<String> {
        let Some(entries) = crate::servers::fs::list_entries(self, directory, rel_dir).await.ok().flatten() else {
            return Vec::new();
        };
        let names: HashSet<&str> = entries.iter().map(|(p, _)| filename(p)).collect();
        items.iter().filter(|(_, name)| names.contains(name)).map(|(m, _)| (*m).clone()).collect()
    }

    /// The folder `session` runs in (`GET /api/session/:id`).
    async fn session_directory(&self, session: &str) -> Option<String> {
        self.get_json_with(&format!("/api/session/{session}"), parse_session_directory_bytes)
            .await
            .ok()
            .flatten()
    }

    /// `GET /api/fs/list` (`client.file.list`): `path`'s entries under `location`, each with
    /// its name, kind, and absolute path (`listPickerDirectory`,
    /// `workspaces/selection/domain.ts:422-437`).
    pub async fn list_directory(&self, location: &str, path: &str) -> Option<crate::servers::fs::Listing> {
        crate::servers::fs::list_from_server(self, location, path).await.ok()
    }
}

fn parse_session_directory_bytes(bytes: &[u8]) -> Result<Option<String>, String> {
    struct LocationDir(Option<String>);
    impl<'de> Deserialize<'de> for LocationDir {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(LocationDir, LocationDir(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(LocationDir(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut dir = None;
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        if &*k == "directory" {
                            dir = map.next_value::<StrictLenientString>()?.0;
                        } else {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                    Ok(LocationDir(dir))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct SessionBodyDir(Option<String>);
    impl<'de> Deserialize<'de> for SessionBodyDir {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(SessionBodyDir, SessionBodyDir(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(SessionBodyDir(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut dir = None;
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        if &*k == "location" {
                            dir = map.next_value::<LocationDir>()?.0;
                        } else {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                    Ok(SessionBodyDir(dir))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct SessionDirRoot(Option<String>);
    impl<'de> Deserialize<'de> for SessionDirRoot {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(SessionDirRoot, SessionDirRoot(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(SessionDirRoot(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut has_data = false;
                    let mut data_dir = None;
                    let mut flat_dir = None;
                    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                        match &*k {
                            "data" => {
                                has_data = true;
                                data_dir = map.next_value::<SessionBodyDir>()?.0;
                            }
                            "location" => flat_dir = map.next_value::<LocationDir>()?.0,
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    Ok(SessionDirRoot(if has_data { data_dir } else { flat_dir }))
                }
            }
            d.deserialize_any(V)
        }
    }

    crate::json::from_slice::<SessionDirRoot>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

/// `getFilename`: the last segment, trailing separators ignored.
fn filename(path: &str) -> &str {
    path.trim_end_matches(SEPARATORS).rsplit(SEPARATORS).next().unwrap_or_default()
}