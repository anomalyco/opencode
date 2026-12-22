//! Settings › Providers (`settings/providers/providers.tsx`): the providers the server runs, each
//! with how it connects (API key, account, environment, config) and its accounts or Disconnect,
//! then the popular providers to connect and Show more providers, which opens the connect list.

#[cfg(target_arch = "wasm32")]
pub mod split_bridge;
mod view;

use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::machine::Effects;
use rune::{Cx, El, TextEdit, Tx};

use crate::host::SettingsHost;

/// The Connected rows' account rename/removal state. At most one row's rename field or removal
/// confirmation is open.
#[derive(Default)]
pub enum Accounts {
    #[default]
    Idle,
    Renaming { provider: String, credential: String, field: Box<TextEdit> },
    Confirm(Removal),
}

#[derive(Clone, Debug)]
pub enum Removal {
    Provider { id: String, name: String, description: String },
    Account { credential: String, provider: String, label: String, last: bool, identity: Option<String> },
}

pub enum Event {
    /// Page changed or menu closed.
    Close,
    /// Rename in the row's options menu: its active account becomes a field.
    Rename { provider: String, credential: String, label: String },
    Cancel,
    Submit,
    Ask(Removal),
}

pub enum Effect {
    Rename { credential: String, label: String },
    Remove(Removal),
}

impl Accounts {
    pub fn step(&mut self, event: Event) -> Effects<Effect> {
        match (std::mem::take(self), event) {
            (_, Event::Ask(target)) => {
                *self = Accounts::Confirm(target);
                Effects::none()
            }
            (Accounts::Confirm(target), Event::Submit) => Effects::one(Effect::Remove(target)),
            (Accounts::Confirm(_), Event::Cancel | Event::Close) => Effects::none(),
            (_, Event::Rename { provider, credential, label }) => {
                let mut field = TextEdit::new(&label);
                field.focused = true;
                *self = Accounts::Renaming { provider, credential, field: Box::new(field) };
                Effects::none()
            }
            (Accounts::Renaming { .. }, Event::Cancel | Event::Close) => Effects::none(),
            (Accounts::Renaming { credential, field, .. }, Event::Submit) => {
                let label = field.text.trim().to_owned();
                if label.is_empty() { Effects::none() } else { Effects::one(Effect::Rename { credential, label }) }
            }
            (state, _) => {
                *self = state;
                Effects::none()
            }
        }
    }

    pub fn blur(&mut self) {
        if let Accounts::Renaming { field, .. } = self {
            field.focused = false;
        }
    }

    pub(crate) fn field_mut(&mut self) -> Option<&mut TextEdit> {
        match self {
            Accounts::Renaming { field, .. } => Some(field.as_mut()),
            _ => None,
        }
    }
}

/// Steps the Connected rows' account state machine and executes resulting server effects
/// (delegates through `split_bridge` on `wasm32`).
pub fn step_accounts(s: &mut dyn SettingsHost, event: Event, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::step_accounts(s, event, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view::step_accounts_impl(s, event, tx);
    }
}

/// `DialogConfirmProviderRemoval` (#64212), shared by Disconnect and Remove account
/// (delegates through `split_bridge` on `wasm32`).
pub fn confirmation<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::confirmation(s, p, cx)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view::confirmation_impl(s, p, cx)
    }
}

/// Renders Settings › Providers (delegates through `split_bridge` on `wasm32`).
#[inline]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::view(s, p)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view::view_impl(s, p)
    }
}
