//! Pending forms of sessions, and of [`GLOBAL`] for elicitations without one.
use opencode_api::generated::*;

use crate::asks::Waiting;
use crate::core::{Asks, Effect};
use crate::location::Location;
use crate::reads::Read;
use crate::state::{Error, State};

/// The owner of global MCP elicitations. They temporarily use "global" instead of a real session
/// ID, so the server cannot recover their location when settling them; the store keeps the event
/// location until MCP elicitations carry session ownership.
pub const GLOBAL: &str = "global";

/// A pending form (`FormWithLocation`).
pub type Form = Waiting<FormInfo>;

impl State {
    /// Pending forms of a session, or the global forms of `location`.
    pub fn forms(&self, owner: &str, location: Option<&Location>) -> Vec<&Form> {
        self.forms.of(owner).filter(|form| owner != GLOBAL || Some(&form.location) == location).collect()
    }

    /// Sessions with pending forms.
    pub fn form_sessions(&self) -> impl Iterator<Item = &str> {
        self.forms.sessions().into_iter()
    }

    pub(crate) fn on_form_created(&mut self, form: &FormInfo, location: &Location, effects: &mut Vec<Effect>) {
        // A session the store found missing shows nothing, whatever arrives late (model O9).
        if self.is_missing(&form.session_id) {
            return;
        }
        let info = FormInfo {
            id: form.id.clone(),
            session_id: form.session_id.clone(),
            title: form.title.clone(),
            metadata: form.metadata.clone(),
            fields: form.fields.clone(),
        };
        if self.forms.add(Waiting { info, location: location.clone() }) {
            self.touch_forms(&form.session_id);
            self.place(&form.session_id, effects);
        }
    }

    /// Removes a form; true when it waited.
    pub(crate) fn remove_form(&mut self, owner: &str, location: Option<Location>, id: &FormID) -> bool {
        let location = self.settled_at(&self.forms, location, owner, &id.0);
        let removed = self.forms.remove(&location, &id.0);
        if removed {
            self.touch_forms(owner);
        }
        removed
    }

    /// Publishes a location's forms, with those created and settled during the read.
    pub(crate) fn complete_forms(
        &mut self,
        read: Asks,
        result: Result<(Location, Vec<FormInfo>), Error>,
        effects: &mut Vec<Effect>,
    ) {
        let overtook = self.forms.end(read.at, read.ticket.token);
        let (Some(overtook), Ok((location, answer))) = (overtook, result) else { return };
        let gone = |id: &str| self.sessions.deleted_since(id, read.started);
        let Some(owners) = self.forms.publish(overtook, &location, answer, gone) else {
            self.invalidate_key(read.ticket.key);
            return effects.push(Effect::Forms(read.location));
        };
        for owner in owners {
            self.touch_forms(&owner);
            self.place(&owner, effects);
        }
    }

    /// Drops the form a reply or a cancel settled; the other forms of its location are read again at once.
    pub(crate) fn complete_form_reply(
        &mut self,
        owner: String,
        id: &FormID,
        location: Option<Location>,
        effects: &mut Vec<Effect>,
    ) {
        let at = self.settled_at(&self.forms, location, &owner, &id.0);
        if !self.remove_form(&owner, Some(at.clone()), id) {
            return;
        }
        self.invalidate(Read::Forms(&at));
        effects.push(Effect::FormsReplied(at));
    }
}
