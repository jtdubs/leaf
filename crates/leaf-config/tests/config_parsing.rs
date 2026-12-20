//! Comprehensive positive and negative parsing + semantic validation tests for `leaf-config`.

use std::path::Path;

use leaf_config::{
    AccelProfile, ClickMethod, Color, Config, ConfigError, InputDeviceType, KeyChord, Keybind,
    ModeConfig, Modifier, OutputTransform, ScrollMethod, TapButtonMap, VrrMode, WarpCursorMode,
    XWaylandScale, load_from_path, parse_and_validate, validate_config_standalone,
};
use leaf_core::{
    AutomaticScheme, CoreAction, Direction, FlipAxis, FocusDirection, LayoutSelection,
    MonitorTarget, MonocleCycleAxis, Point, RotationAngle, Size, SwapTarget, WindowType,
};
use leaf_ipc::{ShellAction, XkbLayoutTarget};

fn expect_validation_errors(kdl: &str) -> Vec<String> {
    match parse_and_validate("test.kdl", kdl) {
        Err(ConfigError::Validation { errors, .. }) => {
            errors.into_iter().map(|d| d.message).collect()
        }
        Err(other) => panic!("expected ConfigError::Validation, got {other:?}"),
        Ok(cfg) => panic!("expected validation error, but config parsed ok: {cfg:?}"),
    }
}

#[test]
fn parses_all_top_level_blocks_and_options() {
    let kdl = r##"
        general {
            focus-follows-mouse #false
            floating-modifier "Alt"
            quasi-modifier "Super"
            quasi-mode "layout"
            automatic-scheme "spiral"
            monocle-cycle-axis "horizontal"
            smart-borders #true
            smart-gaps #true
            inner-gap 12
            outer-gap 6
            background "#102030"
            default-floating-size width=900 height=600
        }

        theme {
            border-width 3
            focused-border "#ff0000"
            focused-inactive-border "#00ff0080"
            unfocused-border "#0000ff"
            drop-preview-color "#11223344"
            mark-border "#445566"
            resize-edge-color "#778899"
            mode-layout-border "#aabbcc"
            mode-visual-border "#ddeeff"
            mode-resize-border "#123456"
            mode-unfocused-border "#654321"
        }

        cursor {
            theme "Adwaita"
            size 32
        }

        input {
            keyboard {
                xkb-layout "us,de"
                xkb-variant "altgr-intl,"
                xkb-model "pc105"
                xkb-options "ctrl:nocaps"
                numlock #true
                repeat-delay 250
                repeat-rate 45
            }
            touchpad {
                tap #true
                dwt #false
                natural-scroll #true
                accel-speed 0.35
                middle-emulation #true
            }
        }

        output-port "DP-1" {
            mode "3840x2160@144"
            position x=0 y=0
            scale 1.5
            enabled #true
            transform "90"
            vrr "on-demand"
        }

        output-port "eDP-1" {
            mode "2256x1504"
            position x=2560 y=0
            scale 1.75
            enabled #false
            transform "flipped-270"
            vrr "on"
        }

        workspace "1" output="DP-1"
        workspace "2"

        spawn-at-startup "waybar" "--config" "/tmp/bar"

        switches {
            lid-close { output-disable "eDP-1"; }
            lid-open { output-enable "eDP-1"; }
        }

        window-rule {
            match app-id="^firefox$" title="Picture-in-Picture" class="Firefox" instance="Navigator" role="browser" window-type="dialog" is-xwayland=#false
            floating #true
            fullscreen #false
            focus #false
            workspace "2"
            size width=640 height=360
        }

        mode "layout" one-shot=#true {
            h { focus-direction "west"; }
            Escape { latch-normal; }
        }

        binds {
            Mod4+Return allow-when-locked=#true { spawn "foot" "-e" "fish"; }
        }
    "##;

    let cfg = parse_and_validate("full.kdl", kdl).expect("full config should parse");

    assert!(!cfg.general.focus_follows_mouse);
    assert_eq!(cfg.general.floating_modifier, Modifier::Alt);
    assert_eq!(cfg.general.quasi_modifier, Some(Modifier::Super));
    assert_eq!(cfg.general.quasi_mode, "layout");
    assert_eq!(cfg.general.automatic_scheme, AutomaticScheme::Spiral);
    assert_eq!(cfg.general.monocle_cycle_axis, MonocleCycleAxis::Horizontal);
    assert!(cfg.general.smart_borders);
    assert!(cfg.general.smart_gaps);
    assert_eq!(cfg.general.inner_gap, 12);
    assert_eq!(cfg.general.outer_gap, 6);
    assert_eq!(cfg.general.background, Color::parse_hex("#102030").unwrap());
    assert_eq!(cfg.general.default_floating_size, Size::new(900, 600));

    assert_eq!(cfg.theme.border_width, 3);
    assert_eq!(
        cfg.theme.focused_border,
        Color::parse_hex("#ff0000").unwrap()
    );
    assert_eq!(
        cfg.theme.focused_inactive_border,
        Color::parse_hex("#00ff0080").unwrap()
    );
    assert_eq!(
        cfg.theme.mode_unfocused_border,
        Color::parse_hex("#654321").unwrap()
    );

    assert_eq!(cfg.cursor.theme.as_deref(), Some("Adwaita"));
    assert_eq!(cfg.cursor.size, Some(32));

    assert_eq!(cfg.input.keyboard.xkb_layout.as_deref(), Some("us,de"));
    assert_eq!(
        cfg.input.keyboard.xkb_variant.as_deref(),
        Some("altgr-intl,")
    );
    assert_eq!(cfg.input.keyboard.xkb_model.as_deref(), Some("pc105"));
    assert_eq!(
        cfg.input.keyboard.xkb_options.as_deref(),
        Some("ctrl:nocaps")
    );
    assert!(cfg.input.keyboard.numlock);
    assert_eq!(cfg.input.keyboard.repeat_delay, 250);
    assert_eq!(cfg.input.keyboard.repeat_rate, 45);
    assert!(cfg.input.touchpad.tap);
    assert_eq!(cfg.input.touchpad.dwt, Some(false));
    assert!(cfg.input.touchpad.natural_scroll);
    assert_eq!(cfg.input.touchpad.accel_speed, Some(0.35));
    assert!(cfg.input.touchpad.middle_emulation);

    assert_eq!(cfg.outputs.len(), 2);
    assert_eq!(cfg.outputs[0].name, "DP-1");
    assert_eq!(cfg.outputs[0].position, Some(Point::new(0, 0)));
    assert_eq!(cfg.outputs[0].scale, Some(1.5));
    assert!(cfg.outputs[0].enabled);
    assert_eq!(cfg.outputs[0].transform, OutputTransform::Rot90);
    assert_eq!(cfg.outputs[0].vrr, VrrMode::OnDemand);
    assert!(!cfg.outputs[1].enabled);
    assert_eq!(cfg.outputs[1].transform, OutputTransform::Flipped270);
    assert_eq!(cfg.outputs[1].vrr, VrrMode::On);

    assert_eq!(cfg.workspaces.len(), 2);
    assert_eq!(cfg.workspaces[0].output.as_deref(), Some("DP-1"));
    assert_eq!(cfg.workspaces[1].output, None);
    assert_eq!(
        cfg.spawn_at_startup,
        vec![vec![
            "waybar".to_string(),
            "--config".to_string(),
            "/tmp/bar".to_string()
        ]]
    );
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

    assert_eq!(cfg.window_rules.len(), 1);
    let rule = &cfg.window_rules[0];
    assert_eq!(rule.matcher.app_id.as_deref(), Some("^firefox$"));
    assert_eq!(rule.matcher.title.as_deref(), Some("Picture-in-Picture"));
    assert_eq!(rule.matcher.class.as_deref(), Some("Firefox"));
    assert_eq!(rule.matcher.instance.as_deref(), Some("Navigator"));
    assert_eq!(rule.matcher.role.as_deref(), Some("browser"));
    assert_eq!(rule.matcher.window_type, Some(WindowType::Dialog));
    assert_eq!(rule.matcher.is_xwayland, Some(false));
    assert_eq!(rule.action.floating, Some(true));
    assert_eq!(rule.action.fullscreen, Some(false));
    assert_eq!(rule.action.focus, Some(false));
    assert_eq!(rule.action.workspace.as_deref(), Some("2"));
    assert_eq!(rule.action.size, Some(Size::new(640, 360)));

    assert!(cfg.modes["layout"].one_shot);
    assert!(cfg.modes["default"].binds[0].allow_when_locked);
}

#[test]
fn parses_all_shell_action_bind_syntaxes() {
    let kdl = r##"
        general {
            quasi-modifier "none"
            automatic-scheme "longest-side"
        }

        mode "resize" {
            Escape { enter-mode "default"; }
        }

        binds {
            Mod4+a { close-window; }
            Mod4+b { toggle-fullscreen; }
            Mod4+c { toggle-monocle; }
            Mod4+d { toggle-floating; }
            Mod4+e { focus-layer-toggle; }
            Mod4+f { reload-config; }
            Mod4+g { exit; }
            Mod4+h { focus-parent; }
            Mod4+i { focus-child; }
            Mod4+j { select-shrink; }
            Mod4+l { insert-receptacle; }
            Mod4+m { kill-receptacles; }
            Mod4+n { balance; }
            Mod4+o { equalize; }
            Mod4+p { toggle-mark; }
            Mod4+q { clear-mark; }
            Mod4+r { swap-mark; }
            Mod4+s { move-mark; }
            Mod4+t { collapse-to-leaf; }
            Mod4+u { focus-mru; }
            Mod4+v { visual-start; }
            Mod4+w { visual-exit; }
            Mod4+x { resize-auto-edge; }
            Mod4+y { resize-exit; }
            Mod4+z { latch-normal; }
            Mod4+1 { step-back-mode; }
            Mod4+2 { set-layout "monocle"; }
            Mod4+3 { set-layout "tiled"; }
            Mod4+4 { set-layout "toggle"; }
            Mod4+5 { enter-mode "resize"; }
            Mod4+6 { output-enable "DP-1"; }
            Mod4+7 { output-disable "DP-1"; }
            XF86Display { output-toggle "DP-1"; }
            Mod4+8 { focus-direction "north"; }
            Mod4+9 { focus "next"; }
            Mod4+0 { select-extend "east"; }
            Mod4+Shift+c { swap "biggest"; }
            Mod4+Shift+d { swap "last"; }
            Mod4+Shift+e { swap "east"; }
            Mod4+Shift+f { move "north"; }
            Mod4+Shift+g { rotate 90; }
            Mod4+Shift+h { rotate "180"; }
            Mod4+Shift+i { rotate 270; }
            Mod4+Shift+j { flip "horizontal"; }
            Mod4+Shift+k { flip "vertical"; }
            Mod4+Shift+l { resize "east" 24; }
            Mod4+Shift+m { workspace "code"; }
            Mod4+Shift+n { move-to-workspace "code"; }
            Mod4+Shift+o { focus-monitor "next"; }
            Mod4+Shift+p { focus-monitor "prev"; }
            Mod4+Shift+q { focus-monitor "west"; }
            Mod4+Shift+r { focus-monitor "DP-2"; }
            Mod4+Shift+s { focus-monitor name="HDMI-A-1"; }
            Mod4+Shift+t { open-receptacle "south"; }
            Mod4+Shift+u { visual-move "east"; }
            Mod4+Shift+v { resize-select-edge "west"; }
            Mod4+Shift+w { resize-push-edge "east" -16; }
        }
    "##;

    let cfg = parse_and_validate("actions.kdl", kdl).expect("all actions should parse");
    assert_eq!(cfg.general.quasi_modifier, None);
    let actions: Vec<&ShellAction> = cfg.modes["default"]
        .binds
        .iter()
        .map(|b| &b.action)
        .collect();
    assert!(actions.contains(&&ShellAction::LatchNormal));
    assert!(actions.contains(&&ShellAction::StepBackMode));
    assert!(actions.contains(&&ShellAction::Core(CoreAction::SetLayout {
        selection: LayoutSelection::Monocle
    })));
    assert!(actions.contains(&&ShellAction::Core(CoreAction::Focus {
        direction: FocusDirection::Next
    })));
    assert!(actions.contains(&&ShellAction::Core(CoreAction::Swap {
        target: SwapTarget::Biggest,
        source: None
    })));
    assert!(actions.contains(&&ShellAction::Core(CoreAction::Rotate {
        angle: RotationAngle::Deg180,
        target: None
    })));
    assert!(actions.contains(&&ShellAction::Core(CoreAction::Flip {
        axis: FlipAxis::Vertical,
        target: None
    })));
    assert!(
        actions.contains(&&ShellAction::Core(CoreAction::FocusMonitor {
            target: MonitorTarget::Name("HDMI-A-1".to_string())
        }))
    );
    assert!(
        actions.contains(&&ShellAction::Core(CoreAction::ResizePushEdge {
            direction: Direction::East,
            delta_px: -16
        }))
    );
}

#[test]
fn rejects_syntax_and_io_errors() {
    let err = parse_and_validate("bad.kdl", "general { inner-gap ").unwrap_err();
    assert!(matches!(err, ConfigError::Syntax { ref file, .. } if file == "bad.kdl"));

    let io_err = load_from_path(Path::new("/nonexistent/leaf-missing-config.kdl")).unwrap_err();
    assert!(matches!(io_err, ConfigError::Io { .. }));
}

