# R600 retirement plan

The r600 sidecar (L3) is scheduled to die when the RTX 5060 lands and
this machine moves to Vulkan (see `docs/patch-stack.md`). This doc is
the execution plan. Principle: **nothing is deleted before its
replacement is proven** — r600 work is preserved in `-disabled`
branches, main branches go stock.

## Branch convention

Every r600-carrying branch is retired by keeping it under a `-disabled`
name, making the retirement visible and reversible:

- Forks: `r600-0.19.1` → `r600-0.19.1-disabled`, `r600-0.20.0` →
  `r600-0.20.0-disabled`, `r600-29.0.4` → `r600-29.0.4-disabled`,
  `r600-30.0.1` → `r600-30.0.1-disabled` (fluid-notion-labs/bevy-r600
  and fluid-notion-labs/wgpu-r600 on GitHub).
- Consumers: r600 feature branches keep their name + `-disabled`
  (e.g. seaview `feat/amd-radeon-r600` → `feat/amd-radeon-r600-disabled`,
  mbed `feat/bevy-amd-radeon-r600` → same + `-disabled`,
  scene-mcp `macpro-5-1/r600` → `macpro-5-1/r600-disabled`).
- No new r600 work lands on `-disabled` branches; they are frozen
  archives. If r600 is ever needed again, unfreeze by renaming back.

## Per-repo checklist

Consumers (remove `[patch.crates-io]` r600 stanzas + naga/naga-types
pins, remove `R600_COMPAT` from env/scripts/docs, restore stock
crates.io bevy/wgpu/naga; drop app-level r600 workarounds that only
exist for GLES):

- [ ] gpui-bevy-convention — remove `bevy_r600`/`wgpu_r600` (and naga,
      naga-types) patch stanzas from `Cargo.toml`; remove
      `r600_compat` option + R600 detection from
      `gpui-bevy/src/lib.rs` (L2 must not carry L3); update
      `docs/patch-stack.md` to mark L3 retired.
      Done 2026-07-15. Also had to add
      `[patch."https://github.com/fluid-notion-labs/gpui-unofficial"]`
      mirroring the vendor paths: gpui-kit inherits gpui from a git rev
      and `[patch.crates-io]` doesn't catch git-sourced deps — without
      it, re-resolution put two gpui copies in the graph. `cargo check
      --all-targets` clean on stock bevy 0.20.1. Window-open on the
      5060 still unverified (see session notes).
- [ ] mbed — patch stanzas off `main` (its r600 branch becomes
      `feat/bevy-amd-radeon-r600-disabled`). Broadcast sent.
- [ ] billiards — patch stanzas off `main`/active branch. Broadcast sent.
- [ ] scene-mcp — patch stanzas off `main` (branch
      `macpro-5-1/r600` → `-disabled`). Broadcast sent.
- [x] seaview — **already stock**: `main` carries no r600 traces
      (verified: no stanzas, no R600_COMPAT, no code references).
      Retired 2026-07-14 by renaming the side branch to
      `feat/amd-radeon-r600-disabled` and deleting the old remote
      branch. Nothing else to do.
- [x] pa-gpui — nothing (gpui only, no bevy). gpui-unofficial's wgpu
      pins move from fork-matched 30.0.1 to registry 30.0.1
      automatically once no patch stanzas pin the fork.

Forks (rename branches, push, delete old names):

- [ ] bevy-r600 — `r600-0.19.1`, `r600-0.20.0` → `*-disabled`.
- [ ] wgpu-r600 — `r600-29.0.4`, `r600-30.0.1` → `*-disabled`.

Docs / memory:

- [ ] `docs/patch-stack.md` — flip L3 row to "retired", update the
      mermaid consumer edges (delete dashed r600 edges).
- [ ] `research/r600-bevy/index.md` — add a "retired" banner pointing
      at this plan and the `-disabled` branches.
- [ ] Context store — update
      `fluid-notion-labs/seaview/notes` (the feat/amd-radeon-r600
      never-merge note) and gpui-bevy-convention tags to reflect the
      retirement.

## Trigger & order

1. RTX 5060 installed and Vulkan confirmed working on the spike's
   stock bevy path (`cargo run` without stanzas, no R600_COMPAT).
2. Seaview first (already done — it was stock), then mbed, billiards,
   scene-mcp — each verified building + running stock before its
   `-disabled` rename is pushed.
3. Spike last (it hosts the L2 crate and the docs).
4. Fork renames after all consumers are off the stanzas.

## Rollback

If the GPU plan falls through: rename the `-disabled` branches back,
re-add the patch stanzas (they are small and versioned in git history
of each consumer's `-disabled` branch / this doc), rebuild. The forks
are untouched archives, so rollback is cheap.
