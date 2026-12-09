//! `org.freedesktop.systemd1` transient `.scope` unit isolation for spawned applications.
//!
//! Moving spawned application PIDs into dedicated `app-leaf-<app>-<pid>.scope` units under
//! `app.slice` isolates their memory/cgroup accounting from the compositor's own service unit
//! so `systemd-oomd` can reap a runaway client without terminating `leaf`.

use tracing::{debug, warn};
use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::{Connection, Error};

/// Systemd's maximum unit name length (`UNIT_NAME_MAX` / `NAME_MAX`).
const SYSTEMD_UNIT_NAME_MAX: usize = 255;

/// Cap on the sanitized application name component so `app-leaf-<sanitized>-<pid>.scope`
/// stays well below [`SYSTEMD_UNIT_NAME_MAX`] (prefix 9 + app <= 128 + suffix <= 17 = 154 bytes).
const MAX_SANITIZED_APP_LEN: usize = 128;

/// Fallback sanitized app name used when the input yields no systemd-safe characters.
const FALLBACK_APP_NAME: &str = "app";

/// Sanitize an application command/path into a systemd-safe unit-name component.
///
/// - Extracts the final non-empty `/`-separated path component (basename).
/// - Retains ASCII alphanumerics, `'-'`, `'_'`, and `'.'`.
/// - Maps whitespace, special characters, and non-ASCII characters to collapsed `'_'`.
/// - Strips leading/trailing `'.'`, `'-'`, and `'_'`.
/// - Enforces [`MAX_SANITIZED_APP_LEN`] and falls back to `"app"` if empty.
#[must_use]
pub fn sanitize_app_name(app_name: &str) -> String {
    let trimmed = app_name.trim();
    let basename = trimmed
        .rsplit('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or("");

    let mut sanitized = String::with_capacity(basename.len().min(MAX_SANITIZED_APP_LEN));
    let mut prev_underscore = false;

    for ch in basename.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            if ch == '_' {
                if !prev_underscore {
                    sanitized.push('_');
                    prev_underscore = true;
                }
            } else {
                sanitized.push(ch);
                prev_underscore = false;
            }
        } else if !prev_underscore {
            sanitized.push('_');
            prev_underscore = true;
        }
    }

    let trimmed_edges = sanitized.trim_matches(['.', '-', '_']);
    let capped = if trimmed_edges.len() > MAX_SANITIZED_APP_LEN {
        trimmed_edges[..MAX_SANITIZED_APP_LEN].trim_end_matches(['.', '-', '_'])
    } else {
        trimmed_edges
    };

    if capped.is_empty() {
        FALLBACK_APP_NAME.to_string()
    } else {
        capped.to_string()
    }
}

/// Format the transient systemd `.scope` unit name `app-leaf-<sanitized>-<pid>.scope`.
#[must_use]
pub fn format_scope_unit_name(app_name: &str, pid: u32) -> String {
    let sanitized = sanitize_app_name(app_name);
    let unit_name = format!("app-leaf-{sanitized}-{pid}.scope");
    debug_assert!(
        unit_name.len() <= SYSTEMD_UNIT_NAME_MAX,
        "systemd unit name exceeded {SYSTEMD_UNIT_NAME_MAX} bytes: {}",
        unit_name.len()
    );
    unit_name
}