#[test]
fn rejects_unknown_nodes_properties_and_type_mismatches() {
    let kdl = r##"
        unknown-top-level 123
        general {
            unknown-general #true
            floating-modifier "NotAMod"
            quasi-modifier "Bogus"
            automatic-scheme "diagonal"
            monocle-cycle-axis "diagonal"
            inner-gap "not-an-int"
            focus-follows-mouse 42
            background "not-a-color"
            default-floating-size width=100
        }
        theme {
            unknown-theme "#ffffff"
            border-width #true
        }
        cursor {
            unknown-cursor "x"
            size -4
        }
        input {
            mouse {}
            keyboard {
                unknown-kb #true
            }
            touchpad {
                unknown-tp #true
                accel-speed "fast"
            }
        }
        output-port "DP-1" {
            mode "badmode"
            position 10 20
            position x=10
            position x=10 y=20 z=30
            transform "45"
            vrr "maybe"
            unknown-out #true
        }
        workspace
        workspace "1" "2" foo="bar"
        workspace 123 output=456
        switches {
            tablet-mode { exit; }
            lid-close {}
        }
        window-rule {
            match "pos" unknown-crit="x" window-type="invalid"
            unknown-dir #true
        }
        mode { h { exit; } }
        mode "" { h { exit; } }
        mode "m1" "extra" bad-prop=#true {
            NotAKey+ { exit; }
            Mod4+a "pos" bad=#true { exit; }
            Mod4+b { unknown-action; }
            Mod4+c { close-window "extra"; }
            Mod4+d { set-layout "grid"; }
            Mod4+e { focus "diagonal"; }
            Mod4+f { focus-direction "up"; }
            Mod4+j { swap "nobody"; }
            Mod4+k { rotate 45; }
            Mod4+l { rotate; }
            Mod4+m { flip "diagonal"; }
            Mod4+n { resize "east"; }
            Mod4+o { resize "bogus" 10; }
            Mod4+p { focus-monitor; }
            Mod4+q { focus-monitor "DP-1" name="DP-2" bad=1; }
        }
    "##;

    let msgs = expect_validation_errors(kdl);
    assert!(
        msgs.len() >= 25,
        "expected many parser errors, got {}: {msgs:?}",
        msgs.len()
    );
    assert!(msgs.iter().any(|m| m.contains("unknown-top-level")));
    assert!(msgs.iter().any(|m| m.contains("unknown-general")));
    assert!(msgs.iter().any(|m| m.contains("unknown-theme")));
    assert!(msgs.iter().any(|m| m.contains("unknown-cursor")));
    assert!(msgs.iter().any(|m| m.contains("unknown-kb")));
    assert!(msgs.iter().any(|m| m.contains("unknown-tp")));
    assert!(msgs.iter().any(|m| m.contains("unknown-out")));
    assert!(msgs.iter().any(|m| m.contains("unknown-action")));
    assert!(msgs.iter().any(|m| m.contains("invalid rotation angle")));
    assert!(
        msgs.iter()
            .any(|m| m.contains("unknown monocle-cycle-axis"))
    );
}

#[test]
fn parses_all_monocle_cycle_axis_variants() {
    for (raw, expected) in [
        ("both", MonocleCycleAxis::Both),
        ("horizontal", MonocleCycleAxis::Horizontal),
        ("vertical", MonocleCycleAxis::Vertical),
        ("none", MonocleCycleAxis::None),
    ] {
        let kdl = format!("general {{ monocle-cycle-axis \"{raw}\" }}");
        let cfg = parse_and_validate("monocle.kdl", &kdl)
            .unwrap_or_else(|e| panic!("expected monocle-cycle-axis '{raw}' to parse: {e:?}"));
        assert_eq!(cfg.general.monocle_cycle_axis, expected);
        assert_eq!(cfg.to_core_config().monocle_cycle_axis, expected);
    }
}

#[test]
fn rejects_semantic_validation_errors_across_all_blocks() {
    let kdl = r##"
        general {
            inner-gap -5
            outer-gap -2
            default-floating-size width=0 height=-10
            quasi-modifier "Super"
            quasi-mode "nonexistent-quasi"
        }
        theme {
            border-width -1
        }
        cursor {
            theme "   "
            size 256
        }
        input {
            keyboard {
                repeat-delay -10
                repeat-rate -1
            }
            touchpad {
                accel-speed 2.5
            }
        }
        output-port "" {
            scale 0.0
        }
        output-port "DP-1" {
            scale -1.0
        }
        output-port "DP-1" {}
        workspace ""
        workspace "1"
        workspace "1"
        spawn-at-startup ""
        window-rule {
            match app-id="[unclosed" title="(" class="*bad" instance="[a-" role="(unclosed"
            workspace "  "
            size width=0 height=100
        }
        mode "dup" {
            h { exit; }
            h { reload-config; }
        }
        mode "dup" {
            j { exit; }
        }
        binds {
            Mod4+a { enter-mode "missing-mode"; }
            Mod4+c { spawn ""; }
            Mod4+d { workspace " "; }
            Mod4+e { move-to-workspace ""; }
            Mod4+f { output-enable ""; }
            Mod4+g { output-disable " "; }
            Mod4+h { output-toggle ""; }
        }
    "##;

    let msgs = expect_validation_errors(kdl);
    let expected_substrings = [
        "inner-gap must be non-negative",
        "outer-gap must be non-negative",
        "default-floating-size dimensions must be positive",
        "quasi-mode references unknown mode 'nonexistent-quasi'",
        "border-width must be non-negative",
        "cursor theme name cannot be empty",
        "cursor size must be within 8..=128",
        "repeat-delay must be non-negative",
        "repeat-rate must be non-negative",
        "touchpad accel-speed must be within -1.0..=1.0",
        "output-port name cannot be empty",
        "duplicate `output-port` block for 'DP-1'",
        "scale must be > 0",
        "workspace name cannot be empty",
        "duplicate workspace block for '1'",
        "spawn-at-startup requires a non-empty command",
        "invalid regex in window-rule `app-id`",
        "invalid regex in window-rule `title`",
        "invalid regex in window-rule `class`",
        "invalid regex in window-rule `instance`",
        "invalid regex in window-rule `role`",
        "window-rule workspace name cannot be empty",
        "window-rule size must have positive dimensions",
        "duplicate keybinding 'h' in mode 'dup'",
        "enter-mode references unknown mode 'missing-mode'",
        "spawn action requires a non-empty command",
        "workspace requires a non-empty argument",
        "move-to-workspace requires a non-empty argument",
        "output-enable requires a non-empty argument",
        "output-disable requires a non-empty argument",
        "output-toggle requires a non-empty argument",
    ];
    for needle in expected_substrings {
        assert!(
            msgs.iter().any(|m| m.contains(needle)),
            "expected diagnostic containing {needle:?}, got: {msgs:?}"
        );
    }
}

#[test]
fn standalone_validation_catches_programmatic_action_errors() {
    let mut cfg = Config::default();
    let mode = ModeConfig {
        name: "default".to_string(),
        one_shot: false,
        binds: vec![
            Keybind {
                chord: KeyChord::parse("Mod4+a").unwrap(),
                action: ShellAction::EnterMode {
                    name: "ghost".to_string(),
                },
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            },
            Keybind {
                chord: KeyChord::parse("Mod4+b").unwrap(),
                action: ShellAction::Spawn { argv: vec![] },
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            },
            Keybind {
                chord: KeyChord::parse("Mod4+d").unwrap(),
                action: ShellAction::Core(CoreAction::FocusWorkspace {
                    name: " ".to_string(),
                }),
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            },
            Keybind {
                chord: KeyChord::parse("Mod4+e").unwrap(),
                action: ShellAction::Core(CoreAction::MoveToWorkspace {
                    name: "".to_string(),
                    target: None,
                }),
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            },
        ],
    };
    cfg.modes.insert("default".to_string(), mode);
    cfg.switches.lid_close = Some(ShellAction::OutputDisable {
        name: "".to_string(),
    });
    cfg.switches.lid_open = Some(ShellAction::OutputEnable {
        name: " ".to_string(),
    });

    let errs = validate_config_standalone(&cfg).unwrap_err();
    for needle in [
        "enter-mode references unknown mode 'ghost'",
        "spawn action requires a non-empty command",
        "workspace requires a non-empty argument",
        "move-to-workspace requires a non-empty argument",
        "output-disable requires a non-empty argument",
        "output-enable requires a non-empty argument",
    ] {
        assert!(
            errs.iter().any(|e| e.contains(needle)),
            "expected standalone validation error {needle:?}, got {errs:?}"
        );
    }
}

fn temp_config_dir(prefix: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "leaf-config-test-{prefix}-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn fallback_default_config_is_valid_and_usable() {
    let cfg = Config::fallback_default();
    validate_config_standalone(&cfg).expect("Config::fallback_default() must pass validation");

    assert_eq!(cfg.general.quasi_modifier, Some(Modifier::Super));
    assert_eq!(cfg.general.quasi_mode, "layout");
    assert!(cfg.modes.contains_key("default"));
    assert!(cfg.modes.contains_key("layout"));
    assert!(cfg.modes.contains_key("visual"));
    assert!(cfg.modes.contains_key("resize"));

    let layout = &cfg.modes["layout"];
    // Terminal launcher on Return probing $TERMINAL and common terminals.
    assert!(layout.binds.iter().any(|b| {
        b.chord.key == "Return"
            && b.chord.modifiers.is_empty()
            && matches!(&b.action, ShellAction::Spawn { argv } if argv.len() >= 3 && argv[2].contains("TERMINAL") && argv[2].contains("alacritty"))
    }));
    // Close window (x).
    assert!(layout.binds.iter().any(|b| {
        b.chord.key == "x"
            && b.chord.modifiers.is_empty()
            && b.action == ShellAction::Core(CoreAction::Close { target: None })
    }));
    // Directional focus (h/j/k/l + arrows).
    for (key, dir) in [
        ("h", FocusDirection::West),
        ("j", FocusDirection::South),
        ("k", FocusDirection::North),
        ("l", FocusDirection::East),
        ("Left", FocusDirection::West),
        ("Down", FocusDirection::South),
        ("Up", FocusDirection::North),
        ("Right", FocusDirection::East),
    ] {
        assert!(
            layout.binds.iter().any(|b| {
                b.chord.key == key
                    && b.chord.modifiers.is_empty()
                    && b.action == ShellAction::Core(CoreAction::Focus { direction: dir })
            }),
            "missing layout focus bind for {key}"
        );
    }
    // Workspaces 1..=10.
    for ws in 1..=10 {
        let ws_str = ws.to_string();
        assert!(
            layout.binds.iter().any(|b| {
                b.action
                    == ShellAction::Core(CoreAction::FocusWorkspace {
                        name: ws_str.clone(),
                    })
            }),
            "missing workspace {ws} bind"
        );
    }
    // Reload config and exit.
    assert!(
        layout
            .binds
            .iter()
            .any(|b| b.action == ShellAction::ReloadConfig)
    );
    assert!(layout.binds.iter().any(|b| b.action == ShellAction::Exit));
}

