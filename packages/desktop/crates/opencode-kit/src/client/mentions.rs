//! The files a prompt's comments mention, attached as Desktop attaches them
//! (`composer/submit.ts:831-863`, `composer/request.ts:159-169`). A comment's `@word` may be
//! plain text such as `@here`, and the server rejects a whole prompt that attaches a missing
//! file, so only mentions found in their folder's listing go (`GET /api/fs/list`, which reads
//! no file); the rest stay text.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::Server;
use crate::async_task::BoxFuture;
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientString, lenient_arms, strict_drain_seq,
};
use crate::path::{SEPARATORS, absolute, encode_path};
use crate::prompt::{FileInput, Prompt};

struct MentionGroup<'a> {
    wire_dir: String,
    items: Vec<(&'a String, &'a str)>,
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn collect_mentions(prompt: &Prompt) -> Vec<String> {
    if prompt.command.is_some() {
        return Vec::new();
    }
    crate::quote::mentions(&prompt.comments)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn attach_mentions<'a>(
    prompt: &'a Prompt,
    directory: &str,
    mentions: &[String],
    existing: &HashSet<String>,
) -> Cow<'a, Prompt> {
    let mut used: HashSet<String> = prompt.files.iter().map(|f| f.uri.clone()).collect();
    let found: Vec<FileInput> = mentions
        .iter()
        .filter(|m| existing.contains(*m))
        .filter_map(|m| {
            let uri = format!("file://{}", encode_path(&absolute(directory, m)));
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

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn group_mentions_by_dir<'a>(directory: &str, mentions: &'a [String]) -> Vec<MentionGroup<'a>> {
    let mut seen: HashSet<&String> = HashSet::new();
    let mut by_dir: HashMap<String, MentionGroup<'a>> = HashMap::new();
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
        by_dir
            .entry(key)
            .or_insert_with(|| MentionGroup { wire_dir, items: Vec::new() })
            .items
            .push((m, filename(target)));
    }
    let mut groups: Vec<(String, MentionGroup<'a>)> = by_dir.into_iter().collect();
    groups.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    groups.into_iter().map(|(_, group)| group).collect()
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn filter_matching_mentions(
    res: Result<Option<Vec<(String, bool)>>, crate::wire_error::WireError>,
    items: &[(&String, &str)],
) -> Vec<String> {
    let Some(entries) = res.ok().flatten() else {
        return Vec::new();
    };
    let names: HashSet<&str> = entries.iter().map(|(p, _)| filename(p)).collect();
    items.iter().filter(|(_, name)| names.contains(name)).map(|(m, _)| (*m).clone()).collect()
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn session_path(session: &str) -> String {
    format!("/api/session/{session}")
}

impl Server {
    /// `prompt` with the files its comments mention that exist, as `file://` references
    /// under the session's folder: `directory`, else the one `session` is in. Each goes once,
    /// and not when the prompt already attaches it.
    pub(crate) async fn with_mentions<'a>(&self, directory: Option<&str>, session: &str, prompt: &'a Prompt) -> Cow<'a, Prompt> {
        self.with_mentions_boxed(directory, session, prompt).await
    }

    #[inline(never)]
    fn with_mentions_boxed<'a, 'p: 'a>(
        &'a self,
        directory: Option<&'a str>,
        session: &'a str,
        prompt: &'p Prompt,
    ) -> BoxFuture<'a, Cow<'p, Prompt>> {
        Box::pin(async move {
            let mentions = collect_mentions(prompt);
            if mentions.is_empty() {
                return Cow::Borrowed(prompt);
            }
            let Some(directory) = (match directory {
                Some(d) => Some(d.to_owned()),
                None => self.session_directory(session).await,
            }) else {
                return Cow::Borrowed(prompt);
            };
            let existing = self.existing(&directory, &mentions).await;
            attach_mentions(prompt, &directory, &mentions, &existing)
        })
    }

    /// The mentions found in their folder's listing, grouped by normalized `rel_dir` so N mentions
    /// in one folder issue one listing (and at most one native thread) instead of N.
    async fn existing(&self, directory: &str, mentions: &[String]) -> HashSet<String> {
        let groups = group_mentions_by_dir(directory, mentions);
        let mut found = HashSet::new();
        #[cfg(target_arch = "wasm32")]
        {
            for group in groups {
                found.extend(self.matching_in_dir(directory, &group.wire_dir, &group.items).await);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if groups.len() <= 1 {
            if let Some(group) = groups.into_iter().next() {
                found.extend(self.matching_in_dir(directory, &group.wire_dir, &group.items).await);
            }
        } else {
            std::thread::scope(|scope| {
                let checks: Vec<_> = groups
                    .iter()
                    .map(|group| {
                        scope.spawn(move || {
                            crate::async_task::block_on_fast(self.matching_in_dir(directory, &group.wire_dir, &group.items))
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

    #[inline(never)]
    fn matching_in_dir<'a>(
        &'a self,
        directory: &'a str,
        rel_dir: &'a str,
        items: &'a [(&'a String, &'a str)],
    ) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            let res = crate::servers::fs::list_entries(self, directory, rel_dir).await;
            filter_matching_mentions(res, items)
        })
    }

    /// The folder `session` runs in (`GET /api/session/:id`).
    async fn session_directory(&self, session: &str) -> Option<String> {
        let path = session_path(session);
        let res = self.get_json_with(&path, parse_session_directory_bytes).await;
        drop(path);
        res.ok().flatten()
    }

    /// `GET /api/fs/list` (`client.file.list`): `path`'s entries under `location`, each with
    /// its name, kind, and absolute path (`listPickerDirectory`,
    /// `workspaces/selection/domain.ts:422-437`).
    pub async fn list_directory(&self, location: &str, path: &str) -> Option<crate::servers::fs::Listing> {
        crate::servers::fs::list_from_server(self, location, path).await.ok()
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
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