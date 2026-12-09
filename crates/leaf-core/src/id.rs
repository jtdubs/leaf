//! Generational `SlotMap` entity identifiers with opaque `u64` wire serialization.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use slotmap::{Key, KeyData, new_key_type};

new_key_type! {
    /// Generational identifier for a connected display monitor (viewport).
    pub struct MonitorId;
    /// Generational identifier for a workspace in the global pool.
    pub struct WorkspaceId;
    /// Generational identifier for a tiling tree node (internal `Split` or `Leaf`).
    pub struct NodeId;
    /// Generational identifier for a managed window.
    pub struct WindowId;
}

macro_rules! impl_ffi_serde {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl $ty {
                /// Convert this generational key into its opaque `u64` wire representation.
                #[must_use]
                pub fn to_ffi(self) -> u64 {
                    self.data().as_ffi()
                }

                /// Reconstruct a generational key from its opaque `u64` wire representation.
                #[must_use]
                pub fn from_ffi(raw: u64) -> Self {
                    Self::from(KeyData::from_ffi(raw))
                }
            }

            impl Serialize for $ty {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: Serializer,
                {
                    serializer.serialize_u64(self.to_ffi())
                }
            }

            impl<'de> Deserialize<'de> for $ty {
                fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
                where
                    D: Deserializer<'de>,
                {
                    let raw = u64::deserialize(deserializer)?;
                    Ok(Self::from_ffi(raw))
                }
            }
        )+
    };
}

impl_ffi_serde!(MonitorId, WorkspaceId, NodeId, WindowId);

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::SlotMap;

    #[test]
    fn ids_serialize_as_opaque_u64() {
        let mut map: SlotMap<WindowId, ()> = SlotMap::with_key();
        let id = map.insert(());
        let json = serde_json::to_string(&id).expect("serialize WindowId");
        let parsed: u64 = serde_json::from_str(&json).expect("must be a JSON u64");
        assert_eq!(parsed, id.to_ffi());
        let roundtrip: WindowId = serde_json::from_str(&json).expect("deserialize WindowId");
        assert_eq!(roundtrip, id);
    }
}
