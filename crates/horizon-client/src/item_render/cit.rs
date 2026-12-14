//! OptiFine Custom Item Textures on item models: the layer of a stack a `type=item` rule matches
//! draws the rule's model, or its own model with the rule's textures in some slots. The rules'
//! JSON models join the model library, their textures the atlas (`cit_assets`).

use super::{ItemRenderer, corners};
use crate::cit::{CitRules, Hand, Kind};
use crate::cit_assets::{self, model_id, sprite_id};
use crate::hud::cit_glint::GlintTextures;
use crate::items::ItemStack;
use glam::Vec3;
use horizon_assets::{
    item_bake::{BakedItemModel, bake_resolved},
    model::{Material, TextureSlot},
    resolve::{MISSING_MODEL, ModelLibrary},
};
use horizon_optifine::source::ResourceSource;
use horizon_world::nbt::Tag;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// A baked layer and its quad corners, as `ItemRenderer::bake` and `quad_extents` give them.
pub(super) type Baked = (Arc<BakedItemModel>, Arc<Vec<Vec3>>);

/// What one item rule swaps, as model and sprite ids.
#[derive(Debug, Default)]
struct Plan {
    model: Option<String>,
    /// `model.<name>`, by the leaf model's [`short`] name.
    models: HashMap<String, String>,
    texture: Option<String>,
    /// `texture.<name>`: a leaf, a slot or a sprite's file name, and its sprite.
    textures: Vec<(String, String)>,
}

/// One swapped bake: the model and the sprite each changed slot takes, `None`
/// for a layer cleared; and the generic texture, whose quads are left untinted.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CitBake {
    base: String,
    slots: BTreeMap<String, Option<String>>,
    untinted: Option<String>,
}

