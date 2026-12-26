// Adapted from Starling (https://github.com/starling-client/starling, `crates/horizon-client/src/bedrock_touch.rs`),
// written by the Starling contributors. Copyright (c) 2026 Ludovic Marie and the Horizon contributors, MIT.
// See THIRD_PARTY_NOTICES.md and LICENSE.
//! Bedrock's touch buttons, which players know: fetched once on the phone from Mojang's own
//! samples repository (bedrock-samples, at the revision `assets/bedrock-touch.json` pins, each
//! file checked by its git blob SHA-1, Mojang's terms kept beside them) and written as the
//! `gui/bedrock/touch/<name>` sprites the touch controls draw with (touch.rs: they win over the
//! older `ui/` and `controls/` ones). The project carries their names and hashes only. The pause and settings buttons are
//! Bedrock's plate with its icon taken off and Mojang's own icon in its place; chat, debug and the
//! camera are the buttons cut from Mojang's `gui.png`.
use std::path::{Path, PathBuf};
use std::time::Duration;

const MANIFEST: &str = include_str!("../assets/bedrock-touch.json");

/// The sprites' folder in the resources: their own namespace, which a pack's sprites still win
/// over.
fn folder(resources: &Path) -> PathBuf {
    resources.join("assets/minecraft/textures/gui/bedrock/touch")
}

/// Written last, with the revision: the buttons are all there.
fn marker(resources: &Path) -> PathBuf {
    folder(resources).join(".bedrock")
}

/// The plate's grey, where its icon is taken off.
const FACE: [u8; 4] = [128, 128, 128, 255];
/// Its icon's colour, up (black) and pressed (light grey), as Bedrock draws them.
const INK: [[u8; 4]; 2] = [[0, 0, 0, 255], [230, 230, 230, 255]];

const ICONS: &[(&str, &str)] = &[("pause", "icon_pause"), ("settings", "icon_gear")];

const CELLS: &[(&str, [u32; 2])] = &[
    ("chat", [200, 82]),
    ("debug", [236, 82]),
    ("camera", [236, 46]),
];

const CELL: u32 = 18;

/// What the marker holds: the revision and the glyphs drawn, so a glyph added later is drawn on
/// the next start.
fn stamp_key(revision: &str) -> String {
    let names: Vec<&str> = ICONS
        .iter()
        .map(|(name, _)| *name)
        .chain(CELLS.iter().map(|(name, _)| *name))
        .collect();
    format!("{revision} {}", names.join(","))
}

