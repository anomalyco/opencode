//! Indexed visual media assets of the few sessions whose gallery was opened (`GET /api/experimental/session/:id/asset`).
//! Unsynced sessions hold `None` and ignore `session.asset.*` events completely.

use std::time::Duration;

use opencode_api::generated::{
    ServiceUnavailableError, SessionAssetAddedData, SessionAssetInfo, SessionAssetRemovedData, SessionAssetType,
    SessionID, SessionNotFoundError,
};

use crate::changes::Touched;
use crate::core::Effect;
use crate::reads::ReadKey;
use crate::sessions::SessionKey;
use crate::state::{Error, Overlay, State, session_not_found};

/// Trailing window that coalesces bursts of `session.asset.added` / `removed` events into one re-list.
pub const SETTLE: Duration = Duration::from_millis(200);
pub(crate) const PAGE_LIMIT: i64 = 200;
pub(crate) const MAX_PAGES: usize = 20;
const MAX_SESSIONS: usize = 8;

/// State of a session's indexed media assets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AssetStatus<'a> {
    Unloaded,
    Loading,
    /// Loaded items in server order, plus whether a refresh is currently in flight.
    Ready(&'a [SessionAssetInfo], bool),
    /// The server does not expose `session_asset` (flag off or unrouted).
    Unavailable,
}

#[derive(Default)]
pub(crate) struct SessionAssets {
    items: Vec<SessionAssetInfo>,
    loaded: bool,
    in_flight: Option<u64>,
    overlay: Option<Overlay<SessionAssetInfo>>,
    dirty_structure: bool,
    error: Option<Error>,
}

pub(crate) struct AssetRead {
    pub(crate) session: SessionID,
    pub(crate) token: u64,
    pub(crate) started: u64,
}

fn is_visual(asset: &SessionAssetInfo) -> bool {
    matches!(asset.r#type, SessionAssetType::Image | SessionAssetType::Video)
}

/// Whether `error` means `session_asset` is disabled (`503`) or unrouted (`404` other than `SessionNotFoundError`).
pub(crate) fn is_assets_unavailable(error: &opencode_api::error::Error) -> bool {
    match error {
        opencode_api::error::Error::Declared(declared) => {
            if declared.is::<ServiceUnavailableError>() {
                return declared
                    .body
                    .get("service")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|service| service == "session_asset");
            }
            declared.status == 404 && !declared.is::<SessionNotFoundError>()
        }
        opencode_api::error::Error::UnexpectedStatus { status } | opencode_api::error::Error::Status { status, .. } => {
            matches!(status, 404 | 503)
        }
        _ => false,
    }
}

