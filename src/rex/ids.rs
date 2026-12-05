//! Rex identifiers, parsed once from argv and opaque everywhere else.

use std::fmt;
use std::str::FromStr;

macro_rules! rex_id {
    ($name:ident, $prefix:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            #[allow(dead_code, reason = "not every kind of id is sent back to Rex yet")]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s.strip_prefix($prefix) {
                    Some(rest) if !rest.is_empty() => Ok(Self(s.to_owned())),
                    _ => Err(format!("expected an id like {}<uuid>, got {s:?}", $prefix)),
                }
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                String::deserialize(d)?
                    .parse()
                    .map_err(serde::de::Error::custom)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

rex_id!(SessionId, "session:");
rex_id!(BlockId, "block:");
rex_id!(WindowId, "window:");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ids_rex_hands_out() {
        let s: SessionId = "session:01a2456f-9749".parse().unwrap();
        assert_eq!(s.as_str(), "session:01a2456f-9749");
        let b: BlockId = "block:01a2456f-73d4".parse().unwrap();
        assert_eq!(b.to_string(), "block:01a2456f-73d4");
    }

    #[test]
    fn rejects_the_wrong_kind_and_empty_ids() {
        assert!("block:abc".parse::<SessionId>().is_err());
        assert!("session:abc".parse::<BlockId>().is_err());
        assert!("session:".parse::<SessionId>().is_err());
        assert!("".parse::<BlockId>().is_err());
    }
}
