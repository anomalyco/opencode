//! Inline write-only environment secret editor bar (`packages/app/src/secrets/inline-secret-bar.tsx`,
//! `inline-secret.css`, `opencode#68325`), shared between `Settings > Secrets` and the session
//! composer (`/secret` and the `+` menu).

use opencode_i18n::t;
use opencode_kit::model::{EnvSecretScope, is_valid_secret_name, normalize_secret_name};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{ButtonVariant, ControlSize, Select, TextInput};
use rune_theme_opencode::icons as ic;

use crate::focus::FocusExt;
use crate::palette::{Pal, kit};
use crate::popup::{self, Menu, MenuButton as _, PopupHost};
use crate::widgets;

const NAME_INPUT: TextStyle = TextStyle::new(12.0, 530.0).mono().lh(16.0);
const VALUE_INPUT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
const SCOPE_LABEL: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const ERROR_TEXT: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

/// Whether the inline bar is creating a new secret or rotating an existing one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarMode {
    #[default]
    Add,
    Rotate,
}

/// One selectable project in the scope project picker (`SecretProjectOption`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectOption {
    pub id: String,
    pub label: String,
}

/// Validated secret submission payload produced by [`BarState::validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedSecret {
    pub name: String,
    pub value: String,
    pub scope: EnvSecretScope,
    pub project_id: Option<String>,
    pub rotate: bool,
}

/// Ephemeral state of an open inline secret bar (never persisted; cleared on close/save).
#[derive(Clone, Debug)]
pub struct BarState {
    pub mode: BarMode,
    pub name: TextEdit,
    pub value: TextEdit,
    pub revealed: bool,
    pub scope: EnvSecretScope,
    pub project_id: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

impl BarState {
    pub fn new_add(initial_name: &str, default_project_id: Option<String>, has_projects: bool) -> Self {
        let normalized = normalize_secret_name(initial_name);
        let scope = if has_projects || default_project_id.is_some() {
            EnvSecretScope::Project
        } else {
            EnvSecretScope::Global
        };
        let mut name = TextEdit::new(&normalized);
        let mut value = TextEdit::new("");
        if normalized.is_empty() {
            name.focused = true;
        } else {
            value.focused = true;
        }
        Self {
            mode: BarMode::Add,
            name,
            value,
            revealed: false,
            scope,
            project_id: default_project_id,
            busy: false,
            error: None,
        }
    }

    pub fn new_rotate(name: &str, scope: EnvSecretScope, project_id: Option<String>) -> Self {
        let mut value = TextEdit::new("");
        value.focused = true;
        Self {
            mode: BarMode::Rotate,
            name: TextEdit::new(&normalize_secret_name(name)),
            value,
            revealed: false,
            scope,
            project_id,
            busy: false,
            error: None,
        }
    }

    pub fn is_rotate(&self) -> bool {
        self.mode == BarMode::Rotate
    }

    pub fn can_project(&self, projects: &[ProjectOption]) -> bool {
        if self.is_rotate() {
            self.scope == EnvSecretScope::Project && self.project_id.is_some()
        } else {
            !projects.is_empty() || self.project_id.is_some()
        }
    }

    pub fn clear_secret(&mut self) {
        self.value.text.clear();
        self.value = TextEdit::new("");
        self.revealed = false;
    }

    pub fn blur(&mut self) {
        self.name.focused = false;
        self.value.focused = false;
    }

    /// Validates the bar's inputs and resolves the effective scope + project ID.
    /// On error, records the message on `self.error` and moves focus to the offending field.
    pub fn validate(&mut self, projects: &[ProjectOption]) -> Result<ValidatedSecret, String> {
        let secret_name = normalize_secret_name(&self.name.text);
        if !is_valid_secret_name(&secret_name) {
            let msg = t!("settings.secrets.error.invalidName").to_owned();
            self.error = Some(msg.clone());
            self.name.focused = true;
            self.value.focused = false;
            return Err(msg);
        }
        if self.value.text.is_empty() {
            let msg = t!("settings.secrets.error.emptyValue").to_owned();
            self.error = Some(msg.clone());
            self.name.focused = false;
            self.value.focused = true;
            return Err(msg);
        }
        let rotate = self.is_rotate();
        let can_project = self.can_project(projects);
        let chosen_scope = if rotate || can_project { self.scope } else { EnvSecretScope::Global };
        let selected_project = self
            .project_id
            .as_deref()
            .filter(|id| projects.is_empty() || projects.iter().any(|p| p.id == *id))
            .map(str::to_owned)
            .or_else(|| projects.first().map(|p| p.id.clone()));
        let chosen_project = if chosen_scope == EnvSecretScope::Project {
            if rotate { self.project_id.clone() } else { selected_project }
        } else {
            None
        };
        if chosen_scope == EnvSecretScope::Project && chosen_project.is_none() {
            let msg = t!("settings.secrets.error.missingProject").to_owned();
            self.error = Some(msg.clone());
            return Err(msg);
        }
        self.error = None;
        Ok(ValidatedSecret {
            name: secret_name,
            value: self.value.text.clone(),
            scope: chosen_scope,
            project_id: chosen_project,
            rotate,
        })
    }

