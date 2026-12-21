//! `wasm32` `impl App` stubs for browser link-review and persistence methods.

use browser_policy::AppSchemeSource;
use rune::Tx;
use serde_json::Value;

use crate::App;

impl App {
    pub(crate) fn queue_browser_app_link_review(&mut self, _: &str, _: &str, _: AppSchemeSource) -> bool {
        false
    }

    pub(crate) fn observe_app_link_window_rect(&mut self, _: [f32; 4], _: &mut Tx) -> bool {
        false
    }

    pub fn restore_browser_tabs(&mut self, _: &Value) -> bool {
        false
    }

    pub fn restore_browser_tabs_rest(&mut self, _: &Value, _: &Value) -> bool {
        false
    }

    pub fn browser_tabs_json_where(&self, _: &dyn Fn(&str) -> bool) -> Value {
        Value::Null
    }

    pub fn browser_tabs_stamp_where(&self, _: &dyn Fn(&str) -> bool) -> Option<u64> {
        Some(0)
    }

    pub fn browser_tabs_icons_json(&self) -> Value {
        Value::Null
    }

    pub fn browser_tabs_icons_stamp(&self) -> Option<u64> {
        Some(0)
    }

    pub fn browser_tabs_stamp(&self) -> u64 {
        0
    }
}