/// The enabled packs' rules and what their item rules bake to.
#[derive(Debug)]
pub struct CitModels {
    pub glint_textures: GlintTextures,
    pub rules: std::sync::Arc<CitRules>,
    /// Per rule (an index into `rules.rules`); `None` for rules of other kinds.
    plans: Vec<Option<Plan>>,
    /// Per (rule, leaf model): its bake, `None` where the rule leaves the leaf alone.
    memo: Mutex<HashMap<(usize, String), Option<CitBake>>>,
    baked: Mutex<HashMap<CitBake, Baked>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The last segment of an id: `minecraft:item/bow_pulling_1` is `bow_pulling_1`.
fn short(id: &str) -> &str {
    let path = id.rsplit_once(':').map_or(id, |(_, p)| p);
    path.rsplit('/').next().unwrap_or(path)
}

/// The 26.x name of an OptiFine sub-texture or sub-model name: the bow's
/// `bow_standby` frame is model `item/bow`, and the potions' bottle layers are
/// the files `potion`, `splash_potion` and `lingering_potion`.
fn legacy(name: &str) -> &str {
    match name {
        "bow_standby" => "bow",
        "potion_bottle_drinkable" => "potion",
        "potion_bottle_splash" => "splash_potion",
        "potion_bottle_lingering" => "lingering_potion",
        other => other,
    }
}

/// The `max_damage` a CIT rule's `damage` test reads: the stack's own
/// component when it holds a non-negative int, else `item_max`, its item's.
pub fn stack_max_damage(stack: &ItemStack, item_max: u32) -> u32 {
    stack
        .data()
        .and_then(|d| match d.other("minecraft:max_damage") {
            Some(Tag::Int(v)) => u32::try_from(*v).ok(),
            _ => None,
        })
        .unwrap_or(item_max)
}

/// The winning `kind` (Armor or Elytra) rule of a worn `stack` whose item has `item_max` max
/// damage, as an index into `rules.rules`. Worn items count as the main hand: OptiFine's off hand
/// is the off-hand slot alone.
pub fn worn_rule(rules: &CitRules, kind: Kind, stack: &ItemStack, item_max: u32) -> Option<usize> {
    rules.select(kind, stack, Hand::Main, stack_max_damage(stack, item_max))
}

/// The rules at `root` and `library` with their models, or `library` alone without rules.
pub(super) fn load(
    root: &std::path::Path,
    library: Arc<ModelLibrary>,
) -> (Arc<ModelLibrary>, Option<CitModels>) {
    let rules = CitRules::load(root);
    if rules.is_empty() && rules.global.use_glint {
        return (library, None);
    }
    let source = ResourceSource::directory(root.to_path_buf());
    let extra = cit_assets::load_models(&source, &rules.rules);
    let library = if extra.is_empty() {
        library
    } else {
        match library.overlaid(extra) {
            Ok(over) => Arc::new(over),
            Err(e) => {
                log::warn!("custom item textures: models left out: {e}");
                library
            }
        }
    };
    let mut models = CitModels::new(rules);
    models.glint_textures = GlintTextures::load(&source, &models.rules.rules);
    let slots = &models.glint_textures.slot_of;
    if let Some(rules) = std::sync::Arc::get_mut(&mut models.rules) {
        rules.keep_glints(|i| slots.get(i).copied().flatten().is_some());
    }
    (library, Some(models))
}

impl CitModels {
    fn new(rules: CitRules) -> Self {
        // By 26.x name, in file order. A 26.x name beats OptiFine's old name
        // for the same thing (`texture.bow` over `texture.bow_standby`)
        // wherever either stands; of two alike, the later wins.
        let pairs = |list: &[(String, String)], id: fn(&str) -> Option<String>| {
            let mut out: Vec<(String, String, bool)> = Vec::new();
            for (name, path) in list {
                let Some(asset) = id(path) else { continue };
                let (old, new) = (short(name), legacy(short(name)));
                let modern = old == new;
                match out.iter_mut().find(|(n, ..)| n.as_str() == new) {
                    Some(entry) if modern || !entry.2 => *entry = (new.to_owned(), asset, modern),
                    Some(_) => {}
                    None => out.push((new.to_owned(), asset, modern)),
                }
            }
            out.into_iter()
                .map(|(name, asset, _)| (name, asset))
                .collect::<Vec<_>>()
        };
        let plans = rules
            .rules
            .iter()
            .map(|r| {
                (r.kind == Kind::Item).then(|| Plan {
                    model: r.model.as_deref().and_then(model_id),
                    models: pairs(&r.models, model_id).into_iter().collect(),
                    texture: r.texture.as_deref().and_then(sprite_id),
                    textures: pairs(&r.textures, sprite_id),
                })
            })
            .collect();
        Self {
            glint_textures: GlintTextures::default(),
            rules: std::sync::Arc::new(rules),
            plans,
            memo: Mutex::default(),
            baked: Mutex::default(),
        }
    }
}

impl ItemRenderer {
    /// The layer whose model is `leaf` as item rule `rule` draws it; `None` draws it as usual.
    pub(super) fn cit_layer(&self, rule: usize, leaf: &str) -> Option<Baked> {
        let cit = self.cit.as_ref()?;
        let key = (rule, leaf.to_owned());
        let known = lock(&cit.memo).get(&key).cloned();
        let bake = match known {
            Some(bake) => bake,
            None => {
                let bake = self.cit_plan(cit, rule, leaf);
                lock(&cit.memo).insert(key, bake.clone());
                bake
            }
        }?;
        if let Some(hit) = lock(&cit.baked).get(&bake) {
            return Some(hit.clone());
        }
        let baked = self.cit_bake(&bake);
        lock(&cit.baked).insert(bake, baked.clone());
        Some(baked)
    }