    /// Key to focus immediately after opening this bar.
    pub fn initial_focus_key(&self, key_prefix: &str) -> String {
        if self.is_rotate() || !self.name.text.trim().is_empty() {
            format!("{key_prefix}-value")
        } else {
            format!("{key_prefix}-name")
        }
    }
}

/// Renders `InlineSecretBar` (`inline-secret-bar.tsx`, `inline-secret.css`).
#[allow(clippy::too_many_arguments)]
pub fn view<H: PopupHost + 'static>(
    s: &H,
    p: &Pal,
    key_prefix: &'static str,
    bar: &BarState,
    projects: &[ProjectOption],
    get_mut: fn(&mut H) -> Option<&mut BarState>,
    on_submit: fn(&mut H, &mut Tx),
    on_cancel: fn(&mut H, &mut Tx),
) -> El {
    let rotate = bar.is_rotate();
    let can_project = bar.can_project(projects);
    let busy = bar.busy;
    let has_error = bar.error.is_some();
    let focused = bar.name.focused || bar.value.focused;
    let ring = if has_error {
        p.danger
    } else if focused {
        p.q.border_strong
    } else {
        p.border
    };

    let name_el = TextInput::new(&bar.name)
        .placeholder("ELEVENLABS_API_KEY")
        .label(t!("settings.secrets.field.name.label"))
        .spellcheck(false)
        .width(Some(170.0))
        .height(26.0)
        .plain()
        .text_style(NAME_INPUT)
        .disabled(rotate || busy)
        .on_edit_opt(move |s: &mut H| get_mut(s).map(|b| &mut b.name))
        .on_change(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let Some(b) = get_mut(s) {
                b.name.text.make_ascii_uppercase();
                b.error = None;
            }
        })
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Escape {
                if let Some(b) = get_mut(s) {
                    b.clear_secret();
                }
                on_cancel(s, tx);
                return true;
            }
            false
        })
        .on_submit(move |s: &mut H, tx: &mut Tx| on_submit(s, tx))
        .build(&kit(p))
        .key(format!("{key_prefix}-name"))
        .shrink()
        .min_w(110.0);

    let mut value_input = TextInput::new(&bar.value)
        .placeholder(t!("settings.secrets.field.value.placeholder"))
        .label(t!("settings.secrets.field.value.label"))
        .spellcheck(false)
        .width(None)
        .height(26.0)
        .plain()
        .text_style(VALUE_INPUT)
        .disabled(busy)
        .invalid(has_error)
        .on_edit_opt(move |s: &mut H| get_mut(s).map(|b| &mut b.value))
        .on_change(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let Some(b) = get_mut(s) {
                b.error = None;
            }
        })
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Escape {
                if let Some(b) = get_mut(s) {
                    b.clear_secret();
                }
                on_cancel(s, tx);
                return true;
            }
            false
        })
        .on_submit(move |s: &mut H, tx: &mut Tx| on_submit(s, tx));
    if !bar.revealed {
        value_input = value_input.secure();
    }
    let value_el = value_input
        .build(&kit(p))
        .key(format!("{key_prefix}-value"))
        .grow(1.0)
        .shrink()
        .min_w(0.0);

    let eye_label = if bar.revealed {
        t!("settings.secrets.action.hideValue")
    } else {
        t!("settings.secrets.action.showValue")
    };
    let eye = row()
        .key(format!("{key_prefix}-eye"))
        .role("button")
        .label(eye_label.to_owned())
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let Some(b) = get_mut(s) {
                b.revealed = !b.revealed;
            }
        })
        .child(icon(if bar.revealed { &ic::OUTLINE_EYE_SLASH } else { &ic::OUTLINE_EYE }, 14.0).color(p.icon_muted));

    let value_wrap = row()
        .key(format!("{key_prefix}-value-wrap"))
        .grow(1.0)
        .shrink()
        .min_w(100.0)
        .center_y()
        .gap(4.0)
        .child(value_el)
        .child(eye);

    let scope_btn = (can_project || rotate).then(|| {
        let project_scope = bar.scope == EnvSecretScope::Project && can_project;
        let label = if project_scope {
            t!("settings.secrets.scope.project")
        } else {
            t!("settings.secrets.scope.global")
        };
        let tip = if bar.scope == EnvSecretScope::Project {
            t!("settings.secrets.scope.projectDescription")
        } else {
            t!("settings.secrets.scope.globalDescription")
        };
        let disabled = rotate || busy;
        let mut b = row()
            .key(format!("{key_prefix}-scope"))
            .role("button")
            .label(label.to_owned())
            .help(tip.to_owned())
            .help_above()
            .h(24.0)
            .px(8.0)
            .center_y()
            .radius(5.0)
            .fill(p.bg_base)
            .box_shadow(Pal::ring_in(p.border))
            .child(text(label).font(SCOPE_LABEL).color(p.muted));
        if disabled {
            b = b.disabled(true).opacity(0.6);
        } else {
            b = b
                .focus_default(p)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if let Some(b) = get_mut(s) {
                        b.scope = if b.scope == EnvSecretScope::Project {
                            EnvSecretScope::Global
                        } else {
                            EnvSecretScope::Project
                        };
                    }
                });
        }
        b
    });

    let project_picker = (!rotate && bar.scope == EnvSecretScope::Project && projects.len() > 1).then(|| {
        let current = projects
            .iter()
            .find(|item| bar.project_id.as_deref() == Some(item.id.as_str()))
            .or_else(|| projects.first());
        let current_id = current.map(|item| item.id.clone()).unwrap_or_default();
        let current_label = current.map(|item| item.label.clone()).unwrap_or_default();
        let options: Vec<(String, String)> = projects.iter().map(|item| (item.id.clone(), item.label.clone())).collect();
        let anchor = format!("{key_prefix}-project-trigger");
        let open = s.popup().open_at(&anchor);
        let anchor_key = anchor.clone();
        Select::new(format!("{key_prefix}-project"), &[current_label.as_str()])
            .current(Some(&current_label))
            .label(t!("settings.secrets.field.project.label"))
            .open(open)
            .trigger(&kit(p))
            .menu_button(anchor_key, move |s: &mut H, tx: &mut Tx| {
                let menu = Menu::picker(t!("settings.secrets.field.project.label"), options.clone(), &current_id).gap(6.0);
                popup::open(s, menu, anchor.clone(), tx, move |s: &mut H, picked, tx| {
                    if let Some(id) = picked {
                        tx.instant();
                        if let Some(b) = get_mut(s) {
                            b.project_id = Some(id.to_owned());
                        }
                    }
                });
            })
    });

    let submit_live = !busy && !bar.name.text.trim().is_empty() && !bar.value.text.is_empty();
    let submit_label = if rotate {
        t!("settings.secrets.action.rotate")
    } else {
        t!("common.save")
    };
    let submit_btn = widgets::not_allowed(
        widgets::button(submit_label, ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .disabled(!submit_live)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                if submit_live {
                    on_submit(s, tx);
                }
            })
            .build(&kit(p))
            .key(format!("{key_prefix}-submit")),
        !submit_live,
    );

    let close_btn = row()
        .key(format!("{key_prefix}-close"))
        .role("button")
        .label_static(t!("common.cancel"))
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            if let Some(b) = get_mut(s) {
                b.clear_secret();
            }
            on_cancel(s, tx);
        })
        .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));

    let divider = el().w(1.0).h(16.0).fill(p.border);

    let bar_row = row()
        .key(format!("{key_prefix}-row"))
        .w_full()
        .min_h(36.0)
        .pl(10.0)
        .pr(6.0)
        .py(4.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.hover)
        .box_shadow(Pal::ring_in(ring))
        .child(icon(&ic::LOCK, 14.0).color(p.icon_muted))
        .child(name_el)
        .child(divider)
        .child(value_wrap)
        .children(scope_btn)
        .children(project_picker)
        .child(submit_btn)
        .child(close_btn);

    let mut out = col()
        .key(format!("{key_prefix}-bar"))
        .w_full()
        .gap(6.0)
        .child(bar_row);
    if let Some(msg) = &bar.error {
        out = out.child(
            text(msg.clone())
                .key(format!("{key_prefix}-error"))
                .role("alert")
                .font(ERROR_TEXT)
                .color(p.danger)
                .px(4.0)
                .wrap(),
        );
    }
    out
}