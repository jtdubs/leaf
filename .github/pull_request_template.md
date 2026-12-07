## Summary

<!-- Briefly describe what this PR changes and why. -->

## Verification

- [ ] `just presubmit` (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`) passes locally
- [ ] Pure crate boundaries preserved (`leaf-core`, `leaf-ipc`, `leaf-config`, `leafctl` have no Smithay/Wayland dependencies)
- [ ] Relevant documentation updated (`docs/*.md`, `README.md`, `CHANGELOG.md` if user-facing)
- [ ] If touching DRM/GBM/libinput bare-metal code, describe hardware smoke-testing performed below:

<!-- Optional: hardware smoke-test notes (GPU, driver, outputs, input devices). -->
