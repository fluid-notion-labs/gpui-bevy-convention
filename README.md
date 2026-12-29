# gpui-bevy-convention

One wgpu device, two renderers: **gpui owns the window and event loop;
bevy runs headless**, adopting gpui's device via `RenderCreation::Manual`,
renders its camera into an offscreen `Image`, and the frame's texture view
is painted through gpui's texture surface (`SurfaceSource::Texture`) — no
CPU readback.

The convention pins **branches of forks** of the upstream repos. A needed
change lives as a branch in that fork; there are no `[patch.crates-io]`
stanzas. This file is the version table per line.

## Version table

### trial `feat/next-wgpu31` (bevy main + gpui v0.3.0, shared wgpu 31)

| repo | fork | branch | rev |
|---|---|---|---|
| bevy | `bevyengine/bevy` (upstream) | `main` | `0c53517e488368e0b9c4ffa907e10a982e72d4dd` |
| gpui | `fluid-notion-labs/gpui-unofficial` | `feat/surface-texture-0.3` | (pinned at check; cut from upstream `v0.3.0` = `531fd5df`) |
| wgpu | crates.io (both renderers) | — | `31.0.1` |

Crate names on this line are upstream v0.3.0: `gpui`,
`gpui_renderer_wgpu`, `gpui_platform_linux` (gpui feature `wgpu`).

### `release/0.1` (current stable line)

bevy 0.20.x / wgpu 30 + gpui-unofficial textured fork. See that branch's
README for its pins.

## Follow-up fork branches (not started; NOT patches)

- `fluid-notion-labs/gpui-unofficial` `feat/texture-windows-0.3` —
  `TextureWindowOptions` / `Window::paint_texture_window` /
  `Window::measure_root` on v0.3.0, to bring the infinite-canvas app back.
- `fluid-notion-labs/gpui-kit` branch building on git gpui 0.3.0 — so
  `gpui-component` / kit assets unify with the git gpui dep (crates.io kit
  needs crates.io gpui and cannot unify without a patch).

## Layout

- `gpui-bevy/` — the L2 integration crate: headless bevy on gpui's wgpu
  device, exposed as a gpui element (`Viewport`). bevy-version churn lands
  here and nowhere else.
- `gpui-bevy/examples/transparent_cubes.rs` — cube-helix demo with an
  inspector panel; the trial's runnable target.

The texture-window canvas app (`src/main.rs`, `examples/bare.rs`) is set
aside on this trial branch: it needs gpui texture windows (see follow-up
above). `release/0.1` keeps it.

## Status

Trial compiles clean: `cargo check --all-targets` + clippy `-D warnings` green
(bevy main + gpui `feat/surface-texture-0.3` @ `6e8b226f`, wgpu 31.0.1).
Headless run deferred (windowed-only platform; no headless compositor). Notes:
`tmp/next-wgpu31.md`.
