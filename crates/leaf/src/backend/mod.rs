//! Compositor backends (headless test backend, nested `winit` backend, native `udev`/DRM TTY backend).

pub mod headless;
pub mod output_config;
pub mod udev;
pub mod winit;
