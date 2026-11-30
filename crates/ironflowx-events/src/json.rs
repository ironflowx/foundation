//! The JSON rules (D12): one `serde_json` pass over the bytes as sent, which refuses invalid
//! UTF-8 (D22), with a visitor that decodes every key and
//! string, so `serde_json` unescapes them and refuses unpaired surrogates, and the visitor
//! refuses a repeated key and a NUL. `serde_json` itself refuses numbers out of `f64` range,
//! correctly rounded (`float_roundtrip`), and nesting past 127: its recursion limit is 128, and
//! the tests pin 127 accepted, 128 refused.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::LazyLock;

use serde_core::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

/// With serde_json's `arbitrary_precision` on, which feature unification can do in any build, a
/// number reaches the visitor as a one-entry map under this key, its range unchecked.
// shortcut: in such a build an object whose first key is this one is taken for a number;
// upgrade if a client ever needs that key there. A default build reads it as any other key.
const NUMBER_TOKEN: &str = "$serde_json::private::Number";

/// Whether this build's serde_json hands numbers over as maps: a dependency's feature is not
/// visible to `cfg`, so one number is parsed to find out. Not an integer: one that fits 64 bits
/// arrives as an integer in either build.
static NUMBERS_ARE_MAPS: LazyLock<bool> = LazyLock::new(|| {
    struct Probe;
    impl<'de> Visitor<'de> for Probe {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a number")
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<bool, A::Error> {
            Ok(true)
        }
    }
    serde_json::Deserializer::from_str("0.5")
        .deserialize_any(Probe)
        .unwrap_or(false)
});

/// Checks the bytes of one JSON value, as event data or metadata.
pub(crate) fn check(bytes: &[u8], field: Checked) -> Result<(), (serde_json::Error, &'static str)> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let reason = Cell::new("invalid_json");
    let checker = Checker {
        field,
        reason: &reason,
    };
    checker
        .deserialize(&mut de)
        .and_then(|()| de.end())
        .map_err(|error| (error, reason.get()))
}

/// Where a value sits decides whether `$redacted` is refused as a key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checked {
    Data,
    Metadata,
    Inside,
}

#[derive(Clone, Copy)]
struct Checker<'a> {
    field: Checked,
    // Serde owns the diagnostic. Carry the rule's code separately through nested visitors.
    reason: &'a Cell<&'static str>,
}

impl Checker<'_> {
    fn inside(self) -> Self {
        Self {
            field: Checked::Inside,
            ..self
        }
    }

    fn refuse<E: de::Error>(self, reason: &'static str, message: &str) -> E {
        self.reason.set(reason);
        E::custom(message)
    }

    fn no_nul<E: de::Error>(self, s: &str) -> Result<(), E> {
        if s.contains('\0') {
            return Err(self.refuse("json_nul", "NUL in a key or string"));
        }
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Checker<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Checker<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<(), E> {
        self.no_nul(s)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self.inside())?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if *NUMBERS_ARE_MAPS && keys.is_empty() && key == NUMBER_TOKEN {
                // Rust's parser rounds correctly, as float_roundtrip does in a default build.
                let number: String = map.next_value()?;
                return match number.parse::<f64>() {
                    Ok(n) if n.is_finite() => Ok(()),
                    _ => Err(de::Error::custom("number out of range")),
                };
            }
            self.no_nul(&key)?;
            if self.field == Checked::Data && key == "$redacted" {
                return Err(self.refuse("data_reserved_key", "top-level $redacted key"));
            }
            if !keys.insert(key) {
                return Err(self.refuse("json_duplicate_key", "repeated key"));
            }
            map.next_value_seed(self.inside())?;
        }
        Ok(())
    }
}
