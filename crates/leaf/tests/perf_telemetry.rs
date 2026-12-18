//! Integration tests for `leaf` performance telemetry (`PerfMetrics` + `Query::Perf` IPC).

mod common;

use std::time::{Duration, Instant};

use common::{ipc_request, unique_temp_path};
use leaf::metrics::{PERF_WINDOW_CAPACITY, QueuedFrameSample};
use leaf::{HeadlessCompositor, SessionLockState};
use leaf_config::Config;
use leaf_ipc::{Query, Request, ResponseData};

#[test]
fn query_perf_ipc_returns_registered_outputs_and_recorded_metrics() {
    let mut comp = HeadlessCompositor::new(Config::default());
    let mid = comp.add_output("DP-1", (3840, 2160), 2.0, (0, 0));
    let socket_path = unique_temp_path("perf-ipc", "sock");
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");

    let t0 = Instant::now();
    let metrics = &mut comp.state_mut().perf_metrics;
    metrics.record_event_to_flush(Duration::from_micros(320));
    metrics.record_cursor_redraw(mid);
    metrics.record_frame_queued(
        mid,
        QueuedFrameSample {
            render_start: t0,
            queue_done: t0 + Duration::from_micros(400),
            scene_assembly: Duration::from_micros(75),
            render_frame: Duration::from_micros(210),
            queue_frame: Duration::from_micros(95),
            sync_wait: Duration::ZERO,
            primary_scanout: true,
            overlay_scanout: false,
            vrr_active: true,
            refresh_mhz: 144_000,
        },
    );
    metrics.record_client_commit(mid, t0 + Duration::from_millis(2));
    metrics.record_vblank(mid, t0 + Duration::from_millis(7));

    let resp = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Perf));
    assert!(resp.is_ok(), "Query::Perf failed: {resp:?}");
    let Some(ResponseData::Perf(perf)) = resp.data else {
        panic!("expected ResponseData::Perf, got {:?}", resp.data);
    };

    assert_eq!(perf.window_capacity as usize, PERF_WINDOW_CAPACITY);
    assert_eq!(perf.event_to_flush.samples, 1);
    assert_eq!(perf.event_to_flush.p50_us, 320);
    assert_eq!(perf.outputs.len(), 1);
    let out = &perf.outputs[0];
    assert_eq!(out.output_name, "DP-1");
    assert_eq!(out.frames_presented, 1);
    assert_eq!(out.primary_scanout_frames, 1);
    assert_eq!(out.cursor_only_flips, 1);
    assert_eq!(out.cursor_locked_out_commits, 1);
    assert!(out.vrr_active);
    assert_eq!(out.scene_assembly.p50_us, 75);
    assert_eq!(out.render_frame.p50_us, 210);
    assert_eq!(out.queue_frame.p50_us, 95);
    assert_eq!(out.render_to_vblank.samples, 1);

    let _ = std::fs::remove_file(&socket_path);
}

#[test]
fn query_perf_is_read_only_and_allowed_while_session_locked() {
    assert!(!Request::Query(Query::Perf).is_mutating());

    let mut comp = HeadlessCompositor::new(Config::default());
    comp.add_output("DP-1", (1920, 1080), 1.0, (0, 0));
    let socket_path = unique_temp_path("perf-locked", "sock");
    comp.start_ipc(socket_path.clone())
        .expect("start IPC server");

    comp.state_mut().session_lock = SessionLockState::LockedClientDied;
    let resp = ipc_request(&mut comp, &socket_path, &Request::Query(Query::Perf));
    assert!(
        resp.is_ok(),
        "read-only Query::Perf should be allowed while session-locked: {resp:?}"
    );
    assert!(matches!(resp.data, Some(ResponseData::Perf(_))));

    let _ = std::fs::remove_file(&socket_path);
}