#[test]
fn include_merges_multi_file_tree_with_overrides_and_optional_missing() {
    let dir = temp_config_dir("include-merge");
    let sub = dir.join("conf.d");
    std::fs::create_dir_all(&sub).unwrap();

    std::fs::write(
        dir.join("config.kdl"),
        r##"
        general {
            inner-gap 4
            outer-gap 2
            quasi-modifier "Mod4"
            quasi-mode "layout"
        }
        theme {
            border-width 2
            focused-border "#112233"
        }
        cursor {
            theme "Adwaita"
            size 24
        }
        input {
            keyboard {
                xkb-layout "us"
                numlock #true
            }
        }
        switches {
            lid-close { output-disable "eDP-1" }
        }
        output-port "DP-1" {
            scale 2.0
        }
        workspace "1" output="DP-1"
        spawn-at-startup "waybar"
        window-rule {
            match window-type="dialog"
            floating #true
        }
        binds {
            Mod4+Return { spawn "foot" }
        }
        mode "layout" {
            h { focus-direction "west" }
        }
        mode "leader" one-shot=#true {
            a { reload-config }
        }

        include "conf.d/overrides.kdl"
        include "conf.d/does-not-exist.kdl" optional=#true
        "##,
    )
    .unwrap();

    std::fs::write(
        sub.join("overrides.kdl"),
        r##"
        general {
            inner-gap 10
        }
        theme {
            border-width 4
        }
        cursor {
            size 32
        }
        input {
            touchpad {
                natural-scroll #true
            }
        }
        switches {
            lid-open { output-enable "eDP-1" }
        }
        output-port "eDP-1" {
            scale 1.5
        }
        workspace "2" output="eDP-1"
        spawn-at-startup "mako"
        window-rule {
            match app-id="pavucontrol"
            floating #true
        }
        include "../extra-binds.kdl"
        "##,
    )
    .unwrap();

    std::fs::write(
        dir.join("extra-binds.kdl"),
        r##"
        binds {
            Mod4+q { exit }
        }
        mode "layout" {
            l { focus-direction "east" }
        }
        mode "leader" {
            b { exit }
        }
        "##,
    )
    .unwrap();

    let cfg = load_from_path(&dir.join("config.kdl")).expect("multi-file include should succeed");
    // Last-wins scalar overrides while preserving non-overridden fields.
    assert_eq!(cfg.general.inner_gap, 10);
    assert_eq!(cfg.general.outer_gap, 2);
    assert_eq!(cfg.theme.border_width, 4);
    assert_eq!(
        cfg.theme.focused_border,
        Color::from_rgba(0x11, 0x22, 0x33, 0xFF)
    );
    assert_eq!(cfg.cursor.theme.as_deref(), Some("Adwaita"));
    assert_eq!(cfg.cursor.size, Some(32));
    assert_eq!(cfg.input.keyboard.xkb_layout.as_deref(), Some("us"));
    assert!(cfg.input.keyboard.numlock);
    assert!(cfg.input.touchpad.natural_scroll);
    assert!(cfg.switches.lid_close.is_some());
    assert!(cfg.switches.lid_open.is_some());

    // Appended collections.
    assert_eq!(cfg.outputs.len(), 2);
    assert_eq!(cfg.workspaces.len(), 2);
    assert_eq!(cfg.spawn_at_startup.len(), 2);
    assert_eq!(cfg.window_rules.len(), 2);

    // Merged default binds and named modes (preserving one-shot on "leader").
    assert_eq!(cfg.modes["default"].binds.len(), 2);
    assert_eq!(cfg.modes["layout"].binds.len(), 2);
    assert!(cfg.modes["leader"].one_shot);
    assert_eq!(cfg.modes["leader"].binds.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn include_rejects_missing_required_file_cycles_and_depth_limit() {
    let dir = temp_config_dir("include-errors");

    // 1. Missing required include.
    let missing_root = dir.join("missing-root.kdl");
    std::fs::write(&missing_root, r#"include "nope.kdl""#).unwrap();
    let err = load_from_path(&missing_root).unwrap_err();
    let ConfigError::Validation { errors, .. } = &err else {
        panic!("expected Validation error, got {err:?}");
    };
    assert!(
        errors[0]
            .message
            .contains("failed to read included config file")
    );
    assert!(errors[0].src.name().ends_with("missing-root.kdl"));

    // 2. Direct self-cycle.
    let self_cycle = dir.join("self.kdl");
    std::fs::write(&self_cycle, r#"include "self.kdl""#).unwrap();
    let err = load_from_path(&self_cycle).unwrap_err();
    let ConfigError::Validation { errors, .. } = &err else {
        panic!("expected Validation error, got {err:?}");
    };
    assert!(errors[0].message.contains("include cycle detected"));

    // 3. Indirect cycle (a.kdl -> b.kdl -> a.kdl).
    let a = dir.join("a.kdl");
    let b = dir.join("b.kdl");
    std::fs::write(&a, r#"include "b.kdl""#).unwrap();
    std::fs::write(&b, r#"include "a.kdl""#).unwrap();
    let err = load_from_path(&a).unwrap_err();
    let ConfigError::Validation { errors, .. } = &err else {
        panic!("expected Validation error, got {err:?}");
    };
    assert!(errors[0].message.contains("include cycle detected"));
    assert!(errors[0].src.name().ends_with("b.kdl"));

    // 4. Recursion depth limit.
    for i in 0..=(leaf_config::MAX_INCLUDE_DEPTH + 1) {
        let p = dir.join(format!("depth-{i}.kdl"));
        if i <= leaf_config::MAX_INCLUDE_DEPTH {
            std::fs::write(&p, format!(r#"include "depth-{}.kdl""#, i + 1)).unwrap();
        } else {
            std::fs::write(&p, "general { inner-gap 1 }").unwrap();
        }
    }
    let err = load_from_path(&dir.join("depth-0.kdl")).unwrap_err();
    let ConfigError::Validation { errors, .. } = &err else {
        panic!("expected Validation error, got {err:?}");
    };
    assert!(errors[0].message.contains("maximum include depth"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn include_reports_file_accurate_miette_diagnostics_for_syntax_and_semantic_errors() {
    let dir = temp_config_dir("include-diags");

    // 1. Syntax error inside included file points to the included file.
    let root_syn = dir.join("root-syn.kdl");
    let bad_syn = dir.join("bad-syntax.kdl");
    std::fs::write(&root_syn, r#"include "bad-syntax.kdl""#).unwrap();
    std::fs::write(&bad_syn, "general {\n    inner-gap 10\n").unwrap();
    let err = load_from_path(&root_syn).unwrap_err();
    match &err {
        ConfigError::Syntax { file, errors } => {
            assert!(file.ends_with("bad-syntax.kdl"), "got file={file}");
            assert!(!errors.is_empty());
            assert!(errors[0].src.name().ends_with("bad-syntax.kdl"));
        }
        other => panic!("expected ConfigError::Syntax, got {other:?}"),
    }
    let rendered = format!("{:?}", leaf_config::miette::Report::new(err));
    assert!(rendered.contains("bad-syntax.kdl"));

    // 2. Semantic errors (bad gap, duplicate output, duplicate workspace, duplicate bind across files)
    //    each point to the exact included file that introduced the error.
    let root_sem = dir.join("root-sem.kdl");
    let bad_sem = dir.join("bad-semantic.kdl");
    std::fs::write(
        &root_sem,
        r#"
        output-port "DP-1" { scale 2.0 }
        workspace "1" output="DP-1"
        mode "layout" {
            h { focus-direction "west" }
        }
        include "bad-semantic.kdl"
        "#,
    )
    .unwrap();
    std::fs::write(
        &bad_sem,
        r#"
        general {
            inner-gap -7
        }
        output-port "DP-1" { scale 1.5 }
        workspace "1" output="eDP-1"
        mode "layout" {
            h { focus-direction "east" }
        }
        "#,
    )
    .unwrap();

    let err = load_from_path(&root_sem).unwrap_err();
    let ConfigError::Validation { errors, .. } = &err else {
        panic!("expected Validation error, got {err:?}");
    };
    assert_eq!(errors.len(), 4, "expected 4 errors, got {errors:?}");
    for diag in errors {
        assert!(
            diag.src.name().ends_with("bad-semantic.kdl"),
            "expected diagnostic to point to bad-semantic.kdl, got {} ({})",
            diag.src.name(),
            diag.message
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn include_rejects_malformed_directive_syntax() {
    let msgs = expect_validation_errors(
        r#"
        include
        include ""
        include "a.kdl" bogus=#true
        include "a.kdl" optional=#true { child }
        "#,
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("`include` requires a file path argument"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("`include` path cannot be empty"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("unknown property 'bogus' on `include`"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("`include` does not accept a child block"))
    );
}

#[test]
fn parses_expanded_libinput_sections_device_rules_and_switch_xkb_layout() {
    let kdl = r#"
        input {
            keyboard {
                xkb-layout "us,de,fr"
            }
            touchpad {
                tap #true
                dwt #true
                disable-while-trackpointing #true
                tap-button-map "lmr"
                drag #true
                drag-lock #true
                click-method "clickfinger"
                accel-profile "adaptive"
                accel-speed 0.25
                natural-scroll #true
                left-handed #true
                middle-emulation #true
                scroll-method "two-finger"
                scroll-button 274
                scroll-factor 0.75
            }
            pointer {
                accel-profile "flat"
                accel-speed -0.2
                natural-scroll #false
                left-handed #false
                middle-emulation #true
                scroll-method "on-button-down"
                scroll-button 274
                scroll-factor 1.5
            }
            trackpoint {
                accel-profile "adaptive"
                accel-speed 0.4
                natural-scroll #false
                left-handed #false
                middle-emulation #false
                scroll-method "on-button-down"
                scroll-button 274
                scroll-factor 1.25
            }
            device {
                match name="Logitech.*G Pro" type="pointer"
                accel-profile "flat"
                accel-speed 0.0
                scroll-factor 2.0
            }
            device {
                match name="SYNA.*" type="touchpad"
                click-method "button-areas"
                tap #false
                scroll-factor 0.5
            }
        }

        binds {
            Mod4+Space { switch-xkb-layout "next" }
            Mod4+Shift+Space { switch-xkb-layout "prev" }
            Mod4+1 { switch-xkb-layout 0 }
            Mod4+2 { switch-xkb-layout "1" }
        }
    "#;

    let cfg = parse_and_validate("libinput-xkb.kdl", kdl).expect("valid config");

    // Touchpad fields
    let tp = &cfg.input.touchpad;
    assert!(tp.tap);
    assert_eq!(tp.dwt, Some(true));
    assert_eq!(tp.disable_while_trackpointing, Some(true));
    assert_eq!(tp.tap_button_map, Some(TapButtonMap::Lmr));
    assert_eq!(tp.drag, Some(true));
    assert_eq!(tp.drag_lock, Some(true));
    assert_eq!(tp.click_method, Some(ClickMethod::ClickFinger));
    assert_eq!(tp.accel_profile, Some(AccelProfile::Adaptive));
    assert_eq!(tp.accel_speed, Some(0.25));
    assert!(tp.natural_scroll);
    assert!(tp.left_handed);
    assert!(tp.middle_emulation);
    assert_eq!(tp.scroll_method, Some(ScrollMethod::TwoFinger));
    assert_eq!(tp.scroll_button, Some(274));
    assert_eq!(tp.scroll_factor, Some(0.75));

    // Pointer & trackpoint fields
    assert_eq!(cfg.input.pointer.accel_profile, Some(AccelProfile::Flat));
    assert_eq!(cfg.input.pointer.accel_speed, Some(-0.2));
    assert_eq!(cfg.input.pointer.scroll_factor, Some(1.5));
    assert_eq!(
        cfg.input.trackpoint.accel_profile,
        Some(AccelProfile::Adaptive)
    );
    assert_eq!(cfg.input.trackpoint.accel_speed, Some(0.4));
    assert_eq!(cfg.input.trackpoint.scroll_factor, Some(1.25));

    // Precedence: matching device rule overrides type-level settings without leaking.
    let gpro = cfg
        .input
        .resolve_device("Logitech G Pro Wireless", InputDeviceType::Pointer);
    assert_eq!(gpro.accel_profile, Some(AccelProfile::Flat));
    assert_eq!(gpro.accel_speed, Some(0.0));
    assert_eq!(gpro.scroll_factor, 2.0);
    assert_eq!(gpro.middle_emulation, Some(true)); // inherited from `pointer`

    let other_mouse = cfg
        .input
        .resolve_device("Generic USB Optical Mouse", InputDeviceType::Pointer);
    assert_eq!(other_mouse.accel_speed, Some(-0.2));
    assert_eq!(other_mouse.scroll_factor, 1.5);

    let syna_tp = cfg
        .input
        .resolve_device("SYNA32B7:00 Touchpad", InputDeviceType::Touchpad);
    assert_eq!(syna_tp.tap, Some(false));
    assert_eq!(syna_tp.click_method, Some(ClickMethod::ButtonAreas));
    assert_eq!(syna_tp.scroll_factor, 0.5);
    assert_eq!(syna_tp.disable_while_trackpointing, Some(true)); // inherited from `touchpad`

    // Same name as touchpad rule, but classified as pointer -> must NOT match touchpad-typed rule.
    let syna_ptr = cfg
        .input
        .resolve_device("SYNA32B7:00 Mouse", InputDeviceType::Pointer);
    assert_eq!(syna_ptr.tap, None);
    assert_eq!(syna_ptr.scroll_factor, 1.5);

    // Trackpoint inherits trackpoint block, unaffected by pointer/touchpad rules.
    let tp_stick = cfg
        .input
        .resolve_device("TPPS/2 Elan TrackPoint", InputDeviceType::Trackpoint);
    assert_eq!(tp_stick.accel_speed, Some(0.4));
    assert_eq!(tp_stick.scroll_factor, 1.25);

    // `switch-xkb-layout` binds
    let binds = &cfg.default_mode().unwrap().binds;
    assert_eq!(
        binds[0].action,
        ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Next
        }
    );
    assert_eq!(
        binds[1].action,
        ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Prev
        }
    );
    assert_eq!(
        binds[2].action,
        ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Index(0)
        }
    );
    assert_eq!(
        binds[3].action,
        ShellAction::SwitchXkbLayout {
            target: XkbLayoutTarget::Index(1)
        }
    );
}

#[test]
fn touchpad_dwt_defaults_to_none_deferring_to_libinput() {
    let default_cfg = Config::default();
    assert_eq!(default_cfg.input.touchpad.dwt, None);
    let resolved = default_cfg
        .input
        .resolve_device("SYNA32B7:00 Touchpad", InputDeviceType::Touchpad);
    assert_eq!(resolved.dwt, None);

    let per_device_cfg = parse_and_validate(
        "dwt-override.kdl",
        r#"
        input {
            device {
                match name="SYNA.*" type="touchpad"
                dwt #false
            }
        }
        "#,
    )
    .expect("valid config");
    assert_eq!(per_device_cfg.input.touchpad.dwt, None);
    assert_eq!(
        per_device_cfg
            .input
            .resolve_device("SYNA32B7:00 Touchpad", InputDeviceType::Touchpad)
            .dwt,
        Some(false)
    );
    assert_eq!(
        per_device_cfg
            .input
            .resolve_device("ELAN Touchpad", InputDeviceType::Touchpad)
            .dwt,
        None
    );
}

#[test]
fn rejects_invalid_libinput_and_switch_xkb_layout_values() {
    let msgs = expect_validation_errors(
        r#"
        input {
            touchpad {
                accel-profile "turbo"
                click-method "magic"
                tap-button-map "rlm"
                scroll-method "diagonal"
                scroll-button -5
                accel-speed 1.5
                scroll-factor 0.0
            }
            pointer {
                accel-speed -2.0
                scroll-factor -1.0
            }
            trackpoint {
                accel-speed 2.5
                scroll-factor -0.1
            }
            device {
                match name="[unclosed" type="joystick"
                accel-speed -1.2
                scroll-factor 0.0
            }
        }
        binds {
            Mod4+a { switch-xkb-layout "bogus" }
            Mod4+b { switch-xkb-layout -1 }
            Mod4+c { switch-xkb-layout }
        }
        "#,
    );

    assert!(msgs.iter().any(|m| m.contains("unknown accel-profile")));
    assert!(msgs.iter().any(|m| m.contains("unknown click-method")));
    assert!(msgs.iter().any(|m| m.contains("unknown tap-button-map")));
    assert!(msgs.iter().any(|m| m.contains("unknown scroll-method")));
    assert!(msgs.iter().any(|m| m.contains("scroll-button")));
    assert!(msgs.iter().any(|m| m.contains("touchpad accel-speed")));
    assert!(msgs.iter().any(|m| m.contains("touchpad scroll-factor")));
    assert!(msgs.iter().any(|m| m.contains("pointer accel-speed")));
    assert!(msgs.iter().any(|m| m.contains("pointer scroll-factor")));
    assert!(msgs.iter().any(|m| m.contains("trackpoint accel-speed")));
    assert!(msgs.iter().any(|m| m.contains("trackpoint scroll-factor")));
    assert!(msgs.iter().any(|m| m.contains("unknown input device type")));
    assert!(
        msgs.iter()
            .any(|m| m.contains("invalid regex in input.device"))
    );
    assert!(msgs.iter().any(|m| m.contains("device accel-speed")));
    assert!(msgs.iter().any(|m| m.contains("device scroll-factor")));
    assert!(
        msgs.iter()
            .any(|m| m.contains("invalid switch-xkb-layout target"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("`switch-xkb-layout` expects a single target"))
    );
}

#[test]
fn parses_ring_actions_window_rule_and_urgent_border() {
    let default_cfg = parse_and_validate("<default>", "").unwrap();
    assert_eq!(
        default_cfg.theme.urgent_border,
        Color::from_rgba(0xBF, 0x61, 0x6A, 0xFF)
    );
    assert!(!default_cfg.general.ring_show_on_add);

    let kdl = r##"
        general {
            ring-show-on-add #true
        }
        theme {
            urgent-border "#FF5555"
        }
        window-rule {
            match app-id="^dropdown$"
            ring #true
        }
        binds {
            Mod4+minus { ring-toggle }
            Mod4+Shift+minus { ring-toggle-window }
            Mod4+bracketleft { ring-prev }
            Mod4+bracketright { ring-next }
        }
    "##;

    let cfg = parse_and_validate("<test>", kdl).unwrap();
    assert!(cfg.general.ring_show_on_add);
    assert!(cfg.to_core_config().ring_show_on_add);
    assert_eq!(
        cfg.theme.urgent_border,
        Color::from_rgba(0xFF, 0x55, 0x55, 0xFF)
    );
    assert_eq!(cfg.window_rules.len(), 1);
    assert_eq!(cfg.window_rules[0].action.ring, Some(true));

    let binds = &cfg.modes["default"].binds;
    assert_eq!(binds.len(), 4);
    assert_eq!(binds[0].action, ShellAction::Core(CoreAction::RingToggle));
    assert_eq!(
        binds[1].action,
        ShellAction::Core(CoreAction::RingToggleWindow { target: None })
    );
    assert_eq!(binds[2].action, ShellAction::Core(CoreAction::RingPrev));
    assert_eq!(binds[3].action, ShellAction::Core(CoreAction::RingNext));

    let err_msgs = expect_validation_errors(
        r#"
        binds {
            Mod4+a { ring-toggle 1 }
            Mod4+b { ring-prev 0 }
        }
        "#,
    );
    assert!(
        err_msgs
            .iter()
            .any(|m| m.contains("`ring-toggle` does not accept arguments"))
    );
    assert!(
        err_msgs
            .iter()
            .any(|m| m.contains("`ring-prev` does not accept arguments"))
    );
}

#[test]
fn parses_gestures_block_and_workspace_cycle_actions() {
    let kdl = r#"
        gestures {
            swipe-threshold 150
            swipe fingers=3 direction="left" { workspace-next }
            swipe fingers=3 direction="right" { workspace-prev }
            swipe 4 "up" { toggle-fullscreen }
        }
        binds {
            Mod4+BracketRight { focus-workspace-next }
            Mod4+BracketLeft  { focus-workspace-prev }
        }
    "#;

    let cfg = parse_and_validate("<test>", kdl).unwrap();
    assert!((cfg.gestures.swipe_threshold - 150.0).abs() < 1e-6);
    assert_eq!(cfg.gestures.swipes.len(), 3);
    assert_eq!(cfg.gestures.swipes[0].fingers, 3);
    assert_eq!(
        cfg.gestures.swipes[0].direction,
        leaf_config::SwipeDirection::Left
    );
    assert_eq!(
        cfg.gestures.swipes[0].action,
        ShellAction::Core(CoreAction::FocusWorkspaceNext)
    );
    assert_eq!(cfg.gestures.swipes[1].fingers, 3);
    assert_eq!(
        cfg.gestures.swipes[1].direction,
        leaf_config::SwipeDirection::Right
    );
    assert_eq!(
        cfg.gestures.swipes[1].action,
        ShellAction::Core(CoreAction::FocusWorkspacePrev)
    );
    assert_eq!(cfg.gestures.swipes[2].fingers, 4);
    assert_eq!(
        cfg.gestures.swipes[2].direction,
        leaf_config::SwipeDirection::Up
    );
    assert_eq!(
        cfg.gestures.swipes[2].action,
        ShellAction::Core(CoreAction::ToggleFullscreen { target: None })
    );

    let binds = &cfg.modes["default"].binds;
    assert_eq!(
        binds[0].action,
        ShellAction::Core(CoreAction::FocusWorkspaceNext)
    );
    assert_eq!(
        binds[1].action,
        ShellAction::Core(CoreAction::FocusWorkspacePrev)
    );
}

#[test]
fn rejects_invalid_gestures_configuration() {
    let msgs = expect_validation_errors(
        r#"
        gestures {
            swipe-threshold 0
            swipe fingers=2 direction="left" { workspace-next }
            swipe fingers=6 direction="right" { workspace-prev }
            swipe fingers=-1 direction="up" { workspace-next }
            swipe fingers=3 direction="diagonal" { workspace-next }
            swipe fingers=3 direction="left" { workspace-next }
            swipe fingers=3 direction="left" { workspace-prev }
            unknown-opt 42
        }
        "#,
    );

    assert!(
        msgs.iter()
            .any(|m| m.contains("gestures swipe-threshold must be > 0")),
        "msgs: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .filter(|m| m.contains("swipe finger count must be between 3 and 5"))
            .count()
            >= 3,
        "msgs: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("unknown swipe direction")),
        "msgs: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("duplicate swipe binding")),
        "msgs: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("unknown option 'unknown-opt' in `gestures` block")),
        "msgs: {msgs:?}"
    );
}

#[test]
fn parses_input_tablet_configuration() {
    let cfg = parse_and_validate(
        "tablet.kdl",
        r#"
        input {
            tablet {
                output "DP-1"
            }
        }
        "#,
    )
    .expect("valid input.tablet config should parse");
    assert_eq!(cfg.input.tablet.output.as_deref(), Some("DP-1"));

    let default_cfg = parse_and_validate("tablet-empty.kdl", "input { tablet { } }")
        .expect("empty input.tablet block should parse with default None");
    assert_eq!(default_cfg.input.tablet.output, None);
}

#[test]
fn rejects_invalid_input_tablet_configuration() {
    let msgs = expect_validation_errors(
        r#"
        input {
            tablet {
                output "   "
                bogus #true
            }
        }
        "#,
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("input.tablet output name cannot be empty")),
        "msgs: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("unknown option 'bogus' in `input.tablet` block")),
        "msgs: {msgs:?}"
    );

    let mut programmatic = Config::default();
    programmatic.input.tablet.output = Some(String::new());
    let errs = validate_config_standalone(&programmatic).unwrap_err();
    assert!(
        errs.iter()
            .any(|e| e.contains("input.tablet output name cannot be empty")),
        "errs: {errs:?}"
    );
}

#[test]
fn parses_output_mirror_configuration_and_action() {
    let cfg = parse_and_validate(
        "mirror.kdl",
        r#"
        output-port "eDP-1" {
            mode "2256x1504@60"
            scale 1.5
        }
        output-port "HDMI-A-1" {
            mode "1920x1080@60"
            mirror "eDP-1"
        }
        binds {
            Mod4+m { output-mirror "HDMI-A-1" "eDP-1" }
            Mod4+Shift+m { output-mirror "HDMI-A-1" "off" }
        }
        "#,
    )
    .expect("valid output mirror config should parse");

    assert_eq!(cfg.outputs.len(), 2);
    assert_eq!(cfg.outputs[0].name, "eDP-1");
    assert_eq!(cfg.outputs[0].mirror, None);
    assert_eq!(cfg.outputs[1].name, "HDMI-A-1");
    assert_eq!(cfg.outputs[1].mirror.as_deref(), Some("eDP-1"));

    let binds = &cfg.modes["default"].binds;
    assert_eq!(
        binds[0].action,
        ShellAction::OutputMirror {
            output: "HDMI-A-1".to_string(),
            source: Some("eDP-1".to_string()),
        }
    );
    assert_eq!(
        binds[1].action,
        ShellAction::OutputMirror {
            output: "HDMI-A-1".to_string(),
            source: None,
        }
    );
}

#[test]
fn rejects_output_mirror_self_cycle_chain_and_empty_target() {
    // Self-mirror
    let self_errs = expect_validation_errors(
        r#"
        output-port "DP-1" {
            mirror "DP-1"
        }
        "#,
    );
    assert!(
        self_errs
            .iter()
            .any(|m| m.contains("output 'DP-1' cannot mirror itself")),
        "self_errs: {self_errs:?}"
    );

    // Cycle A -> B -> A
    let cycle_errs = expect_validation_errors(
        r#"
        output-port "A" { mirror "B" }
        output-port "B" { mirror "A" }
        "#,
    );
    assert!(
        cycle_errs
            .iter()
            .any(|m| m.contains("mirror cycle detected")),
        "cycle_errs: {cycle_errs:?}"
    );

    // Chain A -> B -> C
    let chain_errs = expect_validation_errors(
        r#"
        output-port "A" { mirror "B" }
        output-port "B" { mirror "C" }
        output-port "C" { scale 1.0 }
        "#,
    );
    assert!(
        chain_errs
            .iter()
            .any(|m| m.contains("chained mirror not allowed")),
        "chain_errs: {chain_errs:?}"
    );

    // Empty mirror target
    let empty_errs = expect_validation_errors(
        r#"
        output-port "HDMI-A-1" { mirror "   " }
        "#,
    );
    assert!(
        empty_errs
            .iter()
            .any(|m| m.contains("mirror target cannot be empty")),
        "empty_errs: {empty_errs:?}"
    );
}

#[test]
fn parses_xwayland_scale_modes_and_fixed_values() {
    // Default is Auto.
    let default_cfg = parse_and_validate("default.kdl", "").unwrap();
    assert_eq!(default_cfg.xwayland.scale, XWaylandScale::Auto);

    let auto_cfg = parse_and_validate("auto.kdl", r#"xwayland { scale "auto" }"#).unwrap();
    assert_eq!(auto_cfg.xwayland.scale, XWaylandScale::Auto);

    let int_cfg = parse_and_validate("int.kdl", r#"xwayland { scale "integer" }"#).unwrap();
    assert_eq!(int_cfg.xwayland.scale, XWaylandScale::Integer);

    let none_cfg = parse_and_validate("none.kdl", r#"xwayland { scale "none" }"#).unwrap();
    assert_eq!(none_cfg.xwayland.scale, XWaylandScale::Fixed(1.0));

    let frac_cfg = parse_and_validate("frac.kdl", "xwayland { scale 1.5 }").unwrap();
    assert_eq!(frac_cfg.xwayland.scale, XWaylandScale::Fixed(1.5));

    let whole_cfg = parse_and_validate("whole.kdl", "xwayland { scale 2 }").unwrap();
    assert_eq!(whole_cfg.xwayland.scale, XWaylandScale::Fixed(2.0));
}

#[test]
fn rejects_invalid_xwayland_scale_values() {
    for (kdl, expected) in [
        (
            r#"xwayland { scale "bogus" }"#,
            "unknown xwayland scale mode",
        ),
        ("xwayland { scale 0 }", "positive finite number"),
        ("xwayland { scale 0.0 }", "positive finite number"),
        ("xwayland { scale -1.5 }", "positive finite number"),
        ("xwayland { scale #true }", "must be"),
        ("xwayland { scale }", "single positional value"),
        ("xwayland { unknown-opt 1 }", "unknown option 'unknown-opt'"),
    ] {
        let errs = expect_validation_errors(kdl);
        assert!(
            errs.iter().any(|m| m.contains(expected)),
            "for `{kdl}` expected error containing `{expected}`, got {errs:?}"
        );
    }

    // Standalone validation catches non-finite programmatic scales (NaN / Inf).
    for bad_scale in [0.0, -2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut cfg = Config::default();
        cfg.xwayland.scale = XWaylandScale::Fixed(bad_scale);
        let errs = validate_config_standalone(&cfg).unwrap_err();
        assert!(
            errs.iter().any(|m| m.contains("positive finite number")),
            "expected error for scale {bad_scale}, got {errs:?}"
        );
    }
}

#[test]
fn parses_output_allow_tearing_opt_in() {
    let kdl = r#"
        output-port "DP-1" {
            allow-tearing #true
        }
        output-port "DP-2" {
            allow-tearing #false
        }
        output-port "eDP-1" {
            scale 1.5
        }
    "#;
    let cfg = parse_and_validate("tearing.kdl", kdl).unwrap();
    assert_eq!(cfg.outputs.len(), 3);
    assert!(cfg.outputs[0].allow_tearing);
    assert!(!cfg.outputs[1].allow_tearing);
    // Default is strictly opt-in (`false`).
    assert!(!cfg.outputs[2].allow_tearing);
}

#[test]
fn rejects_non_boolean_output_allow_tearing() {
    let errs = expect_validation_errors(r#"output-port "DP-1" { allow-tearing "yes" }"#);
    assert!(
        errs.iter().any(|m| m.contains("boolean")),
        "expected boolean type error, got {errs:?}"
    );
}

#[test]
fn parses_output_allow_overlay_scanout_opt_in() {
    let kdl = r#"
        output-port "DP-1" {
            allow-overlay-scanout #true
        }
        output-port "DP-2" {
            allow-overlay-scanout #false
        }
        output-port "eDP-1" {
            scale 1.5
        }
    "#;
    let cfg = parse_and_validate("overlay.kdl", kdl).unwrap();
    assert_eq!(cfg.outputs.len(), 3);
    assert_eq!(cfg.outputs[0].allow_overlay_scanout, Some(true));
    assert_eq!(cfg.outputs[1].allow_overlay_scanout, Some(false));
    // Default is `None` (resolved to `false`).
    assert_eq!(cfg.outputs[2].allow_overlay_scanout, None);
}

#[test]
fn rejects_non_boolean_output_allow_overlay_scanout() {
    let errs = expect_validation_errors(r#"output-port "DP-1" { allow-overlay-scanout "yes" }"#);
    assert!(
        errs.iter().any(|m| m.contains("boolean")),
        "expected boolean type error, got {errs:?}"
    );
}

#[test]
fn keysym_syntax_validation_and_case_insensitive_duplicate_detection() {
    // Valid XKB-style keysyms (ASCII [A-Za-z0-9_]) parse cleanly.
    for valid in [
        "Mod4+Return",
        "Mod4+XF86AudioRaiseVolume",
        "Mod4+KP_Enter",
        "Mod4+1",
        "Escape",
    ] {
        assert!(
            KeyChord::parse(valid).is_ok(),
            "expected '{valid}' to be accepted"
        );
    }

    // Invalid keysym syntax (whitespace, punctuation, non-ASCII) is rejected.
    for invalid in [
        "Mod4+a b",
        "Mod4+!",
        "Mod4+Return!",
        "Mod4+é",
        "Mod4+ Return",
        "Mod4+Return ",
    ] {
        assert!(
            KeyChord::parse(invalid).is_err(),
            "expected '{invalid}' to be rejected"
        );
    }

    // Programmatic invalid keysym is also caught by validate_config_standalone.
    let mut prog_cfg = Config::default();
    prog_cfg.modes.insert(
        "default".to_string(),
        ModeConfig {
            name: "default".to_string(),
            one_shot: false,
            binds: vec![Keybind {
                chord: KeyChord {
                    modifiers: vec![Modifier::Super],
                    key: "bad key!".to_string(),
                    raw: "Mod4+bad key!".to_string(),
                },
                action: ShellAction::Exit,
                allow_when_locked: false,
                allow_when_inhibited: false,
                repeat: false,
            }],
        },
    );
    let prog_errs = validate_config_standalone(&prog_cfg).unwrap_err();
    assert!(
        prog_errs.iter().any(|m| m.contains("invalid keysym")),
        "expected invalid keysym error, got {prog_errs:?}"
    );

    // Case-insensitive duplicate chords in the same mode are rejected.
    let dup_errs = expect_validation_errors(
        r#"
        binds {
            Mod4+Space { exit }
            Mod4+space { reload-config }
            Mod4+Return { exit }
            Mod4+return { reload-config }
        }
        "#,
    );
    assert!(
        dup_errs
            .iter()
            .any(|m| m.contains("duplicate keybinding 'Mod4+space'")),
        "expected case-insensitive duplicate for Mod4+space, got {dup_errs:?}"
    );
    assert!(
        dup_errs
            .iter()
            .any(|m| m.contains("duplicate keybinding 'Mod4+return'")),
        "expected case-insensitive duplicate for Mod4+return, got {dup_errs:?}"
    );

    // Distinct modifier sets on the same key (e.g. `v` vs `Shift+v`) remain valid.
    parse_and_validate(
        "distinct-mods.kdl",
        r#"
        mode "layout" {
            v { enter-mode "default" }
            Shift+v { enter-mode "default" }
        }
        "#,
    )
    .expect("distinct modifier sets on same key must remain valid");
}

#[test]
fn include_enforces_total_cap_file_size_regular_file_and_rejects_relative_in_memory() {
    let dir = temp_config_dir("include-hardening");

    // 1. Diamond DAG: 9 levels each including the next level twice = 2^9 = 512 expansions
    //    (depth 9 < MAX_INCLUDE_DEPTH=16, but total > MAX_TOTAL_INCLUDES=256).
    for level in 0..9 {
        let content = format!(
            "include \"dag-{next}.kdl\"\ninclude \"dag-{next}.kdl\"\n",
            next = level + 1
        );
        std::fs::write(dir.join(format!("dag-{level}.kdl")), content).unwrap();
    }
    std::fs::write(dir.join("dag-9.kdl"), "general { inner-gap 4 }\n").unwrap();

    let err = load_from_path(&dir.join("dag-0.kdl")).unwrap_err();
    match err {
        ConfigError::Validation { errors, .. } => {
            assert!(
                errors
                    .iter()
                    .any(|e| e.message.contains("maximum total includes")),
                "expected maximum total includes error, got: {:?}",
                errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
        other => panic!("expected Validation error for diamond DAG, got {other:?}"),
    }

    // 2. Oversized root file (> MAX_CONFIG_FILE_BYTES) is rejected before reading.
    let big_root = dir.join("oversized.kdl");
    let big_file = std::fs::File::create(&big_root).unwrap();
    big_file
        .set_len(leaf_config::MAX_CONFIG_FILE_BYTES + 1)
        .unwrap();
    drop(big_file);
    let big_err = load_from_path(&big_root).unwrap_err();
    assert!(
        big_err.to_string().contains("exceeds maximum size"),
        "expected oversized root file error, got: {big_err}"
    );

    // 3. Oversized included file is rejected before reading.
    let inc_big_root = dir.join("inc-oversized.kdl");
    std::fs::write(&inc_big_root, r#"include "oversized.kdl""#).unwrap();
    let inc_big_err = load_from_path(&inc_big_root).unwrap_err();
    match inc_big_err {
        ConfigError::Validation { errors, .. } => {
            assert!(
                errors
                    .iter()
                    .any(|e| e.message.contains("exceeds maximum size")),
                "expected oversized include error, got: {:?}",
                errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
        other => panic!("expected Validation error for oversized include, got {other:?}"),
    }

    // 4. Directory (non-regular file) is rejected for both root and include.
    let sub_dir = dir.join("not-a-file");
    std::fs::create_dir(&sub_dir).unwrap();
    let dir_root_err = load_from_path(&sub_dir).unwrap_err();
    assert!(
        dir_root_err.to_string().contains("not a regular file"),
        "expected non-regular file error for root dir, got: {dir_root_err}"
    );
    let inc_dir_root = dir.join("inc-dir.kdl");
    std::fs::write(&inc_dir_root, r#"include "not-a-file""#).unwrap();
    let inc_dir_err = load_from_path(&inc_dir_root).unwrap_err();
    match inc_dir_err {
        ConfigError::Validation { errors, .. } => {
            assert!(
                errors
                    .iter()
                    .any(|e| e.message.contains("not a regular file")),
                "expected non-regular file error for include dir, got: {:?}",
                errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
        other => panic!("expected Validation error for directory include, got {other:?}"),
    }

    // 5. Relative `include` in in-memory `parse_and_validate` (base_dir == None) is rejected.
    let rel_errs = expect_validation_errors(r#"include "relative.kdl""#);
    assert!(
        rel_errs
            .iter()
            .any(|m| m.contains("relative `include` path")),
        "expected relative include rejection in parse_and_validate, got {rel_errs:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_whitespace_only_workspace_output_and_parameterless_block_args() {
    // Whitespace-only workspace output.
    let ws_errs = expect_validation_errors(
        r#"
        workspace "1" output="   "
        workspace "2" output=""
        "#,
    );
    assert_eq!(
        ws_errs
            .iter()
            .filter(|m| m.contains("output name cannot be empty"))
            .count(),
        2,
        "expected 2 empty workspace output errors, got {ws_errs:?}"
    );

    // Unexpected arguments on parameterless block headers.
    let block_cases = [
        r#"general "unexpected" { inner-gap 4 }"#,
        r#"theme extra=#true { border-width 2 }"#,
        r#"cursor "unexpected" { size 24 }"#,
        r#"input "unexpected" { keyboard { numlock #true } }"#,
        r#"input { keyboard "unexpected" { numlock #true } }"#,
        r#"input { touchpad "unexpected" { tap #true } }"#,
        r#"input { pointer "unexpected" { left-handed #false } }"#,
        r#"input { trackpoint "unexpected" { left-handed #false } }"#,
        r#"input { tablet "unexpected" { output "DP-1" } }"#,
        r#"input { device "unexpected" { match name="mouse"; left-handed #true } }"#,
        r#"switches "unexpected" { lid-close { exit } }"#,
        r#"switches { lid-close "unexpected" { exit } }"#,
        r#"switches { lid-open "unexpected" { exit } }"#,
        r#"gestures "unexpected" { swipe-threshold 100 }"#,
        r#"window-rule "unexpected" { match app-id="foot"; floating #true }"#,
        r#"xwayland "unexpected" { scale "auto" }"#,
        r#"binds "unexpected" { Mod4+q { exit } }"#,
    ];
    for kdl in block_cases {
        let errs = expect_validation_errors(kdl);
        assert!(
            errs.iter().any(|m| m.contains("does not accept arguments")),
            "expected 'does not accept arguments' for `{kdl}`, got {errs:?}"
        );
    }
}

#[test]
fn parses_focus_urgent_move_workspace_to_output_and_expanded_window_rules() {
    use leaf_core::{InhibitIdleRule, MonitorTarget, Rect, WindowBorder};

    let kdl = r#"
        binds {
            Mod4+u { focus-urgent }
            Mod4+Shift+h { move-workspace-to-output "west" }
            Mod4+Shift+n { move-workspace-to-output "next" }
            Mod4+Shift+d { move-workspace-to-output name="DP-2" }
        }
        window-rule {
            match app-id="^mpv$"
            floating #true
            floating-rect x=100 y=50 width=800 height=600
            border "none"
            inhibit-idle "visible"
        }
        window-rule {
            match app-id="^firefox$"
            border "pixel" 4
            inhibit-idle "fullscreen"
        }
        window-rule {
            match app-id="^zoom$"
            border 0
            inhibit-idle #true
        }
        window-rule {
            match app-id="^notes$"
            inhibit-idle #false
        }
        window-rule {
            match app-id="^vm$"
            inhibit-idle "open"
        }
        window-rule {
            match app-id="^term$"
            inhibit-idle "focus"
        }
    "#;

    let cfg = parse_and_validate("test.kdl", kdl).expect("valid Phase 9 Batch 1 config");
    let default_binds = &cfg.modes["default"].binds;
    assert_eq!(default_binds.len(), 4);
    assert_eq!(
        default_binds[0].action,
        ShellAction::Core(CoreAction::FocusUrgent)
    );
    assert_eq!(
        default_binds[1].action,
        ShellAction::Core(CoreAction::MoveWorkspaceToOutput {
            target: MonitorTarget::Direction(Direction::West),
        })
    );
    assert_eq!(
        default_binds[2].action,
        ShellAction::Core(CoreAction::MoveWorkspaceToOutput {
            target: MonitorTarget::Next,
        })
    );
    assert_eq!(
        default_binds[3].action,
        ShellAction::Core(CoreAction::MoveWorkspaceToOutput {
            target: MonitorTarget::Name("DP-2".into()),
        })
    );

    assert_eq!(cfg.window_rules.len(), 6);
    assert_eq!(
        cfg.window_rules[0].action.floating_rect,
        Some(Rect::new(100, 50, 800, 600))
    );
    assert_eq!(cfg.window_rules[0].action.border, Some(WindowBorder::None));
    assert_eq!(
        cfg.window_rules[0].action.inhibit_idle,
        Some(InhibitIdleRule::Visible)
    );
    assert_eq!(
        cfg.window_rules[1].action.border,
        Some(WindowBorder::Pixel(4))
    );
    assert_eq!(
        cfg.window_rules[1].action.inhibit_idle,
        Some(InhibitIdleRule::Fullscreen)
    );
    assert_eq!(
        cfg.window_rules[2].action.border,
        Some(WindowBorder::Pixel(0))
    );
    assert_eq!(
        cfg.window_rules[2].action.inhibit_idle,
        Some(InhibitIdleRule::Visible)
    );
    assert_eq!(
        cfg.window_rules[3].action.inhibit_idle,
        Some(InhibitIdleRule::None)
    );
    assert_eq!(
        cfg.window_rules[4].action.inhibit_idle,
        Some(InhibitIdleRule::Open)
    );
    assert_eq!(
        cfg.window_rules[5].action.inhibit_idle,
        Some(InhibitIdleRule::Focus)
    );
}

#[test]
fn rejects_invalid_floating_rect_border_and_inhibit_idle_rules() {
    let errs_rect = expect_validation_errors(
        r#"
        window-rule {
            match app-id="foo"
            floating-rect x=0 y=0 width=0 height=100
        }
        "#,
    );
    assert!(
        errs_rect.iter().any(|m| m.contains("floating-rect")),
        "expected floating-rect error, got {errs_rect:?}"
    );

    let errs_border = expect_validation_errors(
        r#"
        window-rule {
            match app-id="foo"
            border "pixel" -2
        }
        "#,
    );
    assert!(
        errs_border.iter().any(|m| m.contains("border width")),
        "expected negative border error, got {errs_border:?}"
    );

    let errs_idle = expect_validation_errors(
        r#"
        window-rule {
            match app-id="foo"
            inhibit-idle "always"
        }
        "#,
    );
    assert!(
        errs_idle.iter().any(|m| m.contains("inhibit-idle")),
        "expected inhibit-idle error, got {errs_idle:?}"
    );
}

#[test]
fn parses_cursor_auto_hide_and_warp_cursor_options() {
    let default_cfg = parse_and_validate("<test>", "").expect("empty config should parse");
    assert!(!default_cfg.cursor.hide_when_typing);
    assert_eq!(default_cfg.cursor.hide_after_inactive_ms, None);
    assert_eq!(default_cfg.general.warp_cursor, WarpCursorMode::None);

    let cfg = parse_and_validate(
        "<test>",
        r#"
        general {
            warp-cursor "window"
        }
        cursor {
            hide-when-typing #true
            hide-after-inactive-ms 2500
        }
        "#,
    )
    .expect("cursor auto-hide and warp-cursor should parse");
    assert_eq!(cfg.general.warp_cursor, WarpCursorMode::Window);
    assert!(cfg.cursor.hide_when_typing);
    assert_eq!(cfg.cursor.hide_after_inactive_ms, Some(2500));

    let cfg_monitor_zero = parse_and_validate(
        "<test>",
        r#"
        general {
            warp-cursor "monitor"
        }
        cursor {
            hide-when-typing #false
            hide-after-inactive-ms 0
        }
        "#,
    )
    .expect("warp-cursor monitor and hide-after-inactive-ms 0 should parse");
    assert_eq!(
        cfg_monitor_zero.general.warp_cursor,
        WarpCursorMode::Monitor
    );
    assert!(!cfg_monitor_zero.cursor.hide_when_typing);
    assert_eq!(cfg_monitor_zero.cursor.hide_after_inactive_ms, None);
}

#[test]
fn rejects_invalid_cursor_auto_hide_and_warp_cursor_options() {
    let errs_neg = expect_validation_errors(
        r#"
        cursor {
            hide-after-inactive-ms -10
        }
        "#,
    );
    assert!(
        errs_neg
            .iter()
            .any(|m| m.contains("hide-after-inactive-ms")),
        "expected negative hide-after-inactive-ms error, got {errs_neg:?}"
    );

    let errs_warp = expect_validation_errors(
        r#"
        general {
            warp-cursor "center"
        }
        "#,
    );
    assert!(
        errs_warp.iter().any(|m| m.contains("warp-cursor")),
        "expected invalid warp-cursor error, got {errs_warp:?}"
    );

    // Programmatic standalone validation must reject `Some(0)`.
    let mut cfg = Config::default();
    cfg.cursor.hide_after_inactive_ms = Some(0);
    let errors = validate_config_standalone(&cfg)
        .expect_err("standalone validation must reject hide_after_inactive_ms = Some(0)");
    assert!(
        errors.iter().any(|e| e.contains("hide-after-inactive-ms")),
        "expected standalone validation error for Some(0), got {errors:?}"
    );
}

#[test]
fn parses_environment_spawn_on_reload_xwayland_enabled_and_keybind_flags() {
    let cfg = parse_and_validate(
        "<test>",
        r#"
        environment {
            QT_QPA_PLATFORM "wayland"
            MOZ_ENABLE_WAYLAND "1"
            DISPLAY #null
        }
        xwayland {
            enabled #false
            scale "auto"
        }
        spawn-on-reload "waybar" "--reload"
        spawn-on-reload "makoctl" "reload"
        binds {
            XF86AudioRaiseVolume allow-when-locked=#true allow-when-inhibited=#true repeat=#true {
                spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%+"
            }
            Mod4+h repeat=#true { focus "west" }
            Mod4+q { close-window }
        }
        "#,
    )
    .expect("Batch 3 config directives should parse cleanly");

    assert_eq!(
        cfg.environment.get("QT_QPA_PLATFORM"),
        Some(&Some("wayland".to_string()))
    );
    assert_eq!(
        cfg.environment.get("MOZ_ENABLE_WAYLAND"),
        Some(&Some("1".to_string()))
    );
    assert_eq!(cfg.environment.get("DISPLAY"), Some(&None));
    assert!(!cfg.xwayland.enabled);
    assert_eq!(
        cfg.spawn_on_reload,
        vec![
            vec!["waybar".to_string(), "--reload".to_string()],
            vec!["makoctl".to_string(), "reload".to_string()],
        ]
    );

    let binds = &cfg.modes.get("default").unwrap().binds;
    assert_eq!(binds.len(), 3);
    assert!(binds[0].allow_when_locked);
    assert!(binds[0].allow_when_inhibited);
    assert!(binds[0].repeat);

    assert!(!binds[1].allow_when_locked);
    assert!(!binds[1].allow_when_inhibited);
    assert!(binds[1].repeat);

    assert!(!binds[2].allow_when_locked);
    assert!(!binds[2].allow_when_inhibited);
    assert!(!binds[2].repeat);

    // Default xwayland.enabled is true.
    assert!(Config::default().xwayland.enabled);
}

#[test]
fn merges_environment_spawn_on_reload_and_xwayland_enabled_across_includes() {
    let dir = temp_config_dir("p9_batch3_includes");
    let child_path = dir.join("override.kdl");
    let root_path = dir.join("config.kdl");

    std::fs::write(
        &child_path,
        r#"
        environment {
            FOO "from-child"
            BAR #null
            BAZ "only-child"
        }
        spawn-on-reload "echo" "second"
        xwayland {
            enabled #false
        }
        "#,
    )
    .unwrap();

    std::fs::write(
        &root_path,
        r#"
        environment {
            FOO "from-root"
            BAR "was-set"
        }
        spawn-on-reload "echo" "first"
        xwayland {
            enabled #true
        }
        include "override.kdl"
        "#,
    )
    .unwrap();

    let cfg = load_from_path(&root_path).expect("included Batch 3 config should merge cleanly");
    assert_eq!(
        cfg.environment.get("FOO"),
        Some(&Some("from-child".to_string()))
    );
    assert_eq!(cfg.environment.get("BAR"), Some(&None));
    assert_eq!(
        cfg.environment.get("BAZ"),
        Some(&Some("only-child".to_string()))
    );
    assert_eq!(
        cfg.spawn_on_reload,
        vec![
            vec!["echo".to_string(), "first".to_string()],
            vec!["echo".to_string(), "second".to_string()],
        ]
    );
    assert!(!cfg.xwayland.enabled);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_invalid_environment_spawn_on_reload_and_keybind_properties() {
    let env_errs = expect_validation_errors(
        r#"
        environment {
            "BAD=KEY" "val"
            "" "empty-key"
            NUM_VAL 42
        }
        "#,
    );
    assert!(
        env_errs.iter().any(|m| m.contains("BAD=KEY")),
        "expected invalid env key with '=' error, got {env_errs:?}"
    );
    assert!(
        env_errs
            .iter()
            .any(|m| m.contains("invalid environment variable name ''")),
        "expected empty env key error, got {env_errs:?}"
    );
    assert!(
        env_errs.iter().any(|m| m.contains("string or #null")),
        "expected non-string/non-null env value error, got {env_errs:?}"
    );

    let reload_errs = expect_validation_errors(
        r#"
        spawn-on-reload
        spawn-on-reload "   "
        "#,
    );
    assert_eq!(
        reload_errs
            .iter()
            .filter(|m| m.contains("spawn-on-reload"))
            .count(),
        2,
        "expected 2 spawn-on-reload errors, got {reload_errs:?}"
    );

    let bind_errs = expect_validation_errors(
        r#"
        binds {
            Mod4+a repeat="yes" { close-window }
            Mod4+b allow-when-inhibited=1 { close-window }
            Mod4+c bogus=#true { close-window }
        }
        "#,
    );
    assert!(
        bind_errs.iter().any(|m| m.contains("expected boolean")),
        "expected boolean property error, got {bind_errs:?}"
    );
    assert!(
        bind_errs
            .iter()
            .any(|m| m.contains("unknown property 'bogus'")),
        "expected unknown keybind property error, got {bind_errs:?}"
    );

    // Programmatic standalone validation catches NUL bytes in environment keys and values.
    let mut cfg = Config::default();
    cfg.environment
        .insert("BAD\0KEY".to_string(), Some("ok".to_string()));
    cfg.environment
        .insert("GOOD_KEY".to_string(), Some("bad\0val".to_string()));
    let standalone_errs = validate_config_standalone(&cfg).unwrap_err();
    assert!(
        standalone_errs
            .iter()
            .any(|m| m.contains("invalid environment variable name")),
        "expected NUL key error, got {standalone_errs:?}"
    );
    assert!(
        standalone_errs.iter().any(|m| m.contains("NUL")),
        "expected NUL value error, got {standalone_errs:?}"
    );
}

#[test]
fn parse_touch_output_map_to_output_and_scroll_button_lock() {
    let kdl = r#"
        input {
            touchpad {
                scroll-method "on-button-down"
                scroll-button 274
                scroll-button-lock #true
            }
            pointer {
                scroll-method "on-button-down"
                scroll-button-lock #false
            }
            trackpoint {
                scroll-method "on-button-down"
                scroll-button 274
                scroll-button-lock #true
            }
            touch {
                output "eDP-1"
            }
            device {
                match name="Logitech.*MX.*" type="pointer"
                scroll-button-lock #true
            }
            device {
                match name="ELAN.*Touchscreen" type="touch"
                map-to-output "DP-2"
            }
        }
    "#;

    let cfg = parse_and_validate("touch-and-scroll-lock.kdl", kdl).expect("valid config");
    assert_eq!(cfg.input.touch.output.as_deref(), Some("eDP-1"));
    assert_eq!(cfg.input.touchpad.scroll_button_lock, Some(true));
    assert_eq!(cfg.input.pointer.scroll_button_lock, Some(false));
    assert_eq!(cfg.input.trackpoint.scroll_button_lock, Some(true));

    // Type-level resolution + per-device override precedence.
    let tp = cfg
        .input
        .resolve_device("SYNA32B7 Touchpad", InputDeviceType::Touchpad);
    assert_eq!(tp.scroll_button_lock, Some(true));

    let generic_ptr = cfg
        .input
        .resolve_device("Generic USB Mouse", InputDeviceType::Pointer);
    assert_eq!(generic_ptr.scroll_button_lock, Some(false));

    let mx_ptr = cfg
        .input
        .resolve_device("Logitech MX Master 3S", InputDeviceType::Pointer);
    assert_eq!(mx_ptr.scroll_button_lock, Some(true));

    let trk = cfg
        .input
        .resolve_device("TPPS/2 Elan TrackPoint", InputDeviceType::Trackpoint);
    assert_eq!(trk.scroll_button_lock, Some(true));

    // Touch device inherits `input.touch.output`, overridden by matching `type="touch"` device rule.
    let generic_touch = cfg
        .input
        .resolve_device("Wacom HID Touch", InputDeviceType::Touch);
    assert_eq!(generic_touch.map_to_output.as_deref(), Some("eDP-1"));

    let elan_touch = cfg
        .input
        .resolve_device("ELAN9008:00 Touchscreen", InputDeviceType::Touch);
    assert_eq!(elan_touch.map_to_output.as_deref(), Some("DP-2"));

    // A pointer with "ELAN" in its name must not match the `type="touch"` rule.
    let elan_ptr = cfg
        .input
        .resolve_device("ELAN9008:00 Touchscreen", InputDeviceType::Pointer);
    assert_eq!(elan_ptr.map_to_output, None);
}

#[test]
fn include_merges_touch_output_and_scroll_button_lock() {
    let dir =
        std::env::temp_dir().join(format!("leaf-config-touch-include-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let base_path = dir.join("base.kdl");
    let override_path = dir.join("override.kdl");

    std::fs::write(
        &override_path,
        r#"
        input {
            touch {
                output "HDMI-A-1"
            }
            trackpoint {
                scroll-button-lock #true
            }
            device {
                match name="ELAN.*" type="touch"
                map-to-output "DP-1"
            }
        }
        "#,
    )
    .expect("write override.kdl");

    std::fs::write(
        &base_path,
        r#"
        input {
            touch {
                output "eDP-1"
            }
            trackpoint {
                scroll-button-lock #false
            }
        }
        include "override.kdl"
        "#,
    )
    .expect("write base.kdl");

    let cfg = load_from_path(&base_path).expect("merged config should validate");
    assert_eq!(cfg.input.touch.output.as_deref(), Some("HDMI-A-1"));
    assert_eq!(cfg.input.trackpoint.scroll_button_lock, Some(true));
    assert_eq!(
        cfg.input
            .resolve_device("ELAN Touchscreen", InputDeviceType::Touch)
            .map_to_output
            .as_deref(),
        Some("DP-1")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_invalid_touch_output_map_to_output_and_scroll_button_lock() {
    let errs = expect_validation_errors(
        r#"
        input {
            touch {
                output "   "
                unknown-opt #true
            }
            touchpad {
                scroll-button-lock "yes"
            }
            pointer {
                scroll-button-lock 1
            }
            device {
                match name="ELAN.*" type="touch"
                map-to-output ""
                scroll-button-lock "nope"
            }
        }
        "#,
    );
    assert!(
        errs.iter()
            .any(|m| m.contains("input.touch output name cannot be empty")),
        "expected empty input.touch.output error, got {errs:?}"
    );
    assert!(
        errs.iter()
            .any(|m| m.contains("unknown option 'unknown-opt' in `input.touch`")),
        "expected unknown option error in input.touch, got {errs:?}"
    );
    assert!(
        errs.iter()
            .any(|m| m.contains("input.device map-to-output name cannot be empty")),
        "expected empty map-to-output error, got {errs:?}"
    );
    assert!(
        errs.iter()
            .filter(|m| m.contains("expected boolean"))
            .count()
            >= 3,
        "expected boolean errors for scroll-button-lock, got {errs:?}"
    );
}

#[test]
fn parses_hud_general_theme_rules_and_keybinds() {
    let kdl = r##"
        general {
            hud-show-on-add #false
        }
        theme {
            hud-border "#112233"
            hud-focused-border "#445566AA"
        }
        window-rule {
            match title="^Picture-in-Picture$"
            hud #true
        }
        window-rule {
            match app-id="^notes$"
            hud #false
        }
        window-rule {
            match app-id="^dropdown$"
            ring #true
            hud #false
        }
        mode "layout" {
            p { hud-toggle-window }
            backslash { hud-toggle }
        }
    "##;

    let cfg = parse_and_validate("hud.kdl", kdl).expect("valid HUD config should parse");
    assert!(!cfg.general.hud_show_on_add);
    assert!(!cfg.to_core_config().hud_show_on_add);
    assert_eq!(
        cfg.theme.hud_border,
        Color::from_rgba(0x11, 0x22, 0x33, 0xFF)
    );
    assert_eq!(
        cfg.theme.hud_focused_border,
        Color::from_rgba(0x44, 0x55, 0x66, 0xAA)
    );
    assert_eq!(cfg.window_rules.len(), 3);
    assert_eq!(cfg.window_rules[0].action.hud, Some(true));
    assert_eq!(cfg.window_rules[1].action.hud, Some(false));
    assert_eq!(cfg.window_rules[2].action.ring, Some(true));
    assert_eq!(cfg.window_rules[2].action.hud, Some(false));

    let layout = &cfg.modes["layout"];
    assert!(layout.binds.iter().any(|b| {
        b.chord.key == "p"
            && b.chord.modifiers.is_empty()
            && b.action == ShellAction::Core(CoreAction::HudToggleWindow { target: None })
    }));
    assert!(layout.binds.iter().any(|b| {
        b.chord.key == "backslash"
            && b.chord.modifiers.is_empty()
            && b.action == ShellAction::Core(CoreAction::HudToggle)
    }));

    // Verify default config & fallback config defaults.
    let defaults = Config::default();
    assert!(defaults.general.hud_show_on_add);
    assert!(defaults.to_core_config().hud_show_on_add);
    assert_eq!(
        defaults.theme.hud_border,
        Color::from_rgba(0x5E, 0x81, 0xAC, 0xFF)
    );
    assert_eq!(
        defaults.theme.hud_focused_border,
        Color::from_rgba(0xA3, 0xBE, 0x8C, 0xFF)
    );

    let fallback = Config::fallback_default();
    assert!(fallback.general.hud_show_on_add);
    assert!(fallback.modes["layout"].binds.iter().any(|b| {
        b.chord.key == "p"
            && b.chord.modifiers.is_empty()
            && b.action == ShellAction::Core(CoreAction::HudToggleWindow { target: None })
    }));
    assert!(fallback.modes["layout"].binds.iter().any(|b| {
        b.chord.key == "backslash"
            && b.chord.modifiers.is_empty()
            && b.action == ShellAction::Core(CoreAction::HudToggle)
    }));
}

#[test]
fn rejects_invalid_hud_colors_and_ring_hud_rule_conflict() {
    let errs = expect_validation_errors(
        r##"
        general {
            hud-show-on-add "yes"
        }
        theme {
            hud-border "not-a-color"
            hud-focused-border "#123"
        }
        window-rule {
            match app-id="^conflict$"
            ring #true
            hud #true
        }
        "##,
    );
    assert!(
        errs.iter().any(|m| m.contains("expected boolean")),
        "expected boolean error for hud-show-on-add, got {errs:?}"
    );
    assert!(
        errs.iter()
            .filter(|m| m.contains("invalid hex color"))
            .count()
            >= 2,
        "expected invalid hex color errors for hud-border and hud-focused-border, got {errs:?}"
    );
    assert!(
        errs.iter()
            .any(|m| m.contains("cannot set both `ring #true` and `hud #true`")),
        "expected ring+hud mutual exclusion error, got {errs:?}"
    );

    // Standalone validation also rejects conflicting programmatic rules.
    let mut cfg = Config::default();
    cfg.window_rules.push(leaf_core::WindowRule {
        matcher: leaf_core::RuleMatcher {
            app_id: Some("conflict".to_string()),
            ..Default::default()
        },
        action: leaf_core::RuleAction {
            ring: Some(true),
            hud: Some(true),
            ..Default::default()
        },
        one_shot: false,
    });
    let standalone_errs = validate_config_standalone(&cfg).unwrap_err();
    assert!(
        standalone_errs
            .iter()
            .any(|m| m.contains("cannot set both `ring #true` and `hud #true`")),
        "expected standalone ring+hud conflict error, got {standalone_errs:?}"
    );
}

#[test]
fn parses_output_device_and_resolves_specificity() {
    let kdl = r#"
        output-port "HDMI-A-1" {
            scale 1.0
            vrr "off"
        }
        output-device "generic-lg" {
            match make="GSM" model="LG TV SSCR2"
            mode "3840x2160@120"
            scale 1.0
            vrr "on-demand"
            allow-tearing #true
        }
        output-device "desk-oled" {
            match make="GSM" model="LG TV SSCR2" serial="0x01010101"
            mode "3840x2160@120"
            scale 1.25
            vrr "on"
        }
        output-device "left-dell" {
            match make="DEL" model="DELL U2723QE" port="DP-1"
            position x=0 y=0
            scale 2.0
        }
        output-device "right-dell" {
            match make="DEL" model="DELL U2723QE" port="DP-2"
            position x=1920 y=0
            scale 2.0
        }
        workspace "1" output="desk-oled"
    "#;

    let cfg = parse_and_validate("devices.kdl", kdl).expect("valid output-device config");
    assert_eq!(cfg.outputs.len(), 5);
    assert!(!cfg.outputs[0].is_device());
    assert_eq!(cfg.outputs[0].device_name(), None);
    assert!(cfg.outputs[1].is_device());
    assert_eq!(cfg.outputs[1].device_name(), Some("generic-lg"));
    assert_eq!(cfg.outputs[2].device_name(), Some("desk-oled"));

    // 1. Exact serial beats make+model and output-port.
    let resolved = leaf_config::resolve_output_config(
        &cfg.outputs,
        "HDMI-A-1",
        Some("GSM"),
        Some("LG TV SSCR2"),
        Some("0x01010101"),
        false,
    )
    .expect("should resolve desk-oled");
    assert_eq!(resolved.name, "desk-oled");
    assert_eq!(resolved.scale, Some(1.25));
    assert_eq!(resolved.vrr, VrrMode::On);

    // 2. Without matching serial, make+model beats output-port.
    let resolved = leaf_config::resolve_output_config(
        &cfg.outputs,
        "HDMI-A-1",
        Some("GSM"),
        Some("LG TV SSCR2"),
        Some("OTHER"),
        false,
    )
    .expect("should resolve generic-lg");
    assert_eq!(resolved.name, "generic-lg");
    assert_eq!(resolved.vrr, VrrMode::OnDemand);
    assert!(resolved.allow_tearing);

    // 3. Unmatched EDID falls back to output-port.
    let resolved = leaf_config::resolve_output_config(
        &cfg.outputs,
        "HDMI-A-1",
        Some("SAM"),
        Some("Odyssey"),
        None,
        false,
    )
    .expect("should fall back to HDMI-A-1 port");
    assert_eq!(resolved.name, "HDMI-A-1");
    assert!(!resolved.is_device());

    // 4. Identical serial-less monitors disambiguated by `port=`.
    let left = leaf_config::resolve_output_config(
        &cfg.outputs,
        "DP-1",
        Some("DEL"),
        Some("DELL U2723QE"),
        None,
        false,
    )
    .expect("should resolve left-dell");
    assert_eq!(left.name, "left-dell");
    let right = leaf_config::resolve_output_config(
        &cfg.outputs,
        "DP-2",
        Some("DEL"),
        Some("DELL U2723QE"),
        None,
        false,
    )
    .expect("should resolve right-dell");
    assert_eq!(right.name, "right-dell");
}

#[test]
fn rejects_invalid_output_device_and_name_collisions() {
    let bad_kdl = r#"
        output-port "DP-1" {
            scale 1.0
        }
        output-device "DP-1" {
            match make="DEL" model="U2723QE"
        }
        output-device "missing-match" {
            scale 1.5
        }
        output-device "empty-match" {
            match make="   "
        }
        output-device "dup-matcher-a" {
            match make="GSM" model="LG TV"
        }
        output-device "dup-matcher-b" {
            match make="GSM" model="LG TV"
        }
        output-device "bad-prop" {
            match vendor="GSM"
        }
        output "DP-2" {
            scale 1.0
        }
    "#;

    let errs = expect_validation_errors(bad_kdl);
    for needle in [
        "collides with an existing `output-port` block",
        "`output-device` 'missing-match' requires a `match` block",
        "`match` property `make` cannot be empty",
        "duplicate `output-device` match criteria on 'dup-matcher-b'",
        "unknown match criterion 'vendor'",
        "unknown top-level configuration block 'output'",
    ] {
        assert!(
            errs.iter().any(|m| m.contains(needle)),
            "expected error containing {needle:?}, got: {errs:?}"
        );
    }
}

#[test]
fn parses_general_skip_cursor_only_updates_during_vrr_and_defaults_false() {
    let default_cfg = Config::default();
    assert!(!default_cfg.general.skip_cursor_only_updates_during_vrr);

    let cfg = parse_and_validate(
        "skip-cursor-vrr.kdl",
        r#"
        general {
            skip-cursor-only-updates-during-vrr #true
        }
        "#,
    )
    .expect("valid skip-cursor-only-updates-during-vrr config");
    assert!(cfg.general.skip_cursor_only_updates_during_vrr);

    let errs = expect_validation_errors(
        r#"
        general {
            skip-cursor-only-updates-during-vrr "yes"
        }
        "#,
    );
    assert!(
        errs.iter().any(|m| m.contains("expected boolean")),
        "expected boolean error for skip-cursor-only-updates-during-vrr, got {errs:?}"
    );
}

#[test]
fn parses_and_resolves_send_events_mode_and_calibration_matrix() {
    let cfg = parse_and_validate(
        "send-events-calib.kdl",
        r#"
        input {
            touchpad {
                off #false
                disabled-on-external-mouse #true
                calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0
            }
            pointer {
                off #true
                calibration-matrix 0.5 0.0 0.25 0.0 0.5 0.25
            }
            trackpoint {
                off #false
                calibration-matrix 1.0 0.0 0.0 0.0 -1.0 1.0
            }
            touch {
                off #true
                output "eDP-1"
                calibration-matrix 0.0 -1.0 1.0 1.0 0.0 0.0
            }
            tablet {
                off #false
                output "DP-1"
                calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0
            }
            device {
                match name="Synaptics.*" type="touchpad"
                off #true
                disabled-on-external-mouse #false
                calibration-matrix -1.0 0.0 1.0 0.0 -1.0 1.0
            }
            device {
                match name="Wacom.*" type="tablet"
                off #true
                calibration-matrix 0.0 1.0 0.0 -1.0 0.0 1.0
            }
        }
        "#,
    )
    .expect("valid send-events and calibration-matrix config");

    assert!(!cfg.input.touchpad.off);
    assert!(cfg.input.touchpad.disabled_on_external_mouse);
    assert_eq!(
        cfg.input.touchpad.calibration_matrix,
        Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    );
    assert!(cfg.input.pointer.off);
    assert_eq!(
        cfg.input.pointer.calibration_matrix,
        Some([0.5, 0.0, 0.25, 0.0, 0.5, 0.25])
    );
    assert!(!cfg.input.trackpoint.off);
    assert_eq!(
        cfg.input.trackpoint.calibration_matrix,
        Some([1.0, 0.0, 0.0, 0.0, -1.0, 1.0])
    );
    assert!(cfg.input.touch.off);
    assert_eq!(
        cfg.input.touch.calibration_matrix,
        Some([0.0, -1.0, 1.0, 1.0, 0.0, 0.0])
    );
    assert!(!cfg.input.tablet.off);
    assert_eq!(
        cfg.input.tablet.calibration_matrix,
        Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    );

    // Type-level resolution.
    let tp_default = cfg
        .input
        .resolve_device("ELAN Touchpad", InputDeviceType::Touchpad);
    assert!(!tp_default.off);
    assert!(tp_default.disabled_on_external_mouse);
    assert_eq!(
        tp_default.calibration_matrix,
        Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    );

    // Device override takes precedence over type-level settings.
    let tp_override = cfg
        .input
        .resolve_device("Synaptics TM3276", InputDeviceType::Touchpad);
    assert!(tp_override.off);
    assert!(!tp_override.disabled_on_external_mouse);
    assert_eq!(
        tp_override.calibration_matrix,
        Some([-1.0, 0.0, 1.0, 0.0, -1.0, 1.0])
    );

    let touch_eff = cfg
        .input
        .resolve_device("ELAN Touchscreen", InputDeviceType::Touch);
    assert!(touch_eff.off);
    assert_eq!(touch_eff.map_to_output.as_deref(), Some("eDP-1"));
    assert_eq!(
        touch_eff.calibration_matrix,
        Some([0.0, -1.0, 1.0, 1.0, 0.0, 0.0])
    );

    let tablet_default = cfg
        .input
        .resolve_device("Huion Pen", InputDeviceType::Tablet);
    assert!(!tablet_default.off);
    assert_eq!(tablet_default.map_to_output.as_deref(), Some("DP-1"));
    assert_eq!(
        tablet_default.calibration_matrix,
        Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    );

    let tablet_override = cfg
        .input
        .resolve_device("Wacom Intuos Pro", InputDeviceType::Tablet);
    assert!(tablet_override.off);
    assert_eq!(
        tablet_override.calibration_matrix,
        Some([0.0, 1.0, 0.0, -1.0, 0.0, 1.0])
    );
}

#[test]
fn rejects_invalid_calibration_matrix_length_and_non_finite_entries() {
    let errs_short = expect_validation_errors(
        r#"
        input {
            touch {
                calibration-matrix 1.0 0.0 0.0 0.0 1.0
            }
        }
        "#,
    );
    assert!(
        errs_short
            .iter()
            .any(|m| m.contains("expects exactly 6 numeric arguments (got 5)")),
        "expected 6-element length error, got: {errs_short:?}"
    );

    let errs_long = expect_validation_errors(
        r#"
        input {
            tablet {
                calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0 1.0
            }
        }
        "#,
    );
    assert!(
        errs_long
            .iter()
            .any(|m| m.contains("expects exactly 6 numeric arguments (got 7)")),
        "expected 6-element length error, got: {errs_long:?}"
    );

    // Overflowing f32 (1e40 -> inf) must be rejected as non-finite during parsing.
    let errs_inf = expect_validation_errors(
        r#"
        input {
            touchpad {
                calibration-matrix 1.0 0.0 1e40 0.0 1.0 0.0
            }
        }
        "#,
    );
    assert!(
        errs_inf.iter().any(|m| m.contains("must be finite")),
        "expected non-finite error for f32 overflow, got: {errs_inf:?}"
    );

    // Programmatic standalone validation must also reject NaN / Inf matrices.
    let mut cfg = Config::default();
    cfg.input.touch.calibration_matrix = Some([1.0, 0.0, f32::NAN, 0.0, 1.0, 0.0]);
    let standalone_errs = validate_config_standalone(&cfg).expect_err("NaN matrix must fail");
    assert!(
        standalone_errs.iter().any(|m| m.contains("must be finite")),
        "expected finite error from standalone validation, got: {standalone_errs:?}"
    );

    cfg.input.touch.calibration_matrix = Some([1.0, 0.0, 0.0, f32::NEG_INFINITY, 1.0, 0.0]);
    let inf_errs = validate_config_standalone(&cfg).expect_err("Inf matrix must fail");
    assert!(
        inf_errs.iter().any(|m| m.contains("must be finite")),
        "expected finite error for -inf, got: {inf_errs:?}"
    );
}

#[test]
fn parses_and_validates_window_rule_tag_matcher() {
    let kdl = r#"
        window-rule {
            match app-id="^org\\.example\\.App$" tag="^settings$"
            floating #true
        }
    "#;
    let cfg = parse_and_validate("test.kdl", kdl).expect("valid tag window-rule should parse");
    assert_eq!(cfg.window_rules.len(), 1);
    assert_eq!(
        cfg.window_rules[0].matcher.app_id.as_deref(),
        Some("^org\\.example\\.App$")
    );
    assert_eq!(
        cfg.window_rules[0].matcher.tag.as_deref(),
        Some("^settings$")
    );
    assert_eq!(cfg.window_rules[0].action.floating, Some(true));

    // Invalid regex in `match tag="..."` must fail validation with an accurate span.
    let invalid_kdl = r#"
        window-rule {
            match tag="[unclosed"
            floating #true
        }
    "#;
    let err = parse_and_validate("invalid_tag.kdl", invalid_kdl)
        .expect_err("invalid tag regex must fail");
    match err {
        ConfigError::Validation { errors, .. } => {
            assert_eq!(errors.len(), 1);
            assert!(
                errors[0]
                    .message
                    .contains("invalid regex in window-rule `tag`"),
                "unexpected message: {}",
                errors[0].message
            );
            let span = errors[0].span;
            let snippet = &invalid_kdl[span.offset()..span.offset() + span.len()];
            assert!(
                snippet.contains("tag="),
                "expected span to cover tag entry, got {snippet:?}"
            );
        }
        other => panic!("expected ConfigError::Validation, got {other:?}"),
    }
}

#[test]
fn parses_valid_output_virtual_and_enforces_strict_resolution_precedence() {
    let kdl = r#"
        output-port "DP-1" {
            mode "2560x1440@144"
            scale 1.0
        }
        output-device "desk-oled" {
            match make="GSM" model="LG TV" port="VIRTUAL-1"
            scale 1.25
        }
        output-virtual "VIRTUAL-1" {
            mode "1920x1080@60"
            position x=-1920 y=0
            scale 1.5
            transform "90"
            enabled #true
        }
        output-virtual "stream" {
            mode "2560x1440"
        }
    "#;

    let cfg = parse_and_validate("virtual.kdl", kdl).expect("valid output-virtual config");
    assert_eq!(cfg.outputs.len(), 4);

    let v1 = &cfg.outputs[2];
    assert!(v1.is_virtual());
    assert!(!v1.is_device());
    assert_eq!(v1.device_name(), None);
    assert_eq!(v1.name, "VIRTUAL-1");
    assert_eq!(
        v1.mode,
        Some(leaf_config::OutputMode {
            width: 1920,
            height: 1080,
            refresh_hz: Some(60.0),
        })
    );
    assert_eq!(v1.position, Some(Point::new(-1920, 0)));
    assert_eq!(v1.scale, Some(1.5));
    assert_eq!(v1.transform, OutputTransform::Rot90);
    assert!(v1.enabled);

    // Virtual output resolution matches ONLY `OutputTarget::Virtual` (ignores output-device/port).
    let resolved_v1 = leaf_config::resolve_output_config(
        &cfg.outputs,
        "VIRTUAL-1",
        Some("GSM"),
        Some("LG TV"),
        None,
        true,
    )
    .expect("should resolve VIRTUAL-1");
    assert!(resolved_v1.is_virtual());
    assert_eq!(resolved_v1.name, "VIRTUAL-1");

    // Virtual output never falls back to output-port even if name matches.
    assert!(
        leaf_config::resolve_output_config(&cfg.outputs, "DP-1", None, None, None, true).is_none()
    );
    assert!(leaf_config::resolve_virtual_output_config(&cfg.outputs, "DP-1").is_none());
    assert_eq!(
        leaf_config::resolve_virtual_output_config(&cfg.outputs, "stream").map(|c| c.name.as_str()),
        Some("stream")
    );

    // Physical output resolution never matches `OutputTarget::Virtual`.
    assert!(
        leaf_config::resolve_output_config(&cfg.outputs, "stream", None, None, None, false)
            .is_none()
    );
    // Physical output on port "VIRTUAL-1" with matching EDID resolves `output-device`, not `output-virtual`.
    let resolved_phys = leaf_config::resolve_output_config(
        &cfg.outputs,
        "VIRTUAL-1",
        Some("GSM"),
        Some("LG TV"),
        None,
        false,
    )
    .expect("physical output should resolve output-device");
    assert!(resolved_phys.is_device());
    assert_eq!(resolved_phys.name, "desk-oled");
}

#[test]
fn rejects_hardware_only_directives_on_output_virtual_regardless_of_value() {
    // Even default values like `vrr "off"` or `allow-tearing #false` must be rejected.
    let kdl = r#"
        output-virtual "VIRTUAL-1" {
            mode "1920x1080@60"
            vrr "off"
            allow-tearing #false
            allow-overlay-scanout #false
            mirror "DP-1"
        }
    "#;

    let err = parse_and_validate("virtual_hw.kdl", kdl)
        .expect_err("hardware-only directives on output-virtual must fail");
    match err {
        ConfigError::Validation { errors, .. } => {
            assert_eq!(errors.len(), 4, "expected 4 errors, got: {errors:#?}");
            let joined: String = errors
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            for opt in ["vrr", "allow-tearing", "allow-overlay-scanout", "mirror"] {
                assert!(
                    joined.contains(opt),
                    "expected error mentioning `{opt}`, got:\n{joined}"
                );
            }
        }
        other => panic!("expected ConfigError::Validation, got {other:?}"),
    }

    // Also verify programmatic `validate_config` catches hardware-only fields on virtual outputs.
    let mut cfg = Config::default();
    let mut out = leaf_config::OutputConfig::new_virtual("VIRTUAL-1".to_string());
    out.vrr = VrrMode::On;
    out.allow_tearing = true;
    out.allow_overlay_scanout = Some(false);
    out.mirror = Some("DP-1".to_string());
    cfg.outputs.push(out);
    let issues = leaf_config::validate_config(&cfg, &leaf_config::SpanTable::default());
    assert_eq!(issues.len(), 4);
}

#[test]
fn rejects_output_virtual_empty_names_and_cross_target_collisions() {
    // Empty and whitespace-only names.
    for bad in [r#"output-virtual "" { }"#, r#"output-virtual "   " { }"#] {
        let err = parse_and_validate("empty.kdl", bad).expect_err("empty name must fail");
        match err {
            ConfigError::Validation { errors, .. } => {
                assert!(
                    errors
                        .iter()
                        .any(|e| e.message.contains("output-virtual name cannot be empty")),
                    "unexpected errors: {errors:#?}"
                );
            }
            other => panic!("expected ConfigError::Validation, got {other:?}"),
        }
    }

    // Duplicate output-virtual.
    let dup_virtual = r#"
        output-virtual "VIRTUAL-1" { scale 1.0 }
        output-virtual "VIRTUAL-1" { scale 2.0 }
    "#;
    assert!(parse_and_validate("dup_virtual.kdl", dup_virtual).is_err());

    // Cross-target collisions: port vs virtual, device vs virtual, virtual vs port, virtual vs device.
    let collisions = [
        r#"
            output-port "SHARED" { scale 1.0 }
            output-virtual "SHARED" { scale 1.0 }
        "#,
        r#"
            output-device "SHARED" {
                match make="GSM"
            }
            output-virtual "SHARED" { scale 1.0 }
        "#,
        r#"
            output-virtual "SHARED" { scale 1.0 }
            output-port "SHARED" { scale 1.0 }
        "#,
        r#"
            output-virtual "SHARED" { scale 1.0 }
            output-device "SHARED" {
                match make="GSM"
            }
        "#,
    ];
    for (i, kdl) in collisions.iter().enumerate() {
        let err = parse_and_validate("collision.kdl", kdl)
            .expect_err(&format!("collision case {i} must fail"));
        match err {
            ConfigError::Validation { errors, .. } => {
                assert!(
                    errors.iter().any(|e| e.message.contains("collides with")),
                    "case {i}: expected collision error, got: {errors:#?}"
                );
            }
            other => panic!("case {i}: expected ConfigError::Validation, got {other:?}"),
        }
    }
}