/// Request `systemd --user` on the session bus to move `pid` into a transient `.scope` unit
/// under `app.slice`.
///
/// Errors (such as running without `systemd --user` or a short-lived process exiting before
/// D-Bus processes the request) are logged and ignored so they never disrupt the worker.
pub async fn start_transient_scope(connection: &Connection, pid: u32, app_name: &str) {
    let unit_name = format_scope_unit_name(app_name, pid);
    let properties: Vec<(&str, Value<'_>)> = vec![
        ("PIDs", Value::from(vec![pid])),
        ("Slice", Value::from("app.slice")),
        ("CollectMode", Value::from("inactive-or-failed")),
    ];
    let aux: &[(&str, Vec<(&str, Value<'_>)>)] = &[];

    match connection
        .call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "StartTransientUnit",
            &(unit_name.as_str(), "fail", properties, aux),
        )
        .await
    {
        Ok(reply) => match reply.body().deserialize::<OwnedObjectPath>() {
            Ok(job_path) => {
                debug!("started transient systemd scope '{unit_name}' (job: {job_path})");
            }
            Err(err) => {
                debug!(
                    "started transient systemd scope '{unit_name}', but failed to decode job path: {err}"
                );
            }
        },
        Err(Error::MethodError(name, detail, _))
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.systemd1.NoSuchProcess"
            ) =>
        {
            debug!(
                "skipping transient systemd scope '{unit_name}' for pid {pid}: {name} ({detail:?})"
            );
        }
        Err(err) => {
            warn!("failed to start transient systemd scope '{unit_name}' for pid {pid}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_extracts_basename_from_paths() {
        assert_eq!(sanitize_app_name("/usr/bin/alacritty"), "alacritty");
        assert_eq!(sanitize_app_name("/usr/local/bin/foot/"), "foot");
        assert_eq!(
            sanitize_app_name("/opt/My App (Beta)/launch.sh"),
            "launch.sh"
        );
        assert_eq!(sanitize_app_name("firefox-esr"), "firefox-esr");
    }

    #[test]
    fn sanitize_replaces_spaces_and_special_chars() {
        assert_eq!(sanitize_app_name("My App (Beta)!"), "My_App_Beta");
        assert_eq!(sanitize_app_name("foo@bar:baz\\qux"), "foo_bar_baz_qux");
        assert_eq!(sanitize_app_name("  a   b   c  "), "a_b_c");
        assert_eq!(sanitize_app_name("..hidden.."), "hidden");
        assert_eq!(sanitize_app_name("--leading-dashes--"), "leading-dashes");
    }

    #[test]
    fn sanitize_handles_empty_and_non_ascii_names() {
        assert_eq!(sanitize_app_name(""), FALLBACK_APP_NAME);
        assert_eq!(sanitize_app_name("   "), FALLBACK_APP_NAME);
        assert_eq!(sanitize_app_name("/"), FALLBACK_APP_NAME);
        assert_eq!(sanitize_app_name("///"), FALLBACK_APP_NAME);
        assert_eq!(sanitize_app_name("..."), FALLBACK_APP_NAME);
        assert_eq!(sanitize_app_name("🚀🔥"), FALLBACK_APP_NAME);
        assert_eq!(sanitize_app_name("café-app"), "caf_-app");
    }

    #[test]
    fn format_scope_unit_name_enforces_length_and_charset() {
        assert_eq!(
            format_scope_unit_name("/usr/bin/alacritty", 1234),
            "app-leaf-alacritty-1234.scope"
        );
        assert_eq!(format_scope_unit_name("", 7), "app-leaf-app-7.scope");

        let long_name = "a".repeat(500);
        let unit = format_scope_unit_name(&long_name, u32::MAX);
        assert!(unit.starts_with("app-leaf-"));
        assert!(unit.ends_with(&format!("-{}.scope", u32::MAX)));
        assert!(
            unit.len() <= SYSTEMD_UNIT_NAME_MAX,
            "unit name length {} exceeded {}",
            unit.len(),
            SYSTEMD_UNIT_NAME_MAX
        );
        assert!(
            unit.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        );

        // Ensure trailing separator at truncation boundary is stripped cleanly.
        let boundary_name = format!("{}-tail", "a".repeat(MAX_SANITIZED_APP_LEN - 1));
        let boundary_sanitized = sanitize_app_name(&boundary_name);
        assert!(!boundary_sanitized.ends_with('-'));
        assert_eq!(boundary_sanitized.len(), MAX_SANITIZED_APP_LEN - 1);
    }
}
