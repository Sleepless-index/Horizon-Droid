# Android sync with upstream nightly 2026-11-03

Upstream merged: `nightly-source/2026-11-03-f42ef42`. Base: `c9d474dd9116e84c243f8992d75c11314df56f06`.
Work branch: `merge/upstream-nightly-2026-11-03`. Nothing reaches `android` until the android-source check passes
and the result is tested on a device.

## Method
- Three-way merge per file against the base, hand-resolved where Android and upstream both changed the same code.
- Upstream's structure wins: the `horizon-client-lib` split, the pipeline cache, the opaque/cutout split passes,
  GPU culling, frame generation, generated mod API files.
- Android code is re-applied on top of upstream's version, never the reverse.

## Verified
- Host `cargo check -p horizon-android --no-default-features` passes.
- `horizon-client-render` lib tests: 1394 pass, 40 fail. Two touch tests fail on Android's own code too. The rest
  need a real GPU (formats such as `R32Float` and `Rgba32Float` are not renderable on the software renderer).

## Not verified
- Android-target build, any device run, performance, the updated expected values in
  `terrain_source/hdr_gpu_tests.rs`.

## Re-applied on upstream
Compatibility and mobile gating, GLES terrain shaders (128-entry emissive lookup unrolled flat), frame scale and
scaled presentation, suspend and surface handling, the replacement context, Mali run coalescing, GLES panorama,
shader-pack GLES machinery in `pack_post.rs`, the paged pack browser, Polytone particles and tinting, the Pvp,
Touch and Skin settings, Android-only shader uniforms appended after upstream's list.

## What fell (taken from upstream)
- Menu-blur cache (`blit_cached`, `menu_blur_cache`); the blur uses upstream's half-size mode.
- Mesher facing bits and `force_opaque_face`; `GROUPED` side sorting in `mesher/sides.rs`.
- `override_ident` in `native_material.rs`; the `face = min(high & 7u, 5u)` face decode.
- Android anvil tweak.
- Polytone per-block render types.
- Upstream native-mod `motion` and `block_sprites` hooks are not passed through.

## Tests that pin removed text
Six tests in `tests/test_android_launcher_overhaul.py` assert source text of the features above and fail. Each
failing assertion is to be removed or rewritten one at a time, listed in the PR, not in bulk.

## Regression checklist after the next device build
- Menu open and close, pack screen paging.
- Shader packs on Mali: GLES compile, MRT, upscale, frame scale.
- Terrain draw: opaque and cutout split, leaf culling, water.
- Suspend and resume, surface loss.
- Polytone particles and tints.

## Next
One jump merge to the latest nightly once this branch is stable.
