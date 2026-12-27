use opencode_api::generated::*;

use crate::asks::Waiting;
use crate::changes::Touched;
use crate::core::{Asks, Effect};
use crate::location::Location;
use crate::state::{Error, State};

impl State {
    /// Pending permission requests of a session.
    pub fn permissions(&self, session: &(impl AsRef<str> + ?Sized)) -> Vec<&PermissionRequest> {
        self.permissions.of(session.as_ref()).map(|item| &item.info).collect()
    }

    /// Sessions with pending permission requests.
    pub fn permission_sessions(&self) -> impl Iterator<Item = &str> {
        self.permissions.sessions().into_iter()
    }

    pub(crate) fn on_permission_asked(&mut self, event: &PermissionAsked, effects: &mut Vec<Effect>) {
        let data = &event.data;
        // A session the store found missing shows nothing, whatever arrives late (model O9).
        if self.is_missing(&data.session_id) {
            return;
        }
        let info = PermissionRequest {
            experimental: data.experimental.clone(),
            id: data.id.clone(),
            session_id: data.session_id.clone(),
            action: data.action.clone(),
            resources: data.resources.clone(),
            save: data.save.clone(),
            metadata: data.metadata.clone(),
            source: data.source.clone(),
            message: data.message.clone(),
        };
        let location = self.asked_at(event.location.as_ref(), data.session_id.as_str());
        if self.permissions.add(Waiting { info, location }) {
            self.touch(&data.session_id, Touched::PERMISSIONS);
            self.place(data.session_id.as_str(), effects);
            // The prompt shows the asking tool call, which a session nobody follows, such as a subagent, dropped.
            if data.source.is_some() && !self.follows(&data.session_id) {
                effects.push(Effect::Messages(data.session_id.clone()));
            }
        }
    }

    pub(crate) fn remove_permission(
        &mut self,
        session: &SessionID,
        location: Option<Location>,
        request: &PermissionID,
    ) {
        let location = self.settled_at(&self.permissions, location, session.as_str(), &request.0);
        if self.permissions.remove(&location, &request.0) {
            self.touch(session, Touched::PERMISSIONS);
        }
    }

    /// Publishes a location's permission requests, with those asked and answered during the read.
    pub(crate) fn complete_permissions(
        &mut self,
        read: Asks,
        result: Result<(Location, Vec<PermissionRequest>), Error>,
        effects: &mut Vec<Effect>,
    ) {
        let overtook = self.permissions.end(read.at, read.ticket.token);
        let (Some(overtook), Ok((location, answer))) = (overtook, result) else { return };
        let gone = |id: &str| self.sessions.deleted_since(id, read.started);
        let Some(owners) = self.permissions.publish(overtook, &location, answer, gone) else {
            self.invalidate_key(read.ticket.key);
            return effects.push(Effect::Permissions(read.location));
        };
        for owner in owners {
            self.touch(&owner, Touched::PERMISSIONS);
            self.place(&owner, effects);
        }
    }
}
