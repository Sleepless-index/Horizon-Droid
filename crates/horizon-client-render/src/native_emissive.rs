use crate::sprites::Sprites;
use horizon_optifine::source::ResourceSource;
use std::{collections::BTreeMap, path::Path};

pub const MAX: usize = 32;
const MAX_BYTES: u64 = 1 << 20;

/// Load only bounded, explicitly named emissive textures from the active pack.
pub fn load(root: &Path, sprites: &mut Sprites) {
    let mut names: Vec<_> = crate::atlas_sources::list_textures(root)
        .into_iter()
        .filter(|name| {
            name.split_once(':')
                .is_some_and(|(_, p)| p.starts_with("emissive/"))
        })
        .take(MAX)
        .collect();
    names.sort();
    for name in names {
        let file = crate::atlas_sources::texture_path(root, &name, "textures");
        if std::fs::metadata(file).is_ok_and(|m| m.len() <= 1 << 20) {
            let _ = sprites.insert(root, &name);
        }
    }
}

fn tile_file(name: &str) -> Option<&str> {
    name.strip_prefix("assets/")?;
    name.strip_suffix(".png")
}

pub fn load_optifine(root: &Path, sprites: &mut Sprites) -> Vec<(String, String)> {
    let source = ResourceSource::directory(root.to_path_buf());
    let suffix = horizon_optifine::emissive::suffix(&source);
    let mut sharing: BTreeMap<u32, usize> = BTreeMap::new();
    for layer in sprites.layers.values() {
        *sharing.entry(*layer).or_default() += 1;
    }
    let mut bases: Vec<String> = sprites
        .layers
        .iter()
        .filter(|(name, layer)| {
            sharing[layer] == 1
                && (name
                    .split_once(':')
                    .is_some_and(|(_, p)| p.starts_with("block/") && !p.ends_with(&suffix))
                    || tile_file(name).is_some_and(|stem| !stem.ends_with(&suffix)))
        })
        .map(|(name, _)| name.clone())
        .collect();
    bases.sort_by_key(|name| (tile_file(name).is_some(), name.clone()));
    let mut pairs = Vec::new();
    for base in bases {
        let (overlay, file) = match tile_file(&base) {
            Some(stem) => {
                let overlay = format!("{stem}{suffix}.png");
                (overlay.clone(), root.join(&overlay))
            }
            None => {
                let overlay = format!("{base}{suffix}");
                let file = crate::atlas_sources::texture_path(root, &overlay, "textures");
                (overlay, file)
            }
        };
        let Ok(meta) = std::fs::metadata(&file) else {
            continue;
        };
        if pairs.len() == MAX {
            log::warn!(
                "Horizon: more than {MAX} emissive block overlays: {overlay} and later skipped"
            );
            break;
        }
        if meta.len() > MAX_BYTES {
            log::warn!("Horizon: emissive overlay {overlay} skipped: larger than 1 MiB");
            continue;
        }
        let loaded = if tile_file(&base).is_some() {
            sprites.insert_file(root, &overlay)
        } else {
            sprites.try_insert(root, &overlay)
        };
        match loaded {
            Ok(_) => pairs.push((base, overlay)),
            Err(e) => log::warn!("Horizon: emissive overlay {overlay} skipped: {e}"),
        }
    }
    pairs
}

pub const CUTOUT: u32 = 1 << 31;

pub fn table<'a>(
    layers: &BTreeMap<String, u32>,
    native: impl IntoIterator<Item = (&'a str, &'a str)>,
    optifine: &'a [(String, String)],
) -> Vec<[u32; 4]> {
    let mut by_base: BTreeMap<u32, [u32; 4]> = BTreeMap::new();
    for pair in mappings(layers, native) {
        by_base.insert(pair[0], pair);
    }
    let optifine = optifine.iter().map(|(b, o)| (b.as_str(), o.as_str()));
    for [b, o, z, w] in mappings(layers, optifine) {
        if by_base.len() == MAX {
            break;
        }
        by_base.entry(b).or_insert([b, o | CUTOUT, z, w]);
    }
    by_base.into_values().collect()
}

