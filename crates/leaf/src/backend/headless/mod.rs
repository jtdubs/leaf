//! Headless Wayland compositor backends:
//! - [`run_headless`]: standalone `--backend headless` runtime with GPU-backed EGL/GBM render-node
//!   acceleration (automatic `llvmpipe` software fallback) and runtime virtual outputs.
//! - [`HeadlessCompositor`]: in-process test harness for automated `wayland-client` tests.

mod harness;
mod runner;

pub use harness::{DEFAULT_HEADLESS_GAMMA_SIZE, HeadlessCompositor};
pub use runner::run_headless;
