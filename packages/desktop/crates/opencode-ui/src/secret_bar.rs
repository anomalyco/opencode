//! Inline write-only environment secret editor bar (`packages/app/src/secrets/inline-secret-bar.tsx`,
//! `inline-secret.css`, `opencode#68325`), shared between `Settings > Secrets` and the session
//! composer (`/secret` and the `+` menu).

use opencode_i18n::t;
use opencode_kit::model::{EnvSecretScope, is_valid_secret_name, normalize_secret_name};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Select, TextInput};
use rune_theme_opencode::icons as ic;

use crate::focus::FocusExt;
use crate::palette::{Pal, kit};
use crate::popup::{self, Menu, MenuButton as _, PopupHost};
use crate::virtual_key::{with_prefixed_key, with_stack_key_parts};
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
    fn with_fields(
        mode: BarMode,
        raw_name: &str,
        scope: EnvSecretScope,
        project_id: Option<String>,
        focus_name: bool,
    ) -> Self {
        let mut name = TextEdit::new(&normalize_secret_name(raw_name));
        let mut value = TextEdit::new("");
        name.focused = focus_name;
        value.focused = !focus_name;
        Self {
            mode,
            name,
            value,
            revealed: false,
            scope,
            project_id,
            busy: false,
            error: None,
        }
    }

    pub fn new_add(
        initial_name: &str,
        default_project_id: Option<String>,
        has_projects: bool,
    ) -> Self {
        let scope = if has_projects || default_project_id.is_some() {
            EnvSecretScope::Project
        } else {
            EnvSecretScope::Global
        };
        let focus_name = normalize_secret_name(initial_name).is_empty();
        Self::with_fields(
            BarMode::Add,
            initial_name,
            scope,
            default_project_id,
            focus_name,
        )
    }

    pub fn new_rotate(name: &str, scope: EnvSecretScope, project_id: Option<String>) -> Self {
        Self::with_fields(BarMode::Rotate, name, scope, project_id, false)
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

    #[cold]
    #[inline(never)]
    fn fail(&mut self, msg: &str, focus: Option<bool>) -> String {
        let owned = msg.to_owned();
        self.error = Some(owned.clone());
        if let Some(focus_name) = focus {
            self.name.focused = focus_name;
            self.value.focused = !focus_name;
        }
        owned
    }

    /// Validates the bar's inputs and resolves the effective scope + project ID.
    /// On error, records the message on `self.error` and moves focus to the offending field.
    pub fn validate(&mut self, projects: &[ProjectOption]) -> Result<ValidatedSecret, String> {
        let secret_name = normalize_secret_name(&self.name.text);
        if !is_valid_secret_name(&secret_name) {
            return Err(self.fail(t!("settings.secrets.error.invalidName"), Some(true)));
        }
        if self.value.text.is_empty() {
            return Err(self.fail(t!("settings.secrets.error.emptyValue"), Some(false)));
        }
        let rotate = self.is_rotate();
        let can_project = self.can_project(projects);
        let chosen_scope = if rotate || can_project {
            self.scope
        } else {
            EnvSecretScope::Global
        };
        let selected_project = self
            .project_id
            .as_deref()
            .filter(|id| projects.is_empty() || projects.iter().any(|p| p.id == *id))
            .map(str::to_owned)
            .or_else(|| projects.first().map(|p| p.id.clone()));
        let chosen_project = (chosen_scope == EnvSecretScope::Project)
            .then(|| {
                if rotate {
                    self.project_id.clone()
                } else {
                    selected_project
                }
            })
            .flatten();
        if chosen_scope == EnvSecretScope::Project && chosen_project.is_none() {
            return Err(self.fail(t!("settings.secrets.error.missingProject"), None));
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

#[inline(never)]
fn icon_btn_shell(p: &Pal, key_prefix: &str, suffix: &str, glyph: &'static rune::Icon) -> El {
    with_stack_key_parts(&[key_prefix, "-", suffix], |k| row().key(k))
        .role("button")
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(glyph, 14.0).color(p.icon_muted))
}

#[inline(never)]
fn eye_btn_shell(p: &Pal, key_prefix: &str, revealed: bool) -> El {
    let eye_label = if revealed {
        t!("settings.secrets.action.hideValue")
    } else {
        t!("settings.secrets.action.showValue")
    };
    let glyph = if revealed {
        &ic::OUTLINE_EYE_SLASH
    } else {
        &ic::OUTLINE_EYE
    };
    icon_btn_shell(p, key_prefix, "eye", glyph).label(eye_label.to_owned())
}

#[inline(never)]
fn scope_btn_shell(
    p: &Pal,
    key_prefix: &str,
    bar: &BarState,
    can_project: bool,
    rotate: bool,
) -> (El, bool) {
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
    let disabled = rotate || bar.busy;
    let b = with_prefixed_key(key_prefix, "-scope", |k| row().key(k))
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
        (b.disabled(true).opacity(0.6), false)
    } else {
        (b.focus_default(p).hover(p.hover).press(p.pressed), true)
    }
}

struct ProjectPickerSpec {
    current_id: String,
    current_label: String,
    options: Vec<(String, String)>,
    anchor: String,
}

#[inline(never)]
fn project_picker_spec(
    key_prefix: &str,
    bar: &BarState,
    projects: &[ProjectOption],
) -> Option<ProjectPickerSpec> {
    if bar.is_rotate() || bar.scope != EnvSecretScope::Project || projects.len() <= 1 {
        return None;
    }
    let current = projects
        .iter()
        .find(|item| bar.project_id.as_deref() == Some(item.id.as_str()))
        .or_else(|| projects.first());
    Some(ProjectPickerSpec {
        current_id: current.map(|item| item.id.clone()).unwrap_or_default(),
        current_label: current.map(|item| item.label.clone()).unwrap_or_default(),
        options: projects
            .iter()
            .map(|item| (item.id.clone(), item.label.clone()))
            .collect(),
        anchor: format!("{key_prefix}-project-trigger"),
    })
}

struct BarParts {
    name_el: El,
    value_el: El,
    eye: El,
    scope_btn: Option<El>,
    project_picker: Option<El>,
    submit_btn: El,
    close_btn: El,
}

#[inline(never)]
fn finish_bar(p: &Pal, key_prefix: &str, bar: &BarState, submit_live: bool, parts: BarParts) -> El {
    let focused = bar.name.focused || bar.value.focused;
    let ring = if bar.error.is_some() {
        p.danger
    } else if focused {
        p.q.border_strong
    } else {
        p.border
    };
    let name_el = with_prefixed_key(key_prefix, "-name", |k| parts.name_el.key(k))
        .shrink()
        .min_w(110.0);
    let value_el = with_prefixed_key(key_prefix, "-value", |k| parts.value_el.key(k))
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    let value_wrap = with_prefixed_key(key_prefix, "-value-wrap", |k| row().key(k))
        .grow(1.0)
        .shrink()
        .min_w(100.0)
        .center_y()
        .gap(4.0)
        .child(value_el)
        .child(parts.eye);
    let submit_btn = widgets::not_allowed(
        with_prefixed_key(key_prefix, "-submit", |k| parts.submit_btn.key(k)),
        !submit_live,
    );
    let divider = el().w(1.0).h(16.0).fill(p.border);
    let bar_row = with_prefixed_key(key_prefix, "-row", |k| row().key(k))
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
        .children(parts.scope_btn)
        .children(parts.project_picker)
        .child(submit_btn)
        .child(parts.close_btn);

    let mut out = with_prefixed_key(key_prefix, "-bar", |k| col().key(k))
        .w_full()
        .gap(6.0)
        .child(bar_row);
    if let Some(msg) = &bar.error {
        out = out.child(
            with_prefixed_key(key_prefix, "-error", |k| text(msg.clone()).key(k))
                .role("alert")
                .font(ERROR_TEXT)
                .color(p.danger)
                .px(4.0)
                .wrap(),
        );
    }
    out
}

trait SecretBarOps {
    fn popup_open_at(&self, anchor: &str) -> bool;
    fn wire_name(&self, input: TextInput) -> TextInput;
    fn wire_value(&self, input: TextInput) -> TextInput;
    fn wire_eye(&self, btn: El) -> El;
    fn wire_scope(&self, btn: El) -> El;
    fn wire_project(&self, trigger: El, spec: ProjectPickerSpec) -> El;
    fn wire_submit(&self, btn: Button, submit_live: bool) -> Button;
    fn wire_close(&self, btn: El) -> El;
}

const _: Option<&dyn SecretBarOps> = None;

struct HostSecretBar<'a, H> {
    host: &'a H,
    get_mut: fn(&mut H) -> Option<&mut BarState>,
    on_submit: fn(&mut H, &mut Tx),
    on_cancel: fn(&mut H, &mut Tx),
}

