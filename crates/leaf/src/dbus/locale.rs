//! `org.freedesktop.locale1` one-shot startup XKB keyboard defaults reader.
//!
//! Queries `X11Layout`, `X11Model`, `X11Variant`, and `X11Options` from `org.freedesktop.locale1`
//! on the system bus so unset fields in `config.kdl` automatically inherit the system keyboard
//! layout while explicit KDL values always take precedence.

#[cfg(feature = "dbus")]
use std::collections::HashMap;

#[cfg(feature = "dbus")]
use tracing::{debug, warn};
#[cfg(feature = "dbus")]
use zbus::zvariant::OwnedValue;
#[cfg(feature = "dbus")]
use zbus::{Connection, Error};

/// System-wide XKB defaults read from `org.freedesktop.locale1`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocaleXkbDefaults {
    pub layout: Option<String>,
    pub model: Option<String>,
    pub variant: Option<String>,
    pub options: Option<String>,
}

impl LocaleXkbDefaults {
    /// Construct [`LocaleXkbDefaults`] from raw `org.freedesktop.locale1` string properties,
    /// normalizing empty or whitespace-only values to `None`.
    #[must_use]
    pub fn from_raw(layout: &str, model: &str, variant: &str, options: &str) -> Self {
        Self {
            layout: normalize_field(layout),
            model: normalize_field(model),
            variant: normalize_field(variant),
            options: normalize_field(options),
        }
    }

    /// Returns `true` when all four XKB fields are `None`.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.layout.is_none()
            && self.model.is_none()
            && self.variant.is_none()
            && self.options.is_none()
    }
}

/// Normalize a raw D-Bus string property by trimming whitespace and mapping empty strings to
/// `None`.
#[must_use]
fn normalize_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Perform a one-shot read of `X11Layout`, `X11Model`, `X11Variant`, and `X11Options` from
/// `org.freedesktop.locale1` on the system bus.
///
/// Returns `None` if `org.freedesktop.locale1` is unavailable, fails, or reports all empty
/// properties.
#[cfg(feature = "dbus")]
pub async fn read_locale1_xkb(connection: &Connection) -> Option<LocaleXkbDefaults> {
    let reply = match connection
        .call_method(
            Some("org.freedesktop.locale1"),
            "/org/freedesktop/locale1",
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &("org.freedesktop.locale1",),
        )
        .await
    {
        Ok(reply) => reply,
        Err(Error::MethodError(name, detail, _))
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
            ) =>
        {
            debug!("org.freedesktop.locale1 unavailable: {name} ({detail:?})");
            return None;
        }
        Err(err) => {
            warn!("failed to query org.freedesktop.locale1 properties: {err}");
            return None;
        }
    };

    let props = match reply.body().deserialize::<HashMap<String, OwnedValue>>() {
        Ok(props) => props,
        Err(err) => {
            warn!("failed to decode org.freedesktop.locale1 properties: {err}");
            return None;
        }
    };

    let get_str = |key: &str| -> &str {
        props
            .get(key)
            .and_then(|val| <&str>::try_from(val).ok())
            .unwrap_or("")
    };

    let defaults = LocaleXkbDefaults::from_raw(
        get_str("X11Layout"),
        get_str("X11Model"),
        get_str("X11Variant"),
        get_str("X11Options"),
    );

    if defaults.is_empty() {
        debug!("org.freedesktop.locale1 reported no X11 XKB defaults");
        None
    } else {
        debug!("read org.freedesktop.locale1 XKB defaults: {defaults:?}");
        Some(defaults)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_raw_normalizes_empty_and_whitespace_to_none() {
        let defaults = LocaleXkbDefaults::from_raw("", "   ", "\t\n", "");
        assert!(defaults.is_empty());
        assert_eq!(defaults, LocaleXkbDefaults::default());
    }

    #[test]
    fn from_raw_trims_and_preserves_populated_fields() {
        let defaults = LocaleXkbDefaults::from_raw(" de ", "pc105", "nodeadkeys", " ctrl:nocaps ");
        assert!(!defaults.is_empty());
        assert_eq!(defaults.layout.as_deref(), Some("de"));
        assert_eq!(defaults.model.as_deref(), Some("pc105"));
        assert_eq!(defaults.variant.as_deref(), Some("nodeadkeys"));
        assert_eq!(defaults.options.as_deref(), Some("ctrl:nocaps"));
    }

    #[test]
    fn from_raw_partial_fields_is_non_empty() {
        let defaults = LocaleXkbDefaults::from_raw("us", "", "", "");
        assert!(!defaults.is_empty());
        assert_eq!(defaults.layout.as_deref(), Some("us"));
        assert_eq!(defaults.model, None);
        assert_eq!(defaults.variant, None);
        assert_eq!(defaults.options, None);
    }
}
