//! Static contract descriptors for host services, their methods, signals, and fields.
//!
//! All names are compile-time `&'static str` slices emitted from `contract.json` so hosts
//! can inspect signatures, enforce `app` vs `window` half restrictions, and bind methods
//! without dynamic key interning.

use crate::Half;

/// One positional parameter of a host service method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParamSpec {
    /// Parameter name from `contract.json`, or `""` for unnamed or rest parameters.
    pub name: &'static str,
    /// Contract DSL type string, without a trailing `?`.
    pub ty: &'static str,
    /// Whether `null`, `undefined`, or omitting the argument is accepted.
    pub optional: bool,
}

/// One method on a host service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MethodSpec {
    pub name: &'static str,
    pub yields: bool,
    /// When empty, inherits the enclosing [`ServiceSpec::halves`].
    pub halves: &'static [Half],
    pub params: &'static [ParamSpec],
    pub ret: &'static str,
}

impl MethodSpec {
    /// Whether this method is allowed in `half`, given its enclosing service's `service_halves`.
    pub fn allows_half(&self, service_halves: &[Half], half: Half) -> bool {
        let allowed = if self.halves.is_empty() { service_halves } else { self.halves };
        allowed.contains(&half)
    }
}

/// One lazy signal property on a host service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalSpec {
    pub name: &'static str,
    /// When empty, inherits the enclosing [`ServiceSpec::halves`].
    pub halves: &'static [Half],
}

impl SignalSpec {
    /// Whether this signal exists on the service object in `half`.
    pub fn allows_half(&self, service_halves: &[Half], half: Half) -> bool {
        let allowed = if self.halves.is_empty() { service_halves } else { self.halves };
        allowed.contains(&half)
    }
}

/// One read-only field property on a host service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    pub name: &'static str,
    pub ty: &'static str,
}

/// Complete static contract descriptor for a host service (`ctx.GetService(name)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceSpec {
    pub name: &'static str,
    pub halves: &'static [Half],
    pub fields: &'static [FieldSpec],
    pub methods: &'static [MethodSpec],
    pub signals: &'static [SignalSpec],
}

impl ServiceSpec {
    /// Whether `ctx.GetService(self.name)` is allowed in `half`.
    pub fn allows_half(&self, half: Half) -> bool {
        self.halves.contains(&half)
    }

    /// Returns the canonical contract error when `self` is requested from a disallowed `half`.
    pub fn check_half(&self, half: Half) -> Result<(), String> {
        if self.allows_half(half) {
            return Ok(());
        }
        Err(service_half_error(self.name, half))
    }

    /// Looks up a method descriptor by its exact contract name.
    pub fn method(&self, name: &str) -> Option<&'static MethodSpec> {
        self.methods.iter().find(|m| m.name == name)
    }

    /// Returns the canonical contract error when `method` is invoked from a disallowed `half`.
    pub fn check_method_half(&self, method: &str, allowed: &[Half], half: Half) -> Result<(), String> {
        let effective = if allowed.is_empty() { self.halves } else { allowed };
        if effective.contains(&half) {
            return Ok(());
        }
        Err(method_half_error(self.name, method, half))
    }
}

/// Canonical runtime error when a host service is requested from a disallowed `half`.
pub fn service_half_error(service: &str, half: Half) -> String {
    match half {
        Half::App => format!("{service} is a window service: the app half has no window"),
        Half::Window => format!("{service} is an app service: get it in the app half (app.js)"),
    }
}

/// Canonical runtime error when a half-restricted service method is called from a disallowed `half`.
pub fn method_half_error(service: &str, method: &str, half: Half) -> String {
    match half {
        Half::App => format!("{service}.{method} needs a window"),
        Half::Window => format!("{service}.{method} needs the app half"),
    }
}
