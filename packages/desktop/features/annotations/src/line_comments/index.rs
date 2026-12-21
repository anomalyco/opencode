//! Lazy per-file index for [`super::SessionComments::on_file`].

use std::cell::OnceCell;
use std::collections::HashMap;
use std::mem::size_of;
use std::slice::Iter;

use super::LineComment;

/// Skip allocating the index until a session holds more than this many comments; a linear scan
/// over `<= 8` entries avoids `HashMap` setup and path-key clones in the common case.
const FILE_INDEX_THRESHOLD: usize = 8;

/// Lazy `file -> ascending indices in list`, dropped whenever `list` is shrunk, reordered,
/// replaced, or pruned.
#[derive(Default)]
pub(super) struct FileIndex(OnceCell<HashMap<String, Vec<usize>>>);

enum OnFile<'a> {
    Scan {
        iter: Iter<'a, LineComment>,
        path: &'a str,
    },
    Indexed {
        list: &'a [LineComment],
        indices: Iter<'a, usize>,
    },
}

impl<'a> Iterator for OnFile<'a> {
    type Item = &'a LineComment;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Scan { iter, path } => {
                let path = *path;
                iter.find(|c| c.file == path)
            }
            Self::Indexed { list, indices } => {
                let &i = indices.next()?;
                let slice = *list;
                slice.get(i)
            }
        }
    }
}

fn insert(map: &mut HashMap<String, Vec<usize>>, file: &str, idx: usize) {
    if let Some(rows) = map.get_mut(file) {
        rows.push(idx);
    } else {
        map.insert(file.to_owned(), vec![idx]);
    }
}

impl FileIndex {
    pub(super) fn is_built(&self) -> bool {
        self.0.get().is_some()
    }

    pub(super) fn clear(&mut self) -> bool {
        self.0.take().is_some()
    }

    pub(super) fn push(&mut self, file: &str, idx: usize) {
        if let Some(map) = self.0.get_mut() {
            insert(map, file, idx);
        }
    }

    pub(super) fn on_file<'a>(
        &'a self,
        list: &'a [LineComment],
        path: &'a str,
    ) -> impl Iterator<Item = &'a LineComment> + 'a {
        if list.len() <= FILE_INDEX_THRESHOLD {
            return OnFile::Scan {
                iter: list.iter(),
                path,
            };
        }
        let map = self.0.get_or_init(|| {
            let mut map = HashMap::new();
            for (idx, comment) in list.iter().enumerate() {
                insert(&mut map, &comment.file, idx);
            }
            map
        });
        let indices = match map.get(path) {
            Some(rows) => rows.as_slice(),
            None => &[],
        };
        OnFile::Indexed {
            list,
            indices: indices.iter(),
        }
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let Some(map) = self.0.get() else {
            return 0;
        };
        let mut total = map
            .capacity()
            .saturating_mul(size_of::<(String, Vec<usize>)>() + 1);
        for (file, rows) in map {
            total = total
                .saturating_add(file.capacity())
                .saturating_add(rows.capacity().saturating_mul(size_of::<usize>()));
        }
        total
    }
}
