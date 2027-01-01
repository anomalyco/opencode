//! Pure state machine for sidebar multi-select
//! (`packages/app/src/shell/titlebar/sidebar-selection-machine.ts`, `opencode#69476`).
//!
//! `Idle` or `Selected { keys, anchor }`. Shift-click takes the range from `anchor` (or the
//! active row when idle) to the clicked row; Cmd/Ctrl+Shift-click adds that range to the
//! existing selection; Cmd/Ctrl-click toggles one row; pruning drops rows that leave the list.

use rustc_hash::FxHashSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SidebarSelectionState {
    #[default]
    Idle,
    Selected {
        keys: Vec<String>,
        anchor: String,
    },
}

pub(crate) enum SidebarSelectionEvent<'a> {
    Range {
        key: &'a str,
        ordered_keys: &'a [String],
        active_key: Option<&'a str>,
        additive: bool,
    },
    Toggle {
        key: &'a str,
        ordered_keys: &'a [String],
    },
    Prune {
        available: &'a FxHashSet<String>,
    },
    Clear,
}

/// Platform multi-select command modifier: Command on macOS, Ctrl elsewhere.
pub(crate) fn is_mod(mods: rune::Mods) -> bool {
    mods.cmd && if cfg!(target_os = "macos") { !mods.ctrl } else { !mods.logo }
}

/// Whether `mods` engages sidebar multi-select (`Shift` or `Cmd`/`Ctrl`).
pub(crate) fn is_modifier(mods: rune::Mods) -> bool {
    mods.shift || is_mod(mods)
}

impl SidebarSelectionState {
    /// Transitions the selection in place; returns `true` when the state changed.
    pub(crate) fn step(&mut self, event: SidebarSelectionEvent<'_>) -> bool {
        match event {
            SidebarSelectionEvent::Clear => {
                if matches!(self, Self::Idle) {
                    return false;
                }
                *self = Self::Idle;
                true
            }
            SidebarSelectionEvent::Prune { available } => {
                let Self::Selected { keys, anchor } = self else {
                    return false;
                };
                // Count first: the common no-op prune (every key and the anchor still listed)
                // allocates nothing, and a real prune compacts `keys` in place.
                let kept = keys.iter().filter(|k| available.contains(k.as_str())).count();
                if kept == 0 {
                    *self = Self::Idle;
                    return true;
                }
                let anchor_kept = available.contains(anchor.as_str());
                if kept == keys.len() && anchor_kept {
                    return false;
                }
                keys.retain(|k| available.contains(k.as_str()));
                if !anchor_kept {
                    anchor.clone_from(&keys[0]);
                }
                true
            }
            SidebarSelectionEvent::Toggle { key, ordered_keys } => {
                if !ordered_keys.iter().any(|k| k == key) {
                    return false;
                }
                match self {
                    Self::Idle => {
                        *self = Self::Selected { keys: vec![key.to_owned()], anchor: key.to_owned() };
                        true
                    }
                    Self::Selected { keys, anchor } => {
                        if let Some(pos) = keys.iter().position(|k| k == key) {
                            keys.remove(pos);
                            if keys.is_empty() {
                                *self = Self::Idle;
                                return true;
                            }
                            if anchor == key {
                                *anchor = keys[keys.len() - 1].clone();
                            }
                            return true;
                        }
                        let mut next_set: FxHashSet<&str> = keys.iter().map(String::as_str).collect();
                        next_set.insert(key);
                        let next_keys: Vec<String> = ordered_keys
                            .iter()
                            .filter(|k| next_set.contains(k.as_str()))
                            .cloned()
                            .collect();
                        *self = Self::Selected { keys: next_keys, anchor: key.to_owned() };
                        true
                    }
                }
            }
            SidebarSelectionEvent::Range { key, ordered_keys, active_key, additive } => {
                let Some(target_idx) = ordered_keys.iter().position(|k| k == key) else {
                    return false;
                };
                let anchor = match self {
                    Self::Selected { anchor, .. } if ordered_keys.iter().any(|k| k == anchor) => anchor.clone(),
                    _ => active_key
                        .filter(|a| ordered_keys.iter().any(|k| k == a))
                        .unwrap_or(key)
                        .to_owned(),
                };
                let Some(anchor_idx) = ordered_keys.iter().position(|k| k == &anchor) else {
                    return false;
                };
                let start = anchor_idx.min(target_idx);
                let end = anchor_idx.max(target_idx);
                let range = &ordered_keys[start..=end];
                let next_keys: Vec<String> = match self {
                    Self::Selected { keys, .. } if additive => {
                        let mut combined: FxHashSet<&str> = keys.iter().map(String::as_str).collect();
                        for k in range {
                            combined.insert(k.as_str());
                        }
                        ordered_keys.iter().filter(|k| combined.contains(k.as_str())).cloned().collect()
                    }
                    _ => range.to_vec(),
                };
                if let Self::Selected { keys, anchor: cur_anchor } = self
                    && *cur_anchor == anchor
                    && *keys == next_keys
                {
                    return false;
                }
                *self = Self::Selected { keys: next_keys, anchor };
                true
            }
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        matches!(self, Self::Selected { .. })
    }

    pub(crate) fn keys(&self) -> &[String] {
        match self {
            Self::Idle => &[],
            Self::Selected { keys, .. } => keys,
        }
    }

    pub(crate) fn is_selected(&self, key: &str) -> bool {
        self.keys().iter().any(|k| k == key)
    }
}