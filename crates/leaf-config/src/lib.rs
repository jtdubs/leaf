//! `leaf-config`: 100% pure declarative KDL configuration parser and semantic validator.
//!
//! Depends only on `leaf-core`, `leaf-ipc`, `kdl`, and `miette` (zero Smithay/Wayland dependencies).

pub mod parser;
pub mod schema;
pub mod validate;

pub use leaf_core;
pub use leaf_ipc;
pub use miette;
pub use parser::{
    MAX_CONFIG_FILE_BYTES, MAX_INCLUDE_DEPTH, MAX_TOTAL_INCLUDES, load_from_path,
    parse_and_validate,
};
pub use schema::{
    AccelProfile, ClickMethod, Color, ColorParseError, Config, CursorConfig,
    DEFAULT_SWIPE_THRESHOLD, DeviceInputMatcher, DeviceInputOverrides, DeviceInputRule,
    EffectiveDeviceConfig, GeneralConfig, GesturesConfig, InputConfig, InputDeviceType, KeyChord,
    KeyChordParseError, Keybind, KeyboardConfig, MaxRenderTime, ModeConfig, Modifier, OutputConfig,
    OutputDeviceMatch, OutputMode, OutputModeParseError, OutputTarget, OutputTransform,
    PointerConfig, ScrollMethod, SwipeBinding, SwipeDirection, SwitchConfig, TabletConfig,
    TapButtonMap, ThemeConfig, TouchConfig, TouchpadConfig, VrrMode, WarpCursorMode,
    WorkspaceConfig, XWaylandConfig, XWaylandScale, is_valid_keysym_syntax, resolve_output_config,
    resolve_virtual_output_config,
};
pub use validate::{
    ConfigDiagnostic, ConfigError, DeviceInputSpans, GestureSwipeSpans, LocatedSpan, SourceId,
    SpanTable, ValidationIssue, validate_config, validate_config_standalone,
};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use leaf_core::{
        AutomaticScheme, CoreAction, Direction, FocusDirection, LayoutSelection, MonocleCycleAxis,
        Point, WindowType,
    };
    use leaf_ipc::ShellAction;
    use miette::Report;

    use super::*;

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    #[test]
    fn parse_and_validate_contrib_starter_config() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("contrib")
            .join("config.kdl");
        let cfg = load_from_path(&path).expect("contrib/config.kdl should parse and validate");
        assert_eq!(cfg.general.quasi_modifier, Some(Modifier::Super));
        assert_eq!(cfg.general.quasi_mode, "layout");
        assert!(cfg.modes.contains_key("layout"));
        assert!(cfg.modes.contains_key("visual"));
        assert!(cfg.modes.contains_key("resize"));

        let fallback = Config::fallback_default();
        let contrib_return = cfg
            .modes
            .get("layout")
            .and_then(|m| {
                m.binds
                    .iter()
                    .find(|b| b.chord.modifiers.is_empty() && b.chord.key == "Return")
            })
            .expect("contrib/config.kdl layout mode must define Return binding");
        let fallback_return = fallback
            .modes
            .get("layout")
            .and_then(|m| {
                m.binds
                    .iter()
                    .find(|b| b.chord.modifiers.is_empty() && b.chord.key == "Return")
            })
            .expect("Config::fallback_default layout mode must define Return binding");
        assert_eq!(contrib_return.action, fallback_return.action);
    }

    #[test]
    fn parse_and_validate_full_config_fixture() {
        let path = fixture_path("full-config.kdl");
        let cfg = load_from_path(&path).expect("full-config.kdl should parse and validate");

        // General & theme -> CoreConfig conversion
        assert!(!cfg.general.focus_follows_mouse);
        assert_eq!(cfg.general.floating_modifier, Modifier::Super);
        assert_eq!(cfg.general.automatic_scheme, AutomaticScheme::LongestSide);
        assert_eq!(cfg.general.monocle_cycle_axis, MonocleCycleAxis::Both);
        assert!(cfg.general.smart_borders);
        assert!(cfg.general.smart_gaps);
        assert_eq!(cfg.general.inner_gap, 0);
        assert_eq!(cfg.general.outer_gap, 0);
        assert_eq!(
            cfg.general.background,
            Color::from_rgba(0x16, 0x19, 0x20, 0xFF)
        );
        assert_eq!(cfg.theme.border_width, 2);
        assert_eq!(
            cfg.theme.drop_preview_color,
            Color::from_rgba(0x4C, 0x56, 0x6A, 0x80)
        );

        let core_cfg = cfg.to_core_config();
        assert_eq!(core_cfg.border_width, 2);
        assert_eq!(core_cfg.automatic_scheme, AutomaticScheme::LongestSide);
        assert_eq!(core_cfg.monocle_cycle_axis, MonocleCycleAxis::Both);
        assert!(core_cfg.smart_gaps);
        assert!(core_cfg.smart_borders);

        // Cursor
        assert_eq!(cfg.cursor.theme.as_deref(), Some("Adwaita"));
        assert_eq!(cfg.cursor.size, Some(24));

        // Input & gestures
        assert_eq!(
            cfg.input.keyboard.xkb_options.as_deref(),
            Some("caps:escape")
        );
        assert!(cfg.input.keyboard.numlock);
        assert!(cfg.input.touchpad.tap);
        assert_eq!(cfg.input.touchpad.dwt, Some(false));
        assert_eq!(cfg.input.tablet.output.as_deref(), Some("DP-1"));
        assert_eq!(cfg.gestures.swipe_threshold, 120.0);
        assert_eq!(cfg.gestures.swipes.len(), 2);

        // Outputs & XWayland
        assert_eq!(cfg.outputs.len(), 3);
        assert_eq!(cfg.outputs[0].name, "eDP-1");
        assert_eq!(cfg.outputs[0].position, Some(Point::new(1920, 0)));
        assert_eq!(cfg.outputs[0].scale, Some(1.5));
        assert_eq!(cfg.outputs[0].vrr, VrrMode::Off);
        let edp_mode = cfg.outputs[0].mode.unwrap();
        assert_eq!(edp_mode.width, 2256);
        assert_eq!(edp_mode.height, 1504);
        assert!((edp_mode.refresh_hz.unwrap() - 59.999).abs() < 1e-6);
        assert_eq!(cfg.outputs[1].name, "DP-1");
        assert_eq!(cfg.outputs[1].vrr, VrrMode::OnDemand);
        assert!(cfg.outputs[1].allow_tearing);
        assert_eq!(cfg.outputs[2].name, "HDMI-A-1");
        assert_eq!(cfg.outputs[2].mirror.as_deref(), Some("eDP-1"));
        assert_eq!(cfg.xwayland.scale, XWaylandScale::Auto);

        // Workspaces
        assert_eq!(cfg.workspaces.len(), 2);
        assert_eq!(cfg.workspaces[0].name, "1");
        assert_eq!(cfg.workspaces[0].output.as_deref(), Some("DP-1"));

        // Startup commands
        assert_eq!(cfg.spawn_at_startup.len(), 2);
        assert_eq!(cfg.spawn_at_startup[0], vec!["waybar"]);

        // Switches
        assert_eq!(
            cfg.switches.lid_close,
            Some(ShellAction::OutputDisable {
                name: "eDP-1".to_string()
            })
        );
        assert_eq!(
            cfg.switches.lid_open,
            Some(ShellAction::OutputEnable {
                name: "eDP-1".to_string()
            })
        );

        // Static window rules
        let rules = cfg.static_window_rules();
        assert_eq!(rules.len(), 4);
        assert!(!rules[0].one_shot);
        assert_eq!(
            rules[0].matcher.app_id.as_deref(),
            Some("polkit-gnome-authentication-agent-1")
        );
        assert_eq!(rules[0].action.floating, Some(true));
        assert_eq!(rules[1].matcher.window_type, Some(WindowType::Dialog));
        assert_eq!(rules[2].action.ring, Some(true));
        assert_eq!(rules[3].action.hud, Some(true));

        // Quasi-mode config
        assert_eq!(cfg.general.quasi_modifier, Some(Modifier::Super));
        assert_eq!(cfg.general.quasi_mode, "layout");

        // Modes & binds
        let default_mode = cfg.default_mode().unwrap();
        assert!(!default_mode.one_shot);
        assert!(default_mode.binds.iter().any(|b| {
            b.chord.raw == "XF86AudioRaiseVolume"
                && b.allow_when_locked
                && matches!(&b.action, ShellAction::Spawn { argv } if argv.len() == 3)
        }));

        let layout_mode = cfg.modes.get("layout").unwrap();
        assert!(!layout_mode.one_shot);
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "h"
                && b.action
                    == ShellAction::Core(CoreAction::Focus {
                        direction: FocusDirection::West,
                    })
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "h"
                && b.chord.modifiers.contains(&Modifier::Shift)
                && matches!(b.action, ShellAction::Core(CoreAction::Swap { .. }))
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "slash"
                && matches!(b.action, ShellAction::Core(CoreAction::Rotate { .. }))
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "v"
                && b.chord.modifiers.contains(&Modifier::Shift)
                && b.action
                    == ShellAction::EnterMode {
                        name: "visual".to_string(),
                    }
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "z"
                && b.chord.modifiers.is_empty()
                && b.action
                    == ShellAction::EnterMode {
                        name: "resize".to_string(),
                    }
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "r"
                && b.chord.modifiers.is_empty()
                && matches!(b.action, ShellAction::Spawn { .. })
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "m" && b.action == ShellAction::Core(CoreAction::MoveMarkToFocused)
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "f"
                && b.action
                    == ShellAction::Core(CoreAction::SetLayout {
                        selection: LayoutSelection::Toggle,
                    })
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "F11"
                && b.action == ShellAction::Core(CoreAction::ToggleFullscreen { target: None })
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "p"
                && b.chord.modifiers.is_empty()
                && b.action == ShellAction::Core(CoreAction::HudToggleWindow { target: None })
        }));
        assert!(layout_mode.binds.iter().any(|b| {
            b.chord.key == "backslash"
                && b.chord.modifiers.is_empty()
                && b.action == ShellAction::Core(CoreAction::HudToggle)
        }));

        let visual_mode = cfg.modes.get("visual").unwrap();
        assert!(visual_mode.binds.iter().any(|b| {
            b.chord.key == "l"
                && b.action
                    == ShellAction::Core(CoreAction::VisualMove {
                        direction: Direction::East,
                    })
        }));

        let resize_mode = cfg.modes.get("resize").unwrap();
        assert!(resize_mode.binds.iter().any(|b| {
            b.chord.key == "l"
                && b.chord.modifiers.is_empty()
                && b.action
                    == ShellAction::Core(CoreAction::ResizeSelectEdge {
                        direction: Direction::East,
                    })
        }));
        assert!(resize_mode.binds.iter().any(|b| {
            b.chord.key == "l"
                && b.chord.modifiers == vec![Modifier::Shift]
                && b.action
                    == ShellAction::Core(CoreAction::ResizePushEdge {
                        direction: Direction::East,
                        delta_px: 40,
                    })
        }));
    }

    #[test]
    fn invalid_kdl_syntax_produces_miette_diagnostic() {
        let bad_kdl = "general {\n    inner-gap 10\n";
        let err = parse_and_validate("broken.kdl", bad_kdl).unwrap_err();
        assert!(matches!(err, ConfigError::Syntax { ref file, .. } if file == "broken.kdl"));
        let rendered = format!("{:?}", Report::new(err));
        assert!(rendered.contains("broken.kdl"));
    }

    #[test]
    fn semantic_validation_errors_report_with_miette() {
        let bad_cfg = r##"
            general {
                inner-gap -5
                background "not-a-color"
            }
            output-port "DP-1" {
                scale -1.0
            }
            output-port "DP-1" {
                scale 2.0
            }
            window-rule {
                match app-id="[unclosed"
                floating #true
            }
            binds {
                Mod4+p { enter-mode "does-not-exist" }
            }
        "##;
        let err = parse_and_validate("invalid.kdl", bad_cfg).unwrap_err();
        let ConfigError::Validation { count, errors } = &err else {
            panic!("expected validation error, got {err:?}");
        };
        assert!(
            *count >= 6,
            "expected at least 6 validation errors, got {count}"
        );
        assert_eq!(*count, errors.len());

        let messages: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
        assert!(messages.iter().any(|m| m.contains("inner-gap")));
        assert!(messages.iter().any(|m| m.contains("invalid hex color")));
        assert!(messages.iter().any(|m| m.contains("scale")));
        assert!(
            messages
                .iter()
                .any(|m| m.contains("duplicate `output-port`"))
        );
        assert!(messages.iter().any(|m| m.contains("invalid regex")));
        assert!(messages.iter().any(|m| m.contains("does-not-exist")));

        let rendered = format!("{:?}", Report::new(err));
        assert!(rendered.contains("invalid.kdl"));
    }

    #[test]
    fn standalone_validation_catches_invalid_programmatic_config() {
        let mut cfg = Config::default();
        cfg.general.inner_gap = -1;
        let errs = validate_config_standalone(&cfg).unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("inner-gap"));
    }

    #[test]
    fn color_and_chord_parsing_edge_cases() {
        let c = Color::parse_hex("#112233").unwrap();
        assert_eq!(c, Color::from_rgba(0x11, 0x22, 0x33, 0xFF));
        assert_eq!(c.to_string(), "#112233");

        let c_alpha = Color::parse_hex("#11223380").unwrap();
        assert_eq!(c_alpha.a, 0x80);
        assert_eq!(c_alpha.to_string(), "#11223380");

        assert!(Color::parse_hex("#123").is_err());
        assert!(Color::parse_hex("112233").is_err());
        assert!(Color::parse_hex("#🔥ab").is_err());
        assert!(Color::parse_hex("#🔥🔥").is_err());
        assert!(Color::parse_hex("#+1+2+3").is_err());

        let chord = KeyChord::parse("Mod4+Shift+Return").unwrap();
        assert_eq!(chord.modifiers, vec![Modifier::Shift, Modifier::Super]);
        assert_eq!(chord.key, "Return");
        assert!(KeyChord::parse("Bogus+a").is_err());
        assert!(KeyChord::parse("Mod4+").is_err());
    }

    #[test]
    fn quasi_mode_validation_rejects_unknown_mode() {
        let bad_cfg = r#"
            general {
                quasi-modifier "Mod4"
                quasi-mode "does-not-exist"
            }
        "#;
        let err = parse_and_validate("quasi.kdl", bad_cfg).unwrap_err();
        let ConfigError::Validation { errors, .. } = err else {
            panic!("expected validation error, got {err:?}");
        };
        assert!(
            errors
                .iter()
                .any(|d| d.message.contains("quasi-mode references unknown mode"))
        );
    }

    #[test]
    fn parse_and_validate_cursor_and_vrr_options() {
        let cfg = parse_and_validate(
            "cursor-vrr.kdl",
            r#"
            cursor {
                theme "Yaru"
                size 32
            }
            output-port "DP-1" {
                vrr "on-demand"
            }
            output-port "DP-2" {
                vrr "on"
            }
            output-port "HDMI-A-1" {
                vrr "off"
            }
            output-port "eDP-1" {
                scale 1.5
            }
            "#,
        )
        .expect("valid cursor and vrr config should parse");

        assert_eq!(cfg.cursor.theme.as_deref(), Some("Yaru"));
        assert_eq!(cfg.cursor.size, Some(32));
        assert_eq!(cfg.outputs[0].vrr, VrrMode::OnDemand);
        assert_eq!(cfg.outputs[1].vrr, VrrMode::On);
        assert_eq!(cfg.outputs[2].vrr, VrrMode::Off);
        assert_eq!(cfg.outputs[3].vrr, VrrMode::Off);
    }

    #[test]
    fn parse_and_validate_max_render_time_options() {
        let cfg = parse_and_validate(
            "max-render-time.kdl",
            r#"
            output-port "DP-1" {
                max-render-time "auto"
            }
            output-port "DP-2" {
                max-render-time "off"
            }
            output-port "HDMI-A-1" {
                max-render-time 3
            }
            "#,
        )
        .expect("valid max-render-time config should parse");
        assert_eq!(cfg.outputs[0].max_render_time, Some(MaxRenderTime::Auto));
        assert_eq!(cfg.outputs[1].max_render_time, Some(MaxRenderTime::Off));
        assert_eq!(
            cfg.outputs[2].max_render_time,
            Some(MaxRenderTime::FixedMs(3))
        );

        let err = parse_and_validate(
            "bad-max-render-time.kdl",
            r#"
            output-port "DP-1" {
                max-render-time 0
            }
            output-virtual "VIRTUAL-1" {
                max-render-time "off"
            }
            "#,
        )
        .unwrap_err();
        let ConfigError::Validation { errors, .. } = err else {
            panic!("expected validation error, got {err:?}");
        };
        let msgs: Vec<&str> = errors.iter().map(|d| d.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("out of range")));
        assert!(msgs.iter().any(|m| m.contains("output-virtual")));
    }

    #[test]
    fn reject_invalid_cursor_and_vrr_values() {
        let err = parse_and_validate(
            "bad-cursor-vrr.kdl",
            r#"
            cursor {
                theme "   "
                size 4
            }
            output-port "DP-1" {
                vrr "always"
            }
            "#,
        )
        .unwrap_err();

        let ConfigError::Validation { errors, .. } = err else {
            panic!("expected validation error, got {err:?}");
        };
        let messages: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
        assert!(messages.iter().any(|m| m.contains("cursor theme")));
        assert!(messages.iter().any(|m| m.contains("cursor size")));
        assert!(
            messages
                .iter()
                .any(|m| m.contains("unknown output vrr mode"))
        );

        // Negative cursor size is also rejected clearly.
        let neg_err = parse_and_validate("neg-cursor.kdl", "cursor { size -12 }").unwrap_err();
        let ConfigError::Validation { errors, .. } = neg_err else {
            panic!("expected validation error, got {neg_err:?}");
        };
        assert!(errors.iter().any(|e| e.message.contains("cursor size")));
    }

    #[test]
    fn reject_duplicate_workspaces_duplicate_chords_and_empty_action_args() {
        let bad_cfg = r#"
            workspace "1" output="DP-1"
            workspace "1" output="DP-2"
            window-rule {
                match app-id="foot"
                workspace ""
            }
            switches {
                lid-close { output-disable "" }
                lid-open { output-enable "   " }
            }
            binds {
                Mod4+a { workspace "" }
                Super+a { move-to-workspace "" }
            }
        "#;
        let err = parse_and_validate("dups-and-empty.kdl", bad_cfg).unwrap_err();
        let ConfigError::Validation { errors, .. } = err else {
            panic!("expected validation error, got {err:?}");
        };
        let messages: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
        assert!(
            messages.iter().any(|m| m.contains("duplicate workspace")),
            "expected duplicate workspace error, got {messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("duplicate keybinding")),
            "expected duplicate keybinding error, got {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("window-rule workspace name cannot be empty")),
            "expected empty window-rule workspace error, got {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("output-disable requires a non-empty argument")),
            "expected empty output-disable error, got {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("output-enable requires a non-empty argument")),
            "expected empty output-enable error, got {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("workspace requires a non-empty argument")),
            "expected empty workspace action error, got {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("move-to-workspace requires a non-empty argument")),
            "expected empty move-to-workspace error, got {messages:?}"
        );
    }
}
