//! Pictures for a rendered Markdown file's images (`![alt](src)`), as a reply in its session
//! shows them: from the host's Markdown picture store, with `src` resolving as the file's links
//! do (against the file's own folder).

use std::rc::Rc;

use rune::{Image, Spring};

use crate::FilesHost;
use crate::links::{Link, classify, link_directory};

/// Reads a picture: `(Some(directory), path)` for a path relative to the session's folder,
/// `(None, path)` for an absolute path, a machine's path or a web URL. `None` while there is
/// none to show (still fetching, an unknown type, a failed read).
pub type ReadPicture = Rc<dyn Fn(Option<&str>, &str) -> Option<Image>>;

/// The host's Markdown picture store, as [`FilesHost::markdown_pictures`] lends it.
#[derive(Clone)]
pub struct Pictures {
    /// Changes whenever a picture lands or decodes: rows that draw images build again on it.
    pub version: u64,
    pub read: ReadPicture,
    /// Shared-element id of the image currently open in the lightbox, if any.
    pub viewing: Option<String>,
    /// Flight spring matching the timeline image viewer.
    pub flight: Spring,
}

/// Pictures for the files of one session: the store and where its links resolve.
#[derive(Clone)]
pub(crate) struct FilePictures {
    pictures: Pictures,
    directory: Rc<str>,
    home: Rc<str>,
}

impl FilePictures {
    pub(crate) fn new(host: &dyn FilesHost, sid: &str) -> Option<Self> {
        let pictures = host.markdown_pictures()?;
        Some(Self {
            pictures,
            directory: Rc::from(link_directory(host, sid)),
            home: Rc::from(host.home_directory().as_ref()),
        })
    }

    pub(crate) fn version(&self) -> u64 {
        self.pictures.version
    }

    pub(crate) fn flight(&self) -> Spring {
        self.pictures.flight
    }

    pub(crate) fn is_viewing(&self, id: &str) -> bool {
        self.pictures.viewing.as_deref() == Some(id)
    }

    /// The currently viewed image id when it belongs to `(sid, path)`, avoiding rebuilds when
    /// unrelated timeline or other-file images open in the lightbox.
    pub(crate) fn viewing_for(&self, sid: &str, path: &str) -> Option<&str> {
        let id = self.pictures.viewing.as_deref()?;
        let rest = id.strip_prefix("file-md-image:")?;
        let rest = rest.strip_prefix(sid)?.strip_prefix(':')?;
        rest.strip_prefix(path)?.strip_prefix(':')?;
        Some(id)
    }

    /// Resolves image `src` written in a file in folder `base` to `(directory, path)` for the
    /// Markdown picture store.
    pub(crate) fn resolve(&self, base: &str, src: &str) -> Option<(Option<String>, String)> {
        match classify(src, base, &self.directory, &self.home) {
            Link::Inside { path, .. } if !self.directory.is_empty() => {
                Some((Some(self.directory.to_string()), path))
            }
            Link::Outside { path, .. } | Link::Machine { path, .. } | Link::Web(path) => {
                Some((None, path))
            }
            Link::Inside { .. } | Link::Heading(_) | Link::Skill { .. } => None,
        }
    }

    /// The picture for image `src` written in a file in folder `base` (relative to the session's
    /// folder, or absolute for a file outside it).
    pub(crate) fn read(&self, base: &str, src: &str) -> Option<Image> {
        let (dir, path) = self.resolve(base, src)?;
        (self.pictures.read)(dir.as_deref(), &path)
    }
}
