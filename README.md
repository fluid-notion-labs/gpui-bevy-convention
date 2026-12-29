# gpui-bevy-convention

> **0.1 is stale (frozen spike).** It pins the `gpui-unofficial` fork at wgpu 30 with bevy 0.20.1 and is kept only for reference. The maintained convention is 0.2 (`release/0.2`). Do not build new work on this branch.

One wgpu device, two renderers: **gpui owns the window and event loop;
bevy runs headless**, adopting gpui's device via
`RenderCreation::Manual`, renders its camera into an offscreen `Image`,
and the frame's texture view is shown through the fork's `surface()`
element (`SurfaceSource::Texture`) — no CPU readback.

This repo is the **authoritative home of the bevy + gpui-wgpu + r600
patch stack**: branch pins, upgrade state, and how the forks, vendor
checkouts, and consumer apps connect.

It is also the **launchpad for new repos**: everything needed to start
a new app is known here — the layering (L0–L3), the working examples,
and the proven runtime configuration. New apps begin in this workspace,
inherit the stack by reference, and spin out when they earn their own
repo.

- Patch stack reference (diagram + branch table): [`docs/patch-stack.md`](docs/patch-stack.md)
- r600 fork details & app-level workarounds: `research/r600-bevy/index.md` (explorations)
- gpui-bevy integration decision: `research/prime-agent/app/gp.md` (explorations)

## Layout

- `gpui-bevy/` — the **L2 integration crate**: headless bevy on gpui's
  wgpu device, exposed as a gpui element. This is the reusable
  `gpui-bevy` crate the layering plan calls for; bevy-version churn
  lands here and nowhere else.
- `src/main.rs` — the app: infinite canvas of cards (bevy viewport
  card, git commit list, diff pane via libgit2).
- `gpui-bevy/examples/transparent_cubes.rs` — 100-cube helix demo with
  inspector panel.

## Status

bevy **0.20.0** / wgpu **30.0.1** / gpui-unofficial textured @ wgpu 30.
Fork branches: `bevy-r600@r600-0.20.0`, `wgpu-r600@r600-30.0.1`.
Compiles clean; not yet runtime-tested on the r600 machine.