/// Only loaded base/overlay pairs are sent to the GPU; sorted for vertex lookup.
pub fn mappings<'a>(
    layers: &BTreeMap<String, u32>,
    requests: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<[u32; 4]> {
    let mut pairs = BTreeMap::new();
    for (base, overlay) in requests.into_iter().take(MAX) {
        if let (Some(&b), Some(&o)) = (layers.get(base), layers.get(overlay)) {
            pairs.entry(b).or_insert(o);
        }
    }
    pairs.into_iter().map(|(b, o)| [b, o, 0, 0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(path: &Path, shade: u8) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
        let mut encoder = png::Encoder::new(file, 16, 16);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let pixels: Vec<u8> = (0..16 * 16).flat_map(|_| [shade, 9, 9, 255]).collect();
        writer.write_image_data(&pixels).unwrap();
    }

    #[test]
    fn optifine_overlays_pair_with_their_loaded_blocks() {
        let root =
            std::env::temp_dir().join(format!("horizon-block-emissive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let block = root.join("assets/minecraft/textures/block");
        let names = [
            "stone",
            "stone_e",
            "dirt",
            "glowstone_e",
            "deepslate",
            "deepslate_glow",
            "andesite",
            "granite",
        ];
        for (i, name) in names.iter().enumerate() {
            png(&block.join(format!("{name}.png")), i as u8 * 20);
        }
        png(&block.join("diorite.png"), 6 * 20);
        png(&block.join("diorite_e.png"), 200);
        std::fs::write(block.join("granite_e.png"), b"not a png").unwrap();
        png(&root.join("assets/minecraft/textures/item/stick.png"), 210);
        png(
            &root.join("assets/minecraft/textures/item/stick_e.png"),
            220,
        );
        let mut sprites = Sprites::default();
        for name in [
            "stone",
            "dirt",
            "deepslate",
            "andesite",
            "diorite",
            "granite",
        ] {
            sprites
                .insert(&root, &format!("minecraft:block/{name}"))
                .unwrap();
        }
        sprites.insert(&root, "minecraft:item/stick").unwrap();
        let pairs = load_optifine(&root, &mut sprites);
        assert_eq!(
            pairs,
            [(
                "minecraft:block/stone".into(),
                "minecraft:block/stone_e".into()
            )]
        );
        assert!(!sprites.layers.contains_key("minecraft:block/granite_e"));
        let props = root.join("assets/minecraft/optifine/emissive.properties");
        std::fs::create_dir_all(props.parent().unwrap()).unwrap();
        std::fs::write(&props, "suffix.emissive=_glow").unwrap();
        let tiles = root.join("assets/minecraft/optifine/ctm/lamp");
        png(&tiles.join("0.png"), 230);
        png(&tiles.join("0_glow.png"), 240);
        png(&tiles.join("1.png"), 250);
        for tile in ["ctm/lamp/0", "ctm/lamp/1"] {
            sprites
                .insert_file(&root, &format!("assets/minecraft/optifine/{tile}.png"))
                .unwrap();
        }
        let pairs = load_optifine(&root, &mut sprites);
        assert_eq!(
            pairs,
            [
                (
                    "minecraft:block/deepslate".into(),
                    "minecraft:block/deepslate_glow".into()
                ),
                (
                    "assets/minecraft/optifine/ctm/lamp/0.png".into(),
                    "assets/minecraft/optifine/ctm/lamp/0_glow.png".into()
                ),
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_table_keeps_native_pairs_first_and_flags_optifine_cutout() {
        let layers: BTreeMap<String, u32> =
            [("a", 5), ("a_e", 6), ("b", 2), ("b_e", 3), ("native", 9)]
                .map(|(n, l)| (n.to_owned(), l))
                .into();
        let optifine = [
            ("a".to_owned(), "a_e".to_owned()),
            ("b".to_owned(), "b_e".to_owned()),
        ];
        assert_eq!(
            table(&layers, [("a", "native")], &optifine),
            [[2, 3 | CUTOUT, 0, 0], [5, 9, 0, 0]]
        );
        let mut layers: BTreeMap<String, u32> =
            (0..40u32).map(|i| (format!("s{i}"), 100 + i)).collect();
        layers.insert("o".into(), 1);
        layers.insert("o_e".into(), 2);
        let names: Vec<String> = (1..40).map(|i| format!("s{i}")).collect();
        let optifine = [("o".to_owned(), "o_e".to_owned())];
        let t = table(&layers, names.iter().map(|n| (n.as_str(), "s0")), &optifine);
        assert_eq!(t.len(), MAX);
        assert!(t.iter().all(|p| p[1] & CUTOUT == 0));
    }
    #[test]
    fn only_existing_pairs_are_mapped() {
        let layers = [
            ("minecraft:block/ore".into(), 3),
            ("mine:emissive/ore".into(), 7),
        ]
        .into();
        assert_eq!(
            mappings(
                &layers,
                [
                    ("minecraft:block/ore", "mine:emissive/ore"),
                    ("missing", "mine:emissive/ore")
                ]
            ),
            vec![[3, 7, 0, 0]]
        );
    }
}
