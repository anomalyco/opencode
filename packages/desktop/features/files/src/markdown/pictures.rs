//! Pictures for a rendered Markdown file's images (`![alt](src)`), as a reply in its session
//! shows them: from the host's Markdown picture store, with `src` resolving as the file's links
//! do (against the file's own folder).

use std::rc::Rc;

use rune::Image;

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

    /// The picture for image `src` written in a file in folder `base` (relative to the session's
    /// folder, or absolute for a file outside it).
    pub(crate) fn read(&self, base: &str, src: &str) -> Option<Image> {
        let read = &self.pictures.read;
        match classify(src, base, &self.directory, &self.home) {
            Link::Inside { path, .. } if !self.directory.is_empty() => {
                read(Some(&self.directory), &path)
            }
            Link::Outside { path, .. } | Link::Machine { path, .. } | Link::Web(path) => {
                read(None, &path)
            }
            Link::Inside { .. } | Link::Heading(_) | Link::Skill { .. } => None,
        }
    }
}
