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

    /// The mentions found in their folder's listing, each folder listed at once as Desktop's
    /// `Promise.all` does.
    async fn existing(&self, directory: &str, mentions: &[String]) -> HashSet<String> {
        let unique: HashSet<&String> = mentions.iter().collect();
        // A page has no threads: one listing after another.
        #[cfg(target_arch = "wasm32")]
        {
            let mut found = HashSet::new();
            for m in unique {
                if self.mention_exists(directory, m).await {
                    found.insert(m.clone());
                }
            }
            found
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::scope(|scope| {
            let checks: Vec<_> = unique
                .into_iter()
                .map(|m| (m, scope.spawn(move || crate::async_task::block_on_fast(self.mention_exists(directory, m)))))
                .collect();
            checks.into_iter().filter_map(|(m, check)| check.join().unwrap_or(false).then(|| m.clone())).collect()
        })
    }

    /// Whether `mention`'s folder (the session's for a bare name) lists an entry of its name; a
    /// failed listing is a no.
    async fn mention_exists(&self, directory: &str, mention: &str) -> bool {
        let target = mention.trim_end_matches(SEPARATORS);
        // `getDirectory`: the segments before the last, joined by `/`, with a trailing `/`.
        let rel_dir = target.rsplit_once(SEPARATORS).map(|(parent, _)| {
            let mut dir = parent.replace('\\', "/");
            dir.push('/');
            dir
        });
        let name = filename(target);
        crate::servers::fs::list_entries(self, directory, rel_dir.as_deref().unwrap_or(""))
            .await
            .ok()
            .flatten()
            .is_some_and(|entries| entries.iter().any(|(p, _)| filename(p) == name))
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