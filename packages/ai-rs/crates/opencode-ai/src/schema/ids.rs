//! Branded identifier newtypes mirroring `packages/ai/src/schema/ids.ts`.
//!
//! Only `ModelId` (`ModelID`) and `ProviderId` (`ProviderID`) are branded in `@opencode/ai`;
//! protocol, route, response, content-block, and tool-call IDs remain plain `String` to match TS.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(
            Debug,
            Clone,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Serialize,
            Deserialize,
            JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Create a new instance.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// Return the canonical string representation.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Into inner.
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl Deref for $name {
            type Target = str;

            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<&String> for $name {
            fn from(value: &String) -> Self {
                Self(value.clone())
            }
        }

        impl From<Cow<'_, str>> for $name {
            fn from(value: Cow<'_, str>) -> Self {
                Self(value.into_owned())
            }
        }

        impl From<&$name> for $name {
            fn from(value: &$name) -> Self {
                value.clone()
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl From<&$name> for String {
            fn from(value: &$name) -> Self {
                value.0.clone()
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.0
            }
        }

        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }
    };
}

string_id!(
    /// Branded model identifier (mirrors TS `ModelID`).
    ModelId
);

string_id!(
    /// Branded provider identifier (mirrors TS `ProviderID`).
    ProviderId
);

#[cfg(test)]
mod tests {
    use super::{ModelId, ProviderId};

    #[test]
    fn ids_round_trip_transparently_through_json() {
        let model = ModelId::new("gpt-5.4");
        let provider = ProviderId::new("openai");
        assert_eq!(model, "gpt-5.4");
        assert_eq!("openai", provider);
        assert_eq!(serde_json::to_string(&model).unwrap(), "\"gpt-5.4\"");
        assert_eq!(serde_json::to_string(&provider).unwrap(), "\"openai\"");
        let decoded_model: ModelId = serde_json::from_str("\"gpt-5.4\"").unwrap();
        let decoded_provider: ProviderId = serde_json::from_str("\"openai\"").unwrap();
        assert_eq!(decoded_model, model);
        assert_eq!(decoded_provider, provider);
    }
}
