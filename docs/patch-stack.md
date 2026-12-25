# Patch stack — repos, branches, how they connect

Authoritative reference for the bevy + gpui-wgpu + r600 patch stack.

> **L3 retired 2026-07-15.** The RTX 5060 landed (Vulkan 1.4, driver
> 615.78.08) and the r600 sidecar is being removed per
> `docs/retire-r600.md`. Consumers drop their `[patch.crates-io]` r600
> stanzas and go stock crates.io bevy/wgpu/naga; the forks and consumer
> branches live on as frozen `*-disabled` archives. Everything below
> about r600 is historical reference.

The r600 work was a sidecar: it existed to run GPU work on this
machine's HD 5770 (TeraScale 2, Mesa r600, GL-only, no Vulkan) and
goes away now that the hardware has. Background:
`research/r600-bevy/index.md` (fork details, app-level workarounds,
upgrade procedure); `research/prime-agent/app/gpui.md` (gpui-bevy
integration decision).

## Target layering (decided 2026-10-21)

| Layer | Content | Form |
|---|---|---|
| L0 | gpui repackage: gpui-unofficial mirror closure + textured stack | git-pinned closure (`fluid-notion-labs/gpui-unofficial`), patchstack layers |
| L1 | gpui-kit retarget | `fluid-notion-labs/gpui-kit` git dep, same L0 rev |
| L2 | bevy + `gpui-bevy` integration crate | ✅ extracted 2026-10-21: the old `viewport/` crate is now `gpui-bevy/` (device adoption, `RenderCreation::Manual`, surface handoff, viewport element); depends on L0–L1 only |
| L3 | ~~r600 sidecar~~ **RETIRED** | ~~`[patch.crates.io]` stanzas (bevy-r600 / wgpu-r600), `R600_COMPAT`, app-level workarounds~~ — removed; archived in `*-disabled` branches |

Apps (pa-gpui, future consumers) depend on L0–L2 and never see L3.
When this machine gets a Vulkan-capable GPU, the sidecar is deleted and
apps go stock crates.io bevy + mirror gpui.

L0 version decided 2026-10-21: stay at 1.20.0-pre (validated, current).
The 1.24.1-pre forward-port of the textured stack is scheduled after
the L2 extraction (~30% strict rejects per patchstack). Bevy is a
separate axis — already at 0.20.0, latest release.

```mermaid
flowchart LR
    subgraph upstream["Upstream"]
        BEVY_UP["bevyengine/bevy<br/>release tags"]
        WGPU_UP["gfx-rs/wgpu<br/>release tags"]
        ZED_UP["zed-industries/zed<br/>gpui 1.20.0-pre"]
    end

    subgraph forks["fluid-notion-labs forks (GitHub) — frozen *-disabled archives"]
        direction TB
        BEVY_R600["bevy-r600<br/>· r600-0.19.1-disabled<br/>· r600-0.20.0-disabled"]
        WGPU_R600["wgpu-r600<br/>· r600-29.0.4-disabled<br/>· r600-30.0.1-disabled"]
    end

    subgraph vendor["explorations/vendor (local, untracked)"]
        GPUI["gpui-unofficial<br/>textured — wgpu 30.0.1"]
        GPUIKIT["gpui-kit<br/>textured — retargeted path deps"]
    end

    subgraph consumers["Consumers (apps)"]
        SPIKE["gpui-bevy-convention<br/>bevy 0.20 / wgpu 30"]
        MBED["mbed<br/>bevy 0.19 / wgpu 29"]
        BILLIARDS["billiards<br/>bevy 0.19 / wgpu 29"]
        SCENEMCP["scene-mcp<br/>bevy 0.19 / wgpu 29"]
        SEAVIEW["seaview<br/>bevy 0.19 / wgpu 29"]
        PAGPUI["pa-gpui<br/>gpui only, no bevy"]
    end

    BEVY_UP -- fork --> BEVY_R600
    WGPU_UP -- fork --> WGPU_R600
    ZED_UP -- reconstructed closure + texture stack --> GPUI

    SPIKE -- "stock crates.io bevy 0.20 / wgpu 30" --> BEVY_UP
    SPIKE -- path deps --> GPUI
    SPIKE -- path deps --> GPUIKIT

    MBED -- stock crates.io bevy --> BEVY_UP
    BILLIARDS -- stock crates.io bevy --> BEVY_UP
    SCENEMCP -- stock crates.io bevy --> BEVY_UP
    SEAVIEW -- stock crates.io bevy --> BEVY_UP

    PAGPUI -. "gpui-kit dependency; vendor retarget pending" .-> GPUIKIT
```

## Branch contents

| Fork | Branch | Base | Carries |
| --- | --- | --- | --- |
| bevy-r600 | `r600-0.19.1-disabled` | v0.19.1 | InstanceDisplayHandle threading (window→winit→render), PBR shadow-sampling fix, chunked pipeline compilation |
| bevy-r600 | `r600-0.20.0-disabled` | v0.20.0 | Same three, ported (shadow fix lives in 0.20's `.wesl` rename of the shader) |
| wgpu-r600 | `r600-29.0.4-disabled` | v29.0.4 | naga: no `GL_EXT_texture_shadow_lod`; GLES program-binary disk cache + diagnostics + timing logs + compute-skip |
| wgpu-r600 | `r600-30.0.1-disabled` | v30.0.1 | Same five, ported (0.20-era conflicts: `translate_shader` source-string shape + Passthrough branch, `PROGRAM_BINARY` bit moved past 0.20's NORM16 caps) |
| gpui-unofficial | `textured` | gpui 1.20.0-pre | Texture windows, `SurfaceSource::Texture`, GL gate fix, `with_constrained_limits`; wgpu pins now 30.0.1. The zed#textured delta (base 52b2927a1b, 10 patches incl. milestone 3 hosting, `measure_root`, infinite-canvas example, pure-GPU compositing) is patchstacked via `research/gpui-textured/patches.json`; our own deltas (GL gate, TextLayout split, surface element, GpuContextConfig, wgpu 30 bump) sit as plain commits on top |

## Rules

(Rules below are the historical r600 stack rules, kept for reference in
case a `-disabled` branch is ever unfrozen.)

- Patch the umbrella `bevy` crate plus every `bevy_*` crate an app
  depends on directly; they must all come from the fork (no mixing with
  registry copies — types don't unify).
- wgpu 30 split `naga-types` out of `naga`: both must be patched from
  the same fork or fork-naga and registry-wgpu-hal see incompatible
  copies.
- gpui + bevy share one wgpu device in this repo — their wgpu versions
  must match exactly (30.0.1 via gpui's exact pins; stock bevy 0.20.0
  resolves to the same wgpu).
- Upgrade procedure: branch `r600-<release>` off the new tag in each
  fork, cherry-pick the carried commits, fix conflicts, push, bump
  branch names in consumer patch blocks.
- **Patch-source gotcha (live, not historical):** gpui-kit inherits its
  gpui closure from a git rev, and `[patch.crates-io]` does not catch
  git-sourced deps — consumers must mirror the vendor paths under
  `[patch."https://github.com/fluid-notion-labs/gpui-unofficial"]` or a
  lockfile re-resolution flips the kit's gpui to the git checkout and
  two gpui copies land in the graph. See the spike's `Cargo.toml`.