fn cancel_bar<H>(
    s: &mut H,
    tx: &mut Tx,
    get_mut: fn(&mut H) -> Option<&mut BarState>,
    on_cancel: fn(&mut H, &mut Tx),
) {
    if let Some(b) = get_mut(s) {
        b.clear_secret();
    }
    on_cancel(s, tx);
}

fn escape_bar<H>(
    s: &mut H,
    ev: &KeyEvent,
    tx: &mut Tx,
    get_mut: fn(&mut H) -> Option<&mut BarState>,
    on_cancel: fn(&mut H, &mut Tx),
) -> bool {
    if ev.key == Key::Escape {
        cancel_bar(s, tx, get_mut, on_cancel);
        return true;
    }
    false
}

impl<H: PopupHost + 'static> SecretBarOps for HostSecretBar<'_, H> {
    fn popup_open_at(&self, anchor: &str) -> bool {
        self.host.popup().open_at(anchor)
    }

    fn wire_name(&self, input: TextInput) -> TextInput {
        let (get_mut, on_submit, on_cancel) = (self.get_mut, self.on_submit, self.on_cancel);
        input
            .on_edit_opt(move |s: &mut H| get_mut(s).map(|b| &mut b.name))
            .on_change(move |s: &mut H, tx: &mut Tx| {
                tx.instant();
                if let Some(b) = get_mut(s) {
                    b.name.text.make_ascii_uppercase();
                    b.error = None;
                }
            })
            .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
                escape_bar(s, ev, tx, get_mut, on_cancel)
            })
            .on_submit(move |s: &mut H, tx: &mut Tx| on_submit(s, tx))
    }

    fn wire_value(&self, input: TextInput) -> TextInput {
        let (get_mut, on_submit, on_cancel) = (self.get_mut, self.on_submit, self.on_cancel);
        input
            .on_edit_opt(move |s: &mut H| get_mut(s).map(|b| &mut b.value))
            .on_change(move |s: &mut H, tx: &mut Tx| {
                tx.instant();
                if let Some(b) = get_mut(s) {
                    b.error = None;
                }
            })
            .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
                escape_bar(s, ev, tx, get_mut, on_cancel)
            })
            .on_submit(move |s: &mut H, tx: &mut Tx| on_submit(s, tx))
    }

    fn wire_eye(&self, btn: El) -> El {
        let get_mut = self.get_mut;
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let Some(b) = get_mut(s) {
                b.revealed = !b.revealed;
            }
        })
    }

    fn wire_scope(&self, btn: El) -> El {
        let get_mut = self.get_mut;
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            tx.instant();
            if let Some(b) = get_mut(s) {
                b.scope = if b.scope == EnvSecretScope::Project {
                    EnvSecretScope::Global
                } else {
                    EnvSecretScope::Project
                };
            }
        })
    }

    fn wire_project(&self, trigger: El, spec: ProjectPickerSpec) -> El {
        let get_mut = self.get_mut;
        let anchor_key = spec.anchor.clone();
        trigger.menu_button(anchor_key, move |s: &mut H, tx: &mut Tx| {
            let menu = Menu::picker(
                t!("settings.secrets.field.project.label"),
                spec.options.clone(),
                &spec.current_id,
            )
            .gap(6.0);
            popup::open(
                s,
                menu,
                spec.anchor.clone(),
                tx,
                move |s: &mut H, picked, tx| {
                    if let Some(id) = picked {
                        tx.instant();
                        if let Some(b) = get_mut(s) {
                            b.project_id = Some(id.to_owned());
                        }
                    }
                },
            );
        })
    }

    fn wire_submit(&self, btn: Button, submit_live: bool) -> Button {
        let on_submit = self.on_submit;
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            if submit_live {
                on_submit(s, tx);
            }
        })
    }

    fn wire_close(&self, btn: El) -> El {
        let (get_mut, on_cancel) = (self.get_mut, self.on_cancel);
        btn.on_press(move |s: &mut H, tx: &mut Tx| cancel_bar(s, tx, get_mut, on_cancel))
    }
}