/// git's name for `bytes`: the SHA-1 of `blob <length>\0` and them.
fn blob_sha1(bytes: &[u8]) -> String {
    use sha1::Digest;
    let mut hash = sha1::Sha1::new();
    hash.update(format!("blob {}\0", bytes.len()).as_bytes());
    hash.update(bytes);
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// An RGBA image as a PNG.
fn png(w: u32, h: u32, pixels: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// `plate` (Bedrock's 22x22 sprint button) with its icon taken off: the icon's pixels inside the
/// face become the face's grey.
fn blank(plate: &mut [u8], w: u32, pressed: bool) {
    let ink = INK[usize::from(pressed)];
    for y in 2..20u32 {
        for x in 3..19u32 {
            let i = ((y * w + x) * 4) as usize;
            if plate.get(i..i + 4) == Some(&ink[..]) {
                plate[i..i + 4].copy_from_slice(&FACE);
            }
        }
    }
}

/// `icon` (RGBA, `iw` x `ih`) centred on `plate` (`w` wide), a pixel lower when pressed, as the
/// whole button is.
fn place(plate: &[u8], w: u32, icon: &[u8], iw: u32, ih: u32, pressed: bool) -> Vec<u8> {
    let mut out = plate.to_vec();
    let ox = (w as i32 - iw as i32) / 2;
    let oy = (w as i32 - ih as i32) / 2 - 1 + i32::from(pressed);
    for y in 0..ih as i32 {
        for x in 0..iw as i32 {
            let from = ((y as u32 * iw + x as u32) * 4) as usize;
            let alpha = u32::from(icon[from + 3]);
            let (tx, ty) = (ox + x, oy + y);
            if alpha == 0 || !(0..w as i32).contains(&tx) || !(0..w as i32).contains(&ty) {
                continue;
            }
            let to = ((ty as u32 * w + tx as u32) * 4) as usize;
            for c in 0..3 {
                let top = u32::from(icon[from + c]);
                let below = u32::from(out[to + c]);
                out[to + c] = ((top * alpha + below * (255 - alpha)) / 255) as u8;
            }
        }
    }
    out
}

/// A `CELL`-square piece of an RGBA atlas `w` wide.
fn crop(atlas: &[u8], w: u32, [x, y]: [u32; 2]) -> Vec<u8> {
    let mut out = Vec::with_capacity((CELL * CELL * 4) as usize);
    for row in 0..CELL {
        let from = (((y + row) * w + x) * 4) as usize;
        out.extend_from_slice(&atlas[from..from + (CELL * 4) as usize]);
    }
    out
}

/// Whether this revision's buttons, and every glyph, are all there.
pub fn present(resources: &Path) -> bool {
    let revision = serde_json::from_str::<serde_json::Value>(MANIFEST)
        .ok()
        .and_then(|m| m["revision"].as_str().map(stamp_key));
    revision.is_some_and(|r| std::fs::read_to_string(marker(resources)).ok() == Some(r))
}

/// Fetches and writes them into `resources` (a prepared resources folder) unless they are there;
/// the number of sprites written.
pub fn fetch(resources: &Path) -> Result<usize, String> {
    if present(resources) {
        return Ok(0);
    }
    if !resources.join("assets/minecraft").is_dir() {
        return Err(format!("{} holds no resources", resources.display()));
    }
    let manifest: serde_json::Value = serde_json::from_str(MANIFEST).map_err(|e| e.to_string())?;
    let (repository, revision) = (
        manifest["repository"].as_str().unwrap_or_default(),
        manifest["revision"].as_str().unwrap_or_default(),
    );
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .build();
    let get = |entry: &serde_json::Value| -> Result<Vec<u8>, String> {
        let source = entry["source"].as_str().unwrap_or_default();
        let url = format!("https://raw.githubusercontent.com/{repository}/{revision}/{source}");
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut agent
                .get(&url)
                .call()
                .map_err(|e| format!("{source}: {e}"))?
                .into_reader(),
            &mut bytes,
        )
        .map_err(|e| format!("{source}: {e}"))?;
        let sha1 = entry["sha1"].as_str().unwrap_or_default();
        if blob_sha1(&bytes) != sha1 {
            return Err(format!("{source}: not the file the manifest names"));
        }
        Ok(bytes)
    };
    let dir = folder(resources);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.join(format!("{name}.png"));
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
    };
    let mut written = 0;
    let mut plates = [None, None];
    let mut icons = std::collections::HashMap::new();
    let mut atlas = None;
    for entry in manifest["files"].as_array().into_iter().flatten() {
        let name = entry["name"].as_str().unwrap_or_default();
        let bytes = get(entry)?;
        match name {
            "plate" | "plate_pressed" => {
                let (w, h, mut pixels) =
                    crate::hud::decode_bytes(&bytes).map_err(|e| format!("{name}: {e}"))?;
                let pressed = name == "plate_pressed";
                blank(&mut pixels, w, pressed);
                plates[usize::from(pressed)] = Some((w, h, pixels));
            }
            "atlas" => {
                atlas = Some(crate::hud::decode_bytes(&bytes).map_err(|e| format!("{name}: {e}"))?);
            }
            _ if name.starts_with("icon_") => {
                icons.insert(
                    name.to_owned(),
                    crate::hud::decode_bytes(&bytes).map_err(|e| format!("{name}: {e}"))?,
                );
            }
            _ => {
                write(name, &bytes)?;
                written += 1;
            }
        }
    }
    let [Some(up), Some(down)] = plates else {
        return Err("the manifest names no plate".into());
    };
    for (name, icon) in ICONS {
        let (iw, ih, pixels) = icons
            .get(*icon)
            .ok_or_else(|| format!("{icon}: not fetched"))?;
        for (suffix, (w, _, plate), pressed) in [("", &up, false), ("_pressed", &down, true)] {
            write(
                &format!("{name}{suffix}"),
                &png(*w, *w, &place(plate, *w, pixels, *iw, *ih, pressed))?,
            )?;
            written += 1;
        }
    }
    let (aw, ah, atlas) = atlas.ok_or("the manifest names no gui atlas")?;
    for (name, at) in CELLS {
        if at[0] + CELL > aw || at[1] + CELL > ah {
            return Err(format!("{name}: outside the gui atlas"));
        }
        write(name, &png(CELL, CELL, &crop(&atlas, aw, *at))?)?;
        written += 1;
    }
    // The terms the textures come with, beside them (out of the sprites' folder).
    let license = &manifest["license"];
    if license.is_object() {
        let text = get(license)?;
        let path = resources.join("assets/bedrock-touch-LICENSE.md");
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    std::fs::write(marker(resources), stamp_key(revision)).map_err(|e| e.to_string())?;
    Ok(written)
}

/// [`fetch`], its outcome in the log (no network: Horizon's own buttons, and again next start).
pub fn fetch_logged(resources: &Path) {
    match fetch(resources) {
        Ok(0) => {}
        Ok(n) => log::info!("Horizon: Bedrock's touch buttons fetched from Mojang ({n} sprites)"),
        Err(e) => log::warn!("Horizon: Bedrock's touch buttons not fetched: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blob_is_named_as_git_names_it() {
        // `git hash-object` of "hello\n".
        assert_eq!(
            blob_sha1(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
    }

    #[test]
    fn the_manifest_names_every_sprite_the_touch_controls_draw() {
        let manifest: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
        let mut names: Vec<String> = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_owned())
            .collect();
        for (name, _) in ICONS
            .iter()
            .map(|(n, i)| (n, i))
            .chain(CELLS.iter().map(|(n, _)| (n, &"")))
        {
            names.push((*name).to_owned());
        }
        for name in crate::touch::skin_names() {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        for (_, icon) in ICONS {
            assert!(names.iter().any(|n| n == icon), "{icon}");
        }
    }

    /// The real thing, from Mojang (the network): `cargo test -p horizon-client --lib
    /// bedrock_touch -- --ignored`.
    #[test]
    #[ignore = "fetches from github.com"]
    fn the_buttons_come_from_mojang_checked() {
        let root = std::env::temp_dir().join(format!("horizon-bedrock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("assets/minecraft")).unwrap();
        let written = fetch(&root).unwrap();
        assert_eq!(written, 16 + 2 * ICONS.len() + CELLS.len());
        assert!(present(&root));
        for name in crate::touch::skin_names() {
            let path = folder(&root).join(format!("{name}.png"));
            let (w, h, _) = crate::hud::decode(&path).unwrap();
            assert!(w >= 22 && h >= 22, "{name}: {w}x{h}");
        }
        assert_eq!(fetch(&root).unwrap(), 0, "once is enough");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_icon_is_centred_on_the_plate_and_sinks_when_pressed() {
        let w = 22;
        let plate = vec![128; (w * w * 4) as usize];
        let icon = [255u8, 255, 255, 255].repeat(4);
        let up = place(&plate, w, &icon, 2, 2, false);
        let at = |pixels: &[u8], x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            pixels[i..i + 3].to_vec()
        };
        assert_eq!(at(&up, 10, 9), [255, 255, 255]);
        assert_eq!(at(&up, 11, 10), [255, 255, 255]);
        assert_eq!(at(&up, 9, 9), [128, 128, 128]);
        let down = place(&plate, w, &icon, 2, 2, true);
        assert_eq!(at(&down, 10, 10), [255, 255, 255]);
        assert_eq!(at(&down, 10, 9), [128, 128, 128]);
    }

    #[test]
    fn a_cell_is_cut_from_the_atlas_where_it_sits() {
        let w = 40;
        let mut atlas = vec![0u8; (w * 40 * 4) as usize];
        let at = ((5 * w + 20) * 4) as usize;
        atlas[at..at + 4].copy_from_slice(&[1, 2, 3, 255]);
        let cell = crop(&atlas, w, [20, 5]);
        assert_eq!(&cell[0..4], &[1, 2, 3, 255]);
        assert_eq!(cell.len(), (CELL * CELL * 4) as usize);
    }
}
