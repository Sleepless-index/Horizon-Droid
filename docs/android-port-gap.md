# Android work to port onto this base

Base: Starling `v0.9.1` (`8eb271b`, imported as one commit). Crates are named `sunrise-*` here; the Android layer is `crates/sunrise-client/src/ha_launcher/` and the cdylib crate is `crates/sunrise-android`. Source of the work: `android` of Sleepless-index/Horizon-Droid.
Found by comparing file names and identifiers between the two trees. Nothing here is verified on a device.

## Already the same or close
`device_gyro`, `device_math`, `device_preferences`, `launcher_gesture`, `search_queue`, `gallery` are identical or within a few
lines of the Android branch. `static_cutout`, `settled_terrain`, `android_runtime`, `compatibility`, Mali handling and the
opaque-quad path exist here in their own form.

## Missing here (rechecked against v0.9.1 by name search)
Renderer:
- Frame scale, scaled presentation and surface extent (render-resolution scaling on the surface).
- Shader-pack GLES machinery in `pack_post.rs`: `remap_bind_group`, `trim_fragment_outputs`, `strip_vertex_storage`, bind group layouts
  for GLES, `depth_linear`, mip validity checks.
- The `opaque_terrain` pipeline used by the opaque/cutout split passes.

Android layer (`crates/sunrise-client/src/ha_launcher/` here, `crates/horizon-client/src/android/` there):
- `secure_store`, `updater`, `dns`, `game_launch`.
- `document_bridge` (586 lines there, 63 here), `native_ime` (923 there, 121 here), `documents` and `catalog` are much larger there.
- Diverged by 100 to 5000 lines: `launcher_pages`, `login`, `wardrobe`, `launcher`, `document_store`, `display`, `chooser`, `platform`,
  `shader_catalog`.

## Order
1. Confirm the base builds on GitHub (`android` workflow, all four ABIs).
2. Renderer items, one commit each, built by the same workflow.
3. Android layer files that are missing, then the diverged ones, one commit each.

## Rules for each step
Starling's version stays wherever it has an equivalent. Every difference from it is marked in the commit message.

## Sizes on v0.9.1
`launcher_pages` 7140, `catalog` 2429, `wardrobe` 1236, `login` 961, `documents` 752 lines. `game.rs` exists in `ha_launcher`; whether it covers `game_launch` is not yet checked.
The Horizon-Droid launcher UI lives in `android/launcher*.rs` and `launcher_pages.rs` on the `android` branch; swapping it in means replacing `ha_launcher/launcher_pages.rs` and its page modules.

## Launcher UI port plan (page by page)
`launcher.rs` stays Starling's: its differences from ours are logic (account prewarm, `restore_launcher`, branding paths), and Starling's has newer code (`gui_loader`, `setup_destination_open`, `app_version`).
The visual work lives in `launcher_pages.rs`. Functions only in ours: `draw_compiler_page`, `draw_delete_dialog`, `draw_fm_add_menu`, `draw_pack_filters`, `draw_update_fullscreen_ui`, `fm_icon_button`, `page_label`, `step_switch`, `wrap_chips`, `wrap_text_lines_limited`, `custom_background_file_exists`, `custom_background_poll`, `decode_custom_gif`. Only in Starling: `button_rounded`.
Missing modules those need: `updater`, `device_runtime`, `touch_ui`, `official_install` (Starling's launcher does not use the last two).
Batches, one commit and one `android.yml` run each:
1. Self-contained draw helpers (`wrap_chips`, `wrap_text_lines_limited`, `page_label`, `step_switch`, `fm_icon_button`) and `draw_delete_dialog`, `draw_fm_add_menu`, `draw_pack_filters`.
2. Per-page bodies, Play and Settings first, then mods, packs, shaders, installed.
3. Compiler page, custom background, update screen (these need `updater`, so after the Android layer items).
4. `login.rs` and `wardrobe.rs` visuals over Starling's account and skin code.
