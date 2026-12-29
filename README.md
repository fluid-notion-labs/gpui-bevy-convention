# gpui-bevy-convention

One wgpu device, two renderers. gpui owns the window and event loop.
Bevy runs headless and adopts gpui's device through
`RenderCreation::Manual`. It renders its 3D camera into an offscreen
`Image`. The frame's texture view is shown through the textured fork's
`surface()` element (`SurfaceSource::Texture`). There is no CPU readback.

## Layout

- `gpui-bevy/`: the integration crate (headless bevy on gpui's wgpu
  device, exposed as a gpui element). Bevy version churn lands here.
- `src/main.rs`: app with an infinite canvas of cards (bevy viewport,
  git commit list, diff pane via libgit2).
- `examples/bare.rs`, `examples/graph3d.rs`: minimal viewport and a
  50-sphere instanced graph.
- `gpui-bevy/examples/transparent_cubes.rs`: 100-cube helix with an
  inspector panel.

Bevy is 3D only (`3d_bevy_render`, `default_app`, `multi_threaded`).

## Versions

| Component | Version | Source |
|---|---|---|
| gpui | gpui-unofficial, textured fork, rev `ab1ed4d` | `fluid-notion-labs/gpui-unofficial` |
| bevy | 0.20.1 | crates.io |
| wgpu | 30 | shared by gpui fork and bevy |
| gpui-kit | rev `2950f4e` | `fluid-notion-labs/gpui-kit` |

This repo follows the newest set where bevy and gpui share one wgpu.
Bump only when both agree. Upstream `zed-industries/gpui` v0.3.0 uses
wgpu 31, bevy 0.20.1 needs wgpu 30, and upstream has no texture surface,
so it is not adopted. The crate version follows this repo's own cleanup
releases until then.

## Run

```
cargo run --release                         # canvas app
cargo run --release --example graph3d
cargo run --release --example bare
cargo run --release -p gpui-bevy --example transparent_cubes
```

Needs a Vulkan GPU and a desktop session.