impl State {
    pub fn assets(&self, id: &SessionID) -> AssetStatus<'_> {
        if self.assets_unavailable {
            return AssetStatus::Unavailable;
        }
        match self.sessions.get(id).and_then(|session| session.assets.as_ref()) {
            Some(assets) if assets.loaded => AssetStatus::Ready(&assets.items, assets.in_flight.is_some()),
            Some(assets) if assets.in_flight.is_some() => AssetStatus::Loading,
            _ => AssetStatus::Unloaded,
        }
    }

    pub fn assets_unavailable(&self) -> bool {
        self.assets_unavailable
    }

    pub fn asset_error(&self, id: &SessionID) -> Option<&Error> {
        self.sessions.get(id).and_then(|session| session.assets.as_ref()).and_then(|assets| assets.error.as_ref())
    }

    /// Starts a paginated asset list for `id`, returning the read descriptor and up to two superseded settle timers
    /// (for `id` itself and any LRU-evicted session). Returns `None` when unavailable or already in flight.
    pub(crate) fn begin_asset_read(&mut self, id: &SessionID) -> Option<(AssetRead, [Option<u64>; 2])> {
        if self.assets_unavailable {
            return None;
        }
        let key = self.sessions.entry(id);
        if self.sessions[key].assets.as_ref().is_some_and(|assets| assets.in_flight.is_some()) {
            return None;
        }
        let token = self.token();
        let started = self.deletion_epoch;
        let cancelled = self.settling.remove(&ReadKey::Assets(key));
        let assets = self.sessions[key].assets.get_or_insert_with(SessionAssets::default);
        assets.in_flight = Some(token);
        assets.overlay = Some(Overlay::new(token));
        assets.dirty_structure = false;
        assets.error = None;
        let evicted = self.touch_asset_lru(key);
        self.touch_key(key, Touched::ASSETS);
        Some((AssetRead { session: id.clone(), token, started }, [cancelled, evicted]))
    }

    fn touch_asset_lru(&mut self, key: SessionKey) -> Option<u64> {
        self.assets_order.shift_remove(&key);
        self.assets_order.insert(key);
        if self.assets_order.len() <= MAX_SESSIONS {
            return None;
        }
        let oldest = self.assets_order.shift_remove_index(0)?;
        let timer = self.settling.remove(&ReadKey::Assets(oldest));
        if let Some(session) = self.sessions.live_mut(oldest) {
            session.assets = None;
            self.touch_key(oldest, Touched::ASSETS);
        }
        timer
    }

    pub(crate) fn finish_asset_read(
        &mut self,
        read: AssetRead,
        result: Result<Vec<SessionAssetInfo>, Error>,
        effects: &mut Vec<Effect>,
    ) {
        let AssetRead { session, token, started } = read;
        if self.deleted_since(&session, started) {
            return;
        }
        let Some(key) = self.sessions.key(&session) else { return };
        let Some((overlay, dirty_structure)) =
            self.sessions[key].assets.as_mut().filter(|assets| assets.in_flight == Some(token)).map(|assets| {
                assets.in_flight = None;
                (assets.overlay.take(), std::mem::take(&mut assets.dirty_structure))
            })
        else {
            return;
        };
        match result {
            Err(error) if is_assets_unavailable(&error) => self.mark_assets_unavailable(key),
            Err(error) if session_not_found(&error).is_some() => {
                self.evict_missing(&error);
                if let Some(assets) = self.sessions.live_mut(key).and_then(|record| record.assets.as_mut()) {
                    assets.error = Some(error);
                    self.touch_key(key, Touched::ASSETS);
                }
            }
            Err(error) => {
                if let Some(assets) = self.sessions[key].assets.as_mut() {
                    assets.error = Some(error);
                }
                self.touch_key(key, Touched::ASSETS);
            }
            Ok(mut snapshot) => {
                let mut needs_relist = dirty_structure;
                match overlay.and_then(Overlay::into_changes) {
                    None => needs_relist = true,
                    Some(changes) => {
                        for (id, change) in changes {
                            match change {
                                Some(asset) => {
                                    if let Some(existing) = snapshot.iter_mut().find(|item| item.id == id) {
                                        if asset.time.updated >= existing.time.updated {
                                            *existing = asset;
                                        }
                                    } else if !covered_by_distinct(&snapshot, &asset) {
                                        needs_relist = true;
                                    }
                                }
                                None => {
                                    if let Some(pos) = snapshot.iter().position(|item| item.id == id) {
                                        snapshot.remove(pos);
                                        needs_relist = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(assets) = self.sessions[key].assets.as_mut() {
                    assets.items = snapshot;
                    assets.loaded = true;
                    assets.error = None;
                }
                self.touch_key(key, Touched::ASSETS);
                if needs_relist {
                    effects.push(Effect::Assets(session));
                }
            }
        }
    }

    fn mark_assets_unavailable(&mut self, trigger: SessionKey) {
        self.assets_unavailable = true;
        let keys: Vec<SessionKey> = self.assets_order.drain(..).collect();
        let mut touched_trigger = false;
        for key in keys {
            touched_trigger |= key == trigger;
            self.settling.remove(&ReadKey::Assets(key));
            if let Some(session) = self.sessions.live_mut(key) {
                session.assets = None;
                self.touch_key(key, Touched::ASSETS);
            }
        }
        if !touched_trigger && let Some(session) = self.sessions.live_mut(trigger) {
            session.assets = None;
            self.touch_key(trigger, Touched::ASSETS);
        }
    }

    pub(crate) fn on_asset_added(&mut self, data: &SessionAssetAddedData, effects: &mut Vec<Effect>) {
        if !is_visual(&data.asset) {
            return;
        }
        let Some(assets) = self.sessions.get_mut(&data.session_id).and_then(|session| session.assets.as_mut()) else {
            return;
        };
        if let Some(overlay) = assets.overlay.as_mut() {
            overlay.record(&data.asset.id, Some(data.asset.clone()));
            return;
        }
        if !assets.loaded || assets.items.contains(&data.asset) || covered_by_distinct(&assets.items, &data.asset) {
            return;
        }
        effects.push(Effect::SettleAssets(data.session_id.clone()));
    }

    pub(crate) fn on_asset_updated(&mut self, data: &SessionAssetAddedData) {
        if !is_visual(&data.asset) {
            return;
        }
        let Some(key) = self.sessions.key(&data.session_id) else { return };
        let Some(assets) = self.sessions[key].assets.as_mut() else { return };
        if let Some(overlay) = assets.overlay.as_mut() {
            overlay.record(&data.asset.id, Some(data.asset.clone()));
            return;
        }
        if let Some(existing) = assets.items.iter_mut().find(|item| item.id == data.asset.id)
            && *existing != data.asset
            && data.asset.time.updated >= existing.time.updated
        {
            *existing = data.asset.clone();
            self.touch_key(key, Touched::ASSETS);
        }
    }

    pub(crate) fn on_asset_removed(&mut self, data: &SessionAssetRemovedData, effects: &mut Vec<Effect>) {
        let Some(key) = self.sessions.key(&data.session_id) else { return };
        let Some(assets) = self.sessions[key].assets.as_mut() else { return };
        if let Some(overlay) = assets.overlay.as_mut() {
            overlay.record(&data.asset_id, None);
            return;
        }
        if let Some(pos) = assets.items.iter().position(|item| item.id == data.asset_id) {
            assets.items.remove(pos);
            self.touch_key(key, Touched::ASSETS);
            effects.push(Effect::SettleAssets(data.session_id.clone()));
        }
    }

    pub(crate) fn invalidate_assets(&mut self, id: &SessionID, effects: &mut Vec<Effect>) {
        let Some(assets) = self.sessions.get_mut(id).and_then(|session| session.assets.as_mut()) else { return };
        if assets.in_flight.is_some() {
            assets.dirty_structure = true;
            return;
        }
        if assets.loaded {
            effects.push(Effect::Assets(id.clone()));
        }
    }

    pub(crate) fn reconnect_assets(&mut self, effects: &mut Vec<Effect>) {
        self.assets_unavailable = false;
        let ids: Vec<SessionID> =
            self.sessions.iter().filter(|session| session.assets.is_some()).map(|session| session.id.clone()).collect();
        for id in ids {
            self.invalidate_assets(&id, effects);
        }
    }

    pub(crate) fn remove_assets(&mut self, key: SessionKey) {
        self.assets_order.shift_remove(&key);
        self.settling.remove(&ReadKey::Assets(key));
        if self.sessions[key].assets.take().is_some() {
            self.touch_key(key, Touched::ASSETS);
        }
    }

    pub(crate) fn begin_asset_settle(&mut self, id: &SessionID) -> (ReadKey, u64, Option<u64>) {
        let token = self.token();
        let key = ReadKey::Assets(self.sessions.entry(id));
        let previous = self.settling.insert(key, token);
        (key, token, previous)
    }

    pub(crate) fn complete_asset_settle(
        &mut self,
        key: ReadKey,
        token: u64,
        session: SessionID,
        effects: &mut Vec<Effect>,
    ) {
        if self.settling.get(&key) != Some(&token) {
            return;
        }
        self.settling.remove(&key);
        if self.sessions.get(&session).is_some_and(|record| record.assets.is_some()) {
            effects.push(Effect::Assets(session));
        }
    }
}

/// With `distinct: true`, the first appearance by `key` wins; a duplicate emitted at the same or later timestamp
/// during `catchUp` or after delivery does not change the list.
fn covered_by_distinct(items: &[SessionAssetInfo], asset: &SessionAssetInfo) -> bool {
    items.iter().any(|existing| existing.key == asset.key && asset.time.created >= existing.time.created)
}