    /// The model choice for one leaf, as CIT Resewn's wiki (CIT Item) gives it:
    /// `model.<leaf>` draws that model. `texture.<leaf>` replaces the leaf
    /// with the item generated from it (on a model with elements, its every
    /// face); on a leaf of several layers, one of
    /// which is a slot or a sprite file named `<leaf>` (the 26.x potion's
    /// bottle is `layer1`, file `potion`), it is that layer's texture instead.
    /// Else `model` (or the leaf) with `texture` in every slot of a model, or
    /// the item generated from `texture`. Each `texture.<name>` goes to the
    /// slot `name` and to every slot whose sprite's file is `name`
    /// (`potion_overlay`); the generic `texture` takes the layers none of
    /// them claims. A model that did not load, or whose parents do not,
    /// leaves the leaf as it is.
    fn cit_plan(&self, cit: &CitModels, rule: usize, leaf: &str) -> Option<CitBake> {
        let plan = cit.plans.get(rule)?.as_ref()?;
        let sub = short(leaf);
        if let Some(model) = plan.models.get(sub) {
            return self.library.resolves(model).then(|| CitBake {
                base: model.clone(),
                slots: BTreeMap::new(),
                untinted: None,
            });
        }
        let resolved = |name: &str| self.library.resolve(name).ok();
        let matches = |name: &str, slot: &str, material: &Material| {
            slot == name || short(&material.sprite) == name
        };
        let layer = |slot: &str| {
            slot.strip_prefix("layer")
                .and_then(|n| n.parse::<u32>().ok())
        };
        let leaf_model = resolved(leaf);
        let leaf_textures = leaf_model
            .as_ref()
            .map(|m| m.textures.clone())
            .unwrap_or_default();
        // `texture.<leaf>` swaps the leaf (`texture.bow_pulling_1`). On a leaf
        // of several layers, one of which answers to the name (`potion`'s
        // bottle), it is that layer's swap instead, done below, and leaves
        // `model` and `texture` to the rule.
        let layers = leaf_textures.keys().filter(|s| layer(s).is_some()).count();
        let named = plan
            .textures
            .iter()
            .find(|(n, _)| n == sub)
            .map(|(_, s)| s)
            .filter(|_| {
                layers < 2
                    || !leaf_textures
                        .iter()
                        .any(|(slot, m)| matches(sub, slot.as_str(), m))
            });
        let base = match (named, &plan.model) {
            (None, Some(model)) => model.clone(),
            _ => leaf.to_owned(),
        };
        if base != leaf && !self.library.resolves(&base) {
            return None;
        }
        let base_model = if base == leaf {
            leaf_model
        } else {
            resolved(&base)
        };
        let generated = base_model.as_ref().is_some_and(|m| m.uses_item_generator());
        let textures = base_model.map(|m| m.textures).unwrap_or_default();
        // The slots each `texture.<name>` claims, by name or by sprite file.
        let mut claimed = BTreeMap::new();
        for (name, sprite) in &plan.textures {
            for (slot, material) in &textures {
                if matches(name.as_str(), slot.as_str(), material) {
                    claimed.insert(slot.clone(), sprite.clone());
                }
            }
        }
        let mut slots = BTreeMap::new();
        let mut untinted = None;
        match named.or(plan.texture.as_ref()) {
            // A model's elements (a block item, a 3D model) draw the sprite
            // on every face, as does the rule's `model` with `texture`.
            Some(sprite) if (named.is_none() && plan.model.is_some()) || !generated => {
                for slot in textures.keys() {
                    slots.insert(slot.clone(), Some(sprite.clone()));
                }
            }
            // The item generated from the sprite, drawn once and untinted: a
            // pack's art holds its own colours (OptiFine's doc: a potion's
            // replacement includes "the colored liquid"), and the tinted layer
            // is the bottom one on potions but the top one on maps, firework
            // stars and dyed wolf armour. It is `layer0`, or the lowest layer no
            // `texture.<name>` claims (`texture.potion_overlay` with `texture`:
            // the bottle), and fills the unclaimed layers up to the highest
            // claimed one, so they stay contiguous; the leaf's layers above are
            // cleared (`bake_resolved` stops at the first layer without one).
            Some(sprite) => {
                untinted = Some(sprite.clone());
                let first_free = (0..)
                    .find(|n| !claimed.contains_key(&format!("layer{n}")))
                    .unwrap_or(0);
                let top = claimed
                    .keys()
                    .filter_map(|s| layer(s))
                    .max()
                    .unwrap_or(0)
                    .max(first_free);
                slots.insert("layer0".to_owned(), Some(sprite.clone()));
                for slot in textures.keys() {
                    match layer(slot) {
                        Some(n) if n <= top => {
                            slots.insert(slot.clone(), Some(sprite.clone()));
                        }
                        Some(_) => {
                            slots.insert(slot.clone(), None);
                        }
                        None => {}
                    }
                }
            }
            None => {}
        }
        slots.extend(
            claimed
                .into_iter()
                .map(|(slot, sprite)| (slot, Some(sprite))),
        );
        (base != leaf || !slots.is_empty()).then_some(CitBake {
            base,
            slots,
            untinted,
        })
    }

