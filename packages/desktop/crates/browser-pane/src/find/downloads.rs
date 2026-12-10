//! Agent file uploads and drops, page downloads and the human Save dialogs for a [`crate::BrowserHost`].

use std::path::PathBuf;

use crate::protocol::{DownloadFile, DownloadSaveRequest, HostMsg};

impl crate::BrowserHost {
    /// Sends confined `UploadFiles` for files staged in `<profile>/opencode-page-uploads/<tab_id>/`.
    pub fn upload_files(&mut self, tab_id: u64, backend_node_id: i64, files: Vec<String>, session_id: Option<String>, frame_id: Option<String>) -> Result<u64, String> {
        if !self.engine_agent_files() {
            return Err("File uploads require an updated browser engine.".into());
        }
        Ok(self.send_request(|request_id| HostMsg::UploadFiles { tab_id, request_id, backend_node_id, files, session_id, frame_id }))
    }

    /// Sends confined `DropFiles` at page point `(x, y)` for files staged like [`Self::upload_files`].
    pub fn drop_files(&mut self, tab_id: u64, x: f64, y: f64, files: Vec<String>) -> Result<u64, String> {
        if !self.engine_agent_files() {
            return Err("File drops require an updated browser engine.".into());
        }
        Ok(self.send_request(|request_id| HostMsg::DropFiles { tab_id, request_id, x, y, files }))
    }

    /// The engine's profile folder holding `opencode-page-uploads/` (`OPENCODE_BROWSER_PROFILE`,
    /// else the configured profile, else the shared one).
    pub fn uploads_profile_dir(&self) -> Option<PathBuf> {
        #[cfg(feature = "engine")]
        {
            if let Some(p) = std::env::var_os(crate::profile::PROFILE_ENV).filter(|v| !v.is_empty()) {
                return Some(PathBuf::from(p));
            }
            Some(self.profile_dir.clone().unwrap_or_else(crate::profile::shared_profile_dir))
        }
        #[cfg(not(feature = "engine"))]
        {
            self.profile_dir.clone()
        }
    }

    pub fn has_download_save_requests(&self) -> bool { !self.download_save_requests.is_empty() }

    pub fn pop_download_save_request(&mut self) -> Option<DownloadSaveRequest> {
        self.download_save_requests.pop_front()
    }

    pub fn answer_download_save(&mut self, tab_id: u64, id: u64, path: Option<String>) {
        self.send(HostMsg::AnswerDownloadSave { tab_id, id, path });
    }

    /// Cancels and removes all queued human Save dialogs belonging to `tab_id`.
    pub(crate) fn cancel_download_save_requests(&mut self, tab_id: u64) {
        let mut cancel_ids = Vec::new();
        self.download_save_requests.retain(|r| {
            if r.tab_id == tab_id {
                cancel_ids.push(r.id);
                false
            } else {
                true
            }
        });
        for req_id in cancel_ids {
            self.send(HostMsg::AnswerDownloadSave { tab_id, id: req_id, path: None });
        }
    }

    /// Confines agent-readable downloads to the exact per-context staging root owned by this app:
    /// - `Default` tabs: `<profile>/opencode-page-downloads/<tab_id>/<file_id>/<file>` (or throwaway
    ///   `<profile>-throwaway/pid-*/opencode-page-downloads/<tab_id>/<file_id>/<file>`).
    /// - Isolated (`RemoteServer` / `Private`) tabs:
    ///   `<profile>-isolated-downloads/pid-<digits>/<tab_id>/<file_id>/<file>` (strictly off `<profile>`).
    /// Rejects non-`agent_driven` tabs, `Preview`/`Artifact` tabs, symlinks/reparse points, and
    /// any path outside the tab's own context staging directory.
    pub fn download_path(&self, tab_id: u64, file: &DownloadFile) -> Option<PathBuf> {
        #[cfg(feature = "engine")]
        {
            const DOWNLOADS_DIR: &str = "opencode-page-downloads";
            let tab = self.tabs.iter().find(|t| t.id == tab_id)?;
            if !tab.prompts.agent_driven
                || tab.preview.is_some()
                || matches!(
                    tab.context,
                    crate::protocol::ContextKind::Preview { .. } | crate::protocol::ContextKind::Artifact { .. }
                )
            {
                return None;
            }
            let fpath = std::path::Path::new(&file.path);
            if !std::fs::symlink_metadata(fpath).is_ok_and(|m| m.is_file())
                || crate::installer::is_reparse_or_symlink(fpath)
            {
                return None;
            }
            let profile = std::fs::canonicalize(crate::profile::for_spawn(self.profile_dir.as_deref())?).ok()?;
            let path = std::fs::canonicalize(&file.path).ok()?;
            let folder = path.parent()?;
            let tab_dir = folder.parent()?;
            let dir = tab_dir.parent()?;
            let root = dir.parent()?;
            if folder.file_name()? != file.id.as_str()
                || tab_dir.file_name()? != tab_id.to_string().as_str()
                || !path.is_file()
            {
                return None;
            }
            let profile_name = profile.file_name()?.to_string_lossy();
            let ours = if tab.context.is_isolated() {
                let iso_name = format!("{profile_name}-isolated-downloads");
                let is_pid = dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_prefix("pid-"))
                    .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
                is_pid
                    && root.file_name().map(|n| n.to_string_lossy()) == Some(iso_name.into())
                    && root.parent() == profile.parent()
            } else {
                let throwaway = format!("{profile_name}-throwaway");
                dir.file_name()? == DOWNLOADS_DIR
                    && (root == profile
                        || (root.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy())
                            == Some(throwaway.into())
                            && root.parent()?.parent() == profile.parent()))
            };
            ours.then_some(path)
        }
        #[cfg(not(feature = "engine"))]
        {
            let _ = (tab_id, file);
            None
        }
    }
}