#[inline(never)]
fn view_inner(
    p: &Pal,
    key_prefix: &'static str,
    bar: &BarState,
    projects: &[ProjectOption],
    ops: &dyn SecretBarOps,
) -> El {
    let rotate = bar.is_rotate();
    let can_project = bar.can_project(projects);
    let busy = bar.busy;
    let has_error = bar.error.is_some();
    let k = kit(p);

    let name_el = ops
        .wire_name(
            TextInput::new(&bar.name)
                .placeholder("ELEVENLABS_API_KEY")
                .label(t!("settings.secrets.field.name.label"))
                .spellcheck(false)
                .width(Some(170.0))
                .height(26.0)
                .plain()
                .text_style(NAME_INPUT)
                .selection_style(p.field_selection)
                .disabled(rotate || busy),
        )
        .build(&k);

    let mut value_input = ops.wire_value(
        TextInput::new(&bar.value)
            .placeholder(t!("settings.secrets.field.value.placeholder"))
            .label(t!("settings.secrets.field.value.label"))
            .spellcheck(false)
            .width(None)
            .height(26.0)
            .plain()
            .text_style(VALUE_INPUT)
            .selection_style(p.field_selection)
            .disabled(busy)
            .invalid(has_error),
    );
    if !bar.revealed {
        value_input = value_input.secure();
    }
    if let Some(msg) = &bar.error {
        value_input = value_input.description(msg.as_str());
    }
    let mut value_el = value_input.build(&k);
    if has_error {
        value_el = value_el.described_by(format!("{key_prefix}-error"));
    }

    let eye = ops.wire_eye(eye_btn_shell(p, key_prefix, bar.revealed));

    let scope_btn = (can_project || rotate).then(|| {
        let (btn, interactive) = scope_btn_shell(p, key_prefix, bar, can_project, rotate);
        if interactive { ops.wire_scope(btn) } else { btn }
    });

    let project_picker = project_picker_spec(key_prefix, bar, projects).map(|spec| {
        let open = ops.popup_open_at(&spec.anchor);
        let trigger = Select::new(
            format!("{key_prefix}-project"),
            &[spec.current_label.as_str()],
        )
        .current(Some(&spec.current_label))
        .label(t!("settings.secrets.field.project.label"))
        .open(open)
        .trigger(&k);
        ops.wire_project(trigger, spec)
    });

    let submit_live = !busy && !bar.name.text.trim().is_empty() && !bar.value.text.is_empty();
    let submit_label = if rotate {
        t!("settings.secrets.action.rotate")
    } else {
        t!("common.save")
    };
    let submit_btn = ops
        .wire_submit(
            widgets::button(submit_label, ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(!submit_live),
            submit_live,
        )
        .build(&k);

    let close_btn = ops.wire_close(
        icon_btn_shell(p, key_prefix, "close", &ic::XMARK_SMALL)
            .label_static(t!("common.cancel")),
    );

    finish_bar(
        p,
        key_prefix,
        bar,
        submit_live,
        BarParts {
            name_el,
            value_el,
            eye,
            scope_btn,
            project_picker,
            submit_btn,
            close_btn,
        },
    )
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
    let ops = HostSecretBar { host: s, get_mut, on_submit, on_cancel };
    view_inner(p, key_prefix, bar, projects, &ops)
}