    fn cit_bake(&self, bake: &CitBake) -> Baked {
        let child = bake
            .slots
            .iter()
            .map(|(slot, sprite)| {
                let texture = match sprite {
                    Some(sprite) => TextureSlot::Material(Material {
                        sprite: sprite.clone(),
                        force_translucent: false,
                    }),
                    // A slot referring to itself resolves to nothing
                    // (`ModelLibrary::resolve_with_textures` stops at the loop).
                    None => TextureSlot::Reference(slot.clone()),
                };
                (slot.clone(), texture)
            })
            .collect();
        let baked = self
            .library
            .resolve_with_textures(&bake.base, &child)
            .and_then(|model| bake_resolved(&model, &self.sprites))
            .map(|mut baked| {
                if let Some(sprite) = &bake.untinted {
                    for quad in baked
                        .quads
                        .iter_mut()
                        .filter(|q| &q.material.sprite == sprite)
                    {
                        quad.tint_index = -1;
                    }
                }
                Arc::new(baked)
            })
            .unwrap_or_else(|_| self.bake(MISSING_MODEL));
        let extents = Arc::new(corners(&baked));
        (baked, extents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_render::{ItemRenderer, stack_view};
    use horizon_assets::item_model::{DisplayContext, NoEnv};
    use std::{fs, path::Path};

    fn png(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::io::BufWriter::new(fs::File::create(path).unwrap());
        let mut encoder = png::Encoder::new(file, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[255; 16]).unwrap();
        writer.finish().unwrap();
    }

    fn pack(name: &str, rule: Option<&str>) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("horizon-item-cit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |rel: &str, text: &str| {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "items.json",
            r#"{"minecraft:stick":{"minecraft:item_model":"minecraft:stick"}}"#,
        );
        write(
            "assets/minecraft/items/stick.json",
            r#"{"model":{"type":"minecraft:model","model":"minecraft:item/stick"}}"#,
        );
        write(
            "assets/minecraft/models/item/generated.json",
            r#"{"parent":"builtin/generated"}"#,
        );
        write(
            "assets/minecraft/models/item/stick.json",
            r#"{"parent":"minecraft:item/generated","textures":{"layer0":"minecraft:item/stick"}}"#,
        );
        png(&root.join("assets/minecraft/textures/item/stick.png"));
        png(&root.join("assets/minecraft/optifine/cit/blade.png"));
        if let Some(rule) = rule {
            write("assets/minecraft/optifine/cit/blade.properties", rule);
        }
        root
    }

    fn sprites(state: &crate::item_render::ItemRenderState) -> Vec<String> {
        state
            .layers
            .iter()
            .map(|layer| layer.particle.clone())
            .collect()
    }

    fn drawn(root: &Path, with_rule: bool) -> (Option<usize>, Vec<String>) {
        let library = crate::model_library::ParsedModels::load(root).into_item_library();
        let renderer = ItemRenderer::load_with_library(root, library).unwrap();
        let stack = ItemStack::new("minecraft:stick", 1);
        let rule = renderer
            .cit
            .as_ref()
            .filter(|_| with_rule)
            .and_then(|cit| cit.rules.select(Kind::Item, &stack, Hand::Main, 0));
        let state = renderer.resolve_with_rule(
            &stack_view(&stack),
            DisplayContext::Gui,
            None,
            None,
            0,
            &NoEnv,
            rule,
        );
        (rule, sprites(&state))
    }

    #[test]
    fn an_item_rule_swaps_the_texture_of_the_model_it_matches() {
        let root = pack("swap", Some("type=item\nitems=stick\ntexture=blade\n"));
        let (rule, with) = drawn(&root, true);
        let (_, without) = drawn(&root, false);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(rule, Some(0));
        assert_eq!(without, ["item/stick"]);
        assert_eq!(with, ["horizon_cit:minecraft/optifine/cit/blade"]);
    }

    #[test]
    fn a_pack_without_rules_loads_no_cit_models() {
        let root = pack("none", None);
        let library = crate::model_library::ParsedModels::load(&root).into_item_library();
        let renderer = ItemRenderer::load_with_library(&root, library).unwrap();
        let _ = fs::remove_dir_all(&root);
        assert!(renderer.cit.is_none());
    }

    #[test]
    fn max_damage_is_the_stacks_component_else_the_items() {
        let with = |tag: Option<Tag>| {
            let mut stack = ItemStack::new("minecraft:bow", 1);
            if let Some(tag) = tag {
                stack
                    .data_mut()
                    .set_other("minecraft:max_damage", Some(tag));
            }
            stack_max_damage(&stack, 384)
        };
        assert_eq!(with(Some(Tag::Int(20))), 20);
        assert_eq!(with(Some(Tag::Int(-1))), 384);
        assert_eq!(with(None), 384);
    }
}
