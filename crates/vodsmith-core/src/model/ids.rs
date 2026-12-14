//! The id types: `u64` newtypes that print with a prefix (`c42`, `t3`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A string was not a valid id such as `c42` or `42`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid id {input:?}: {}", self.reason())]
pub struct IdParseError {
    pub input: String,
    pub prefix: char,
    /// True when the input had the right form but the number does not fit.
    pub overflow: bool,
}

impl IdParseError {
    fn reason(&self) -> String {
        if self.overflow {
            "the number is too large".to_string()
        } else {
            format!("expected '{}<number>' or '<number>'", self.prefix)
        }
    }
}

/// Defines a `u64` id newtype that prints as `<prefix><n>` and parses both
/// `<prefix><n>` and `<n>`. Ids come from one counter ([`Project::alloc_id`](super::Project::alloc_id)),
/// so a number is unique across all kinds; the prefix just makes them
/// readable for the agent and the CLI.
// Invoked with braces: rustfmt leaves brace-delimited macro calls alone, so
// every toolchain formats these the same (review card i3q9wkl).
macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u64);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}{}", $prefix, self.0)
            }
        }

        impl FromStr for $name {
            type Err = IdParseError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let digits = s.strip_prefix($prefix).unwrap_or(s);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(IdParseError { input: s.to_string(), prefix: $prefix, overflow: false });
                }
                digits
                    .parse()
                    .map($name)
                    .map_err(|_| IdParseError { input: s.to_string(), prefix: $prefix, overflow: true })
            }
        }
    };
}

id_type! {
    /// Identifies a [`Clip`](super::Clip) (`c42`).
    ClipId, 'c'
}
id_type! {
    /// Identifies a [`Track`](super::Track) (`t3`).
    TrackId, 't'
}
id_type! {
    /// Identifies an [`Asset`](super::Asset) (`a1`).
    AssetId, 'a'
}
id_type! {
    /// Identifies a [`Marker`](super::Marker) (`m7`).
    MarkerId, 'm'
}
id_type! {
    /// Identifies a [`SuggestedCut`](super::SuggestedCut) (`s9`).
    CutId, 's'
}
id_type! {
    /// Identifies a group of linked clips (`l2`).
    LinkId, 'l'
}
id_type! {
    /// Identifies a [`LogAttachment`](super::LogAttachment) (`g4`).
    LogId, 'g'
}
id_type! {
    /// Identifies a [`Transition`](super::Transition) (`x3`).
    TransitionId, 'x'
}
id_type! {
    /// Identifies a [`Short`](super::Short) (`h5`).
    ShortId, 'h'
}
id_type! {
    /// Identifies an [`Effect`](super::Effect) (`e6`).
    EffectId, 'e'
}
