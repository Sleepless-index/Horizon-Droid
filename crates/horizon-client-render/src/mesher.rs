//! Section meshing on worker threads. Faces follow the baked blockstate models
//! with vanilla's neighbour culling; vertex light and colour follow
//! `ModelBlockRenderer`/`BlockModelLighter` (smooth light, ambient occlusion,
//! cardinal shading, tint sources, block offsets; see `lighting`). Fluids
//! follow `FluidRenderer` (see `fluid`).
mod fluid;
mod leaf_culling;
mod lighting;
mod sides;
use crate::{
    assets::{Assets, RenderAssets},
    biome::{BiomeInfo, Biomes},
    blocks::{BlockFacts, RenderShape},
    chunk::{Chunk, MIN_Y},
    connected::{Pick, TileLayer},
    graphics::LeafCullingMode,
    models::catalog::BakedFace,
};
use horizon_assets::model::Direction as ModelDirection;
use horizon_core::{
    biome::BiomeZoom, geometry::Direction, position::BlockPos, random::position_seed,
};
use horizon_optifine::ctm::connect::{Axes as CtmAxes, Face as CtmFace};
use horizon_polytone::{
    Modifiers,
    block_modifiers::{BlockModifier, BlockOffset, BlockRenderType},
    colormaps::{Colormaps, SampleContext},
    tint::ColorSource,
};
use horizon_world::{
    block_render::FaceVisibility,
    fluid::{FluidKind, FluidState},
    registry::{BlockRegistry, BlockStateId},
};
pub use sides::{Part, Sides, group_parts};
use std::sync::Arc;

/// An entity, item and effect vertex (the entity pipelines), with a face
/// normal for `entity.wgsl`'s directional light.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub layer: u32,
    /// RGBA8: tint multiplied by directional shade and ambient occlusion.
    pub color: u32,
    /// Smooth light, 16x fixed point: sky in bits 0..8, block in bits 8..16.
    pub light: u32,
    /// RGBA8_SNORM face normal; w = -127 for two-sided lighting, 0 to keep baked/unlit colour,
    /// [`CULL_BACK`] to keep it and also drop back-facing pixels.
    pub normal: [i8; 4],
    /// The `GLINT_TEXTURING` atlas UV for a foil item quad; zero elsewhere.
    pub glint_uv: [f32; 2],
}
/// `Vertex::normal` of a baked-colour quad of an `entitySolid` model: the render type culls
/// back faces, which the entity pipelines here do not, so `entity.wgsl` discards them.
pub const CULL_BACK: [i8; 4] = [0, 0, 0, 1];
/// A section vertex: vanilla's `DefaultVertexFormat.BLOCK` (position, colour,
/// UV0, UV2) with the sprite's array layer beside the light, in 24 bytes
/// rather than vanilla's 28: the UV is fixed point, which holds model UVs
/// (multiples of 1/16 and their halves) exactly. The position stays a float:
/// fixed point would move the edges of offset plants and rotated elements by
/// a fraction of a pixel. Terrain has no normal: `ModelBlockRenderer` bakes
/// the face shade into the colour and `terrain.vsh` only multiplies it by the
/// lightmap.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TerrainVertex {
    /// Section-relative position.
    pub pos: [f32; 3],
    /// UV within the sprite, `UV_STEPS` per unit (`TerrainVertex::new`,
    /// `terrain.wgsl`'s `terrain_uv`).
    pub(crate) uv: [u16; 2],
    /// Sprite array layer, with `OPAQUE_LAYER` for opaque leaves and quads over opaque texels.
    pub layer: u16,
    /// Smooth light, 16x fixed point: sky in the low byte, block in the high one.
    pub light: u16,
    /// RGBA8: tint multiplied by directional shade and ambient occlusion.
    pub color: u32,
}
/// Fixed-point steps per unit of `TerrainVertex` UVs, which span `[0, 2)`.
pub const UV_STEPS: f32 = 32768.0;
/// Fixed-point steps per block of distant-terrain UVs (`TerrainVertex::tiled`),
/// which span `[0, 2048)`: merged faces repeat their sprite once per block.
pub const TILED_UV_STEPS: f32 = 32.0;
impl TerrainVertex {
    pub fn new(pos: [f32; 3], uv: [f32; 2], layer: u16, color: u32, light: u16) -> Self {
        Self {
            pos,
            uv: uv.map(|v| (v * UV_STEPS).round().clamp(0.0, f32::from(u16::MAX)) as u16),
            layer,
            light,
            color,
        }
    }
    /// A vertex of a merged distant-terrain face, its UV in blocks from the
    /// face's corner. Drawn with an instance UV scale of `1 / TILED_UV_STEPS`.
    pub fn tiled(pos: [f32; 3], uv: [f32; 2], layer: u16, color: u32, light: u16) -> Self {
        Self {
            pos,
            uv: uv.map(|v| (v * TILED_UV_STEPS).round().clamp(0.0, f32::from(u16::MAX)) as u16),
            layer,
            light,
            color,
        }
    }
    /// The UV the GPU samples.
    pub fn uv(&self) -> [f32; 2] {
        self.uv.map(|v| f32::from(v) / UV_STEPS)
    }
}
#[cfg(test)]
mod vertex_tests {
    use super::TerrainVertex;
    #[test]
    fn model_uvs_pack_exactly() {
        for i in 0..=32 {
            let u = i as f32 / 32.0;
            let v = TerrainVertex::new([0.0; 3], [u, 1.0 - u], 0, 0, 0);
            assert_eq!(v.uv(), [u, 1.0 - u]);
        }
    }
    #[test]
    fn other_uvs_round_within_a_step() {
        // A flowing fluid's rotated UV.
        let uv = [0.5 + 0.25 * 0.3f32.sin(), 0.5 - 0.25 * 0.3f32.cos()];
        let packed = TerrainVertex::new([0.0; 3], uv, 0, 0, 0).uv();
        for (a, b) in packed.iter().zip(uv) {
            assert!((a - b).abs() <= 0.5 / 32768.0, "{a} {b}");
        }
    }
    #[test]
    fn emission_keeps_the_colour_and_the_free_bits() {
        let rgb = super::pack_rgb([0x12, 0x34, 0x56]);
        assert_eq!(super::emitting(rgb, 0), rgb);
        assert_eq!(super::emitting(rgb, super::INCANDESCENT), 0xFD56_3412);
        assert_eq!(super::emitting(rgb, super::VERY_BRIGHT), 0xFB56_3412);
        assert_eq!(super::emitting(rgb, super::LOW | super::WHOLE), 0xFA56_3412);
        assert_eq!(super::emitting(rgb, super::WHOLE), rgb);
        assert_eq!(
            super::emitting(rgb, super::VERY_BRIGHT) | super::EMISSION_BITS,
            rgb
        );
    }
    #[test]
    fn light_sources_shine_by_kind_not_light_level() {
        use super::{BRIGHT, INCANDESCENT, LOW, WHOLE, hdr_tier};
        assert_eq!(hdr_tier("glowstone", 15), BRIGHT);
        // A candle's flame is a particle: the block keeps only its wick.
        assert_eq!(hdr_tier("torch", 14), INCANDESCENT);
        assert_eq!(hdr_tier("red_candle", 3), LOW);
        assert_eq!(hdr_tier("glow_lichen", 7), 0);
        assert_eq!(hdr_tier("stone", 0), 0);
        assert_eq!(hdr_tier("ochre_froglight", 15), LOW | WHOLE);
        assert_eq!(hdr_tier("lava", 15), INCANDESCENT | WHOLE);
        assert_eq!(hdr_tier("red_candle_cake", 3), 0);
        assert_eq!(hdr_tier("respawn_anchor", 3), INCANDESCENT);
        assert_eq!(hdr_tier("waxed_copper_bulb", 15), LOW);
        assert_eq!(hdr_tier("sea_pickle", 15), 0);
        // Unlisted ones by their light level.
        assert_eq!(hdr_tier("vault", 12), INCANDESCENT);
        assert_eq!(hdr_tier("sculk_sensor", 1), LOW);
    }
    #[test]
    fn fluid_faces_keep_the_colour_and_the_emission() {
        let lit = super::emitting(super::pack_rgb([0x12, 0x34, 0x56]), super::INCANDESCENT);
        assert_eq!(super::fluid_face(lit, 0), 0x8D56_3412);
        assert_eq!(super::fluid_face(lit, 5), 0xDD56_3412);
        // Another face replaces the first.
        assert_eq!(super::fluid_face(super::fluid_face(lit, 5), 1), 0x9D56_3412);
    }
    /// What `gfx/native_material.rs` reads back from the colour's alpha byte: the face of a
    /// fluid quad, and the HDR tier.
    fn decoded(color: u32) -> (Option<u32>, u32) {
        let flags = color >> 24;
        let high = flags >> 4;
        let fluid = high >= 8 && (high & 7) < 6;
        (fluid.then_some(high & 7), 15 - (flags & 15))
    }
    #[test]
    fn the_material_stage_reads_back_what_the_mesher_encodes() {
        let rgb = super::pack_rgb([0x12, 0x34, 0x56]);
        for tier in 0..=super::VERY_BRIGHT {
            let lit = super::emitting(rgb, tier);
            assert_eq!(decoded(lit), (None, u32::from(tier)));
            for face in 0..6 {
                assert_eq!(
                    decoded(super::fluid_face(lit, face)),
                    (Some(face as u32), u32::from(tier))
                );
            }
        }
    }
}

#[cfg(test)]
mod section_mesh_tests {
    use super::*;

    #[test]
    fn compute_bounds_empty_solid_and_translucent() {
        let mut mesh = SectionMesh::default();
        assert_eq!(mesh.compute_bounds(), None);

        let v1 = TerrainVertex::new([1.0, 2.0, 3.0], [0.0, 0.0], 0, 0, 0);
        let v2 = TerrainVertex::new([4.0, 5.0, 6.0], [0.0, 0.0], 0, 0, 0);
        mesh.solid.push(v1);
        mesh.solid.push(v2);

        let pad = glam::Vec3::splat(SectionMesh::BOUNDS_PAD);
        assert_eq!(
            mesh.compute_bounds(),
            Some([
                glam::Vec3::new(1.0, 2.0, 3.0) - pad,
                glam::Vec3::new(4.0, 5.0, 6.0) + pad,
            ])
        );

        let v3 = TerrainVertex::new([0.5, 7.0, 8.0], [0.0, 0.0], 0, 0, 0);
        mesh.translucent.push(v3);
        assert_eq!(
            mesh.compute_bounds(),
            Some([
                glam::Vec3::new(0.5, 2.0, 3.0) - pad,
                glam::Vec3::new(4.0, 7.0, 8.0) + pad,
            ])
        );
    }
}
pub struct SectionMesh {
    pub solid: Vec<TerrainVertex>,
    /// The buckets `solid` is sorted in by the side its quads face: empty
    /// until `sort_solid`, which the meshing workers call; `solid` is in
    /// model order before.
    pub sides: Sides,
    pub translucent: Vec<TerrainVertex>,
    /// VisGraph: bit `a * 6 + b` is set when faces `a` and `b` (Direction
    /// order) are connected through non-opaque blocks.
    pub visibility: u64,
    /// Blocks with a block-entity renderer (world position, state id), drawn
    /// each frame by `block_entity_render` like vanilla's per-section
    /// `SectionCompiler.Results.blockEntities`.
    pub block_entities: Vec<([i32; 3], u32)>,
    /// Blocks that give off light (world position, state id), for the colour of block light
    /// Horizon's shader packs read (`gfx::block_light`).
    pub lights: Vec<([i32; 3], u32)>,
    /// Sprite layers emitted while building this mesh. Kept distinct before
    /// upload so the renderer does not rescan every terrain vertex.
    pub sprite_layers: Vec<u16>,
    /// Axis-aligned bounding box [min, max] of actual terrain mesh vertices in section-local space [0, 16].
    pub bounds: Option<[glam::Vec3; 2]>,
    /// A far mesh was clipped around finer tiles or resident chunks. Keep
    /// the previous GPU mesh while its replacements fade in.
    pub keep: bool,
}
impl Default for SectionMesh {
    fn default() -> Self {
        Self {
            solid: Vec::new(),
            sides: Sides::default(),
            translucent: Vec::new(),
            visibility: ALL_VISIBLE,
            block_entities: Vec::new(),
            lights: Vec::new(),
            sprite_layers: Vec::new(),
            bounds: None,
            keep: false,
        }
    }
}
impl SectionMesh {
    /// Record a sprite layer used by a quad. Opaque is a vertex-only flag and
    /// is removed here so the renderer can compare the actual atlas layer.
    pub fn note_sprite_layer(&mut self, layer: u16) {
        let layer = layer & !crate::mesher::OPAQUE_LAYER;
        if !self.sprite_layers.contains(&layer) {
            self.sprite_layers.push(layer);
        }
    }
    /// Finish the compact layer list after meshing has emitted all faces.
    pub fn finish_sprite_layers(&mut self) {
        self.sprite_layers.sort_unstable();
        self.sprite_layers.dedup();
    }

    /// Padding applied to mesh vertex bounds to prevent clipping at the frustum
    /// boundary when shader packs with vertex displacement (e.g. waving foliage, water) are active.
    pub const BOUNDS_PAD: f32 = 0.5;

    /// Retain geometry capacity after an upload, but none of its old contents.
    pub(crate) fn clear(&mut self) {
        self.solid.clear();
        self.translucent.clear();
        self.block_entities.clear();
        self.lights.clear();
        self.sprite_layers.clear();
        self.sides = Sides::default();
        self.visibility = ALL_VISIBLE;
        self.bounds = None;
        self.keep = false;
    }
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.solid.capacity() * std::mem::size_of::<TerrainVertex>()
            + self.translucent.capacity() * std::mem::size_of::<TerrainVertex>()
            + self.block_entities.capacity() * std::mem::size_of::<([i32; 3], u32)>()
            + self.lights.capacity() * std::mem::size_of::<([i32; 3], u32)>()
            + self.sprite_layers.capacity() * std::mem::size_of::<u16>()
    }
    /// Sorts the solid quads by the side they face, for the renderer to
    /// leave out those facing away from the eye (`sides`).
    pub fn sort_solid(&mut self) {
        self.sides = sides::sort(&mut self.solid);
        self.bounds = self.compute_bounds();
    }

    /// Computes the tight axis-aligned bounding box [min, max] of actual terrain geometry vertices.
    pub fn compute_bounds(&self) -> Option<[glam::Vec3; 2]> {
        if self.solid.is_empty() && self.translucent.is_empty() {
            return None;
        }
        let mut min = glam::Vec3::splat(f32::INFINITY);
        let mut max = glam::Vec3::splat(f32::NEG_INFINITY);
        for v in &self.solid {
            let p = glam::Vec3::from(v.pos);
            min = min.min(p);
            max = max.max(p);
        }
        for v in &self.translucent {
            let p = glam::Vec3::from(v.pos);
            min = min.min(p);
            max = max.max(p);
        }
        let pad = glam::Vec3::splat(Self::BOUNDS_PAD);
        Some([min - pad, max + pad])
    }
}
pub const ALL_VISIBLE: u64 = (1 << 36) - 1;
/// VisGraph.resolve: flood fill non-opaque cells and connect the faces each region touches.
#[cfg(test)]
fn visibility(pad: &Padded, info: &[Info]) -> u64 {
    visibility_reusing(pad, info, &mut Vec::new())
}
fn visibility_reusing(pad: &Padded, info: &[Info], stack: &mut Vec<usize>) -> u64 {
    // The all-visible shortcut can leave a partially filled stack behind.
    stack.clear();
    // Opaque cells are already visited: resolve each state's opacity once,
    // then reuse this map for the flood fill and the uniform-section shortcuts.
    let mut seen = [false; 4096];
    let mut opaque_count = 0;
    for y in 0..16 {
        for z in 0..16 {
            let row = pi(0, y, z);
            for x in 0..16 {
                let opaque = info[pad.blocks[row + x] as usize].solid;
                seen[(y as usize) << 8 | (z as usize) << 4 | x] = opaque;
                opaque_count += usize::from(opaque);
            }
        }
    }
    if opaque_count == 0 {
        return ALL_VISIBLE;
    }
    if opaque_count == 4096 {
        return 0;
    }
    let mut result = 0u64;
    for start in 0..4096usize {
        if seen[start] {
            continue;
        }
        let mut faces = 0u8;
        seen[start] = true;
        stack.push(start);
        while let Some(c) = stack.pop() {
            let (x, y, z) = ((c & 15) as i32, (c >> 8) as i32, ((c >> 4) & 15) as i32);
            if y == 0 {
                faces |= 1 << 0;
            }
            if y == 15 {
                faces |= 1 << 1;
            }
            if z == 0 {
                faces |= 1 << 2;
            }
            if z == 15 {
                faces |= 1 << 3;
            }
            if x == 0 {
                faces |= 1 << 4;
            }
            if x == 15 {
                faces |= 1 << 5;
            }
            // A single connected region touching all six faces sets every
            // pair (including the diagonal); unvisited cavities cannot add more.
            if faces == 0b11_1111 {
                return ALL_VISIBLE;
            }
            for (dx, dy, dz) in [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 1, 0),
                (0, -1, 0),
                (0, 0, 1),
                (0, 0, -1),
            ] {
                let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                if !(0..16).contains(&nx) || !(0..16).contains(&ny) || !(0..16).contains(&nz) {
                    continue;
                }
                let n = (ny << 8 | nz << 4 | nx) as usize;
                if !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            }
        }
        for a in 0..6 {
            if faces & (1 << a) != 0 {
                for b in 0..6 {
                    if faces & (1 << b) != 0 {
                        result |= 1 << (a * 6 + b);
                    }
                }
            }
        }
        if result == ALL_VISIBLE {
            return result;
        }
    }
    result
}
#[cfg(test)]
mod particle_tests;
#[cfg(test)]
mod visibility_tests;
#[cfg(test)]
mod custom_tint_tests {
    use super::*;

    fn png(rgb: [u8; 3]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[rgb[0], rgb[1], rgb[2], 0, 0, 0])
            .unwrap();
        out
    }

    fn pack(name: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("mesher-custom-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("assets/foo/polytone/block_modifiers");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("moss.json"),
            r#"{"colormap": {"default_color": 1, "x_axis": "TEMPERATURE", "y_axis": 0}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("moss.png"), png([200, 10, 20])).unwrap();
        root
    }

    #[test]
    fn redstone_wire_takes_a_packs_colour_per_power_and_vanillas_elsewhere() {
        let root = pack("redstone");
        std::fs::write(
            root.join("assets/foo/polytone/colors.json"),
            r##"{"redstone": {"15": "#00FF00", "0": "0x112233"}}"##,
        )
        .unwrap();
        let mut custom = CustomTints::default();
        let colors = horizon_polytone::colors::PackColors::read(&root);
        custom.redstone = std::array::from_fn(|power| colors.redstone(power as u8));
        assert_eq!(custom.redstone(15), 0x00FF00);
        assert_eq!(custom.redstone(0), 0x112233);
        assert_eq!(custom.redstone(7), redstone_color(7));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_slot_whose_colormap_reads_the_position_changes_along_the_world() {
        let root = pack("position");
        let dir = root.join("assets/foo/polytone/block_modifiers");
        std::fs::write(
            dir.join("moss.json"),
            r#"{"colormap": {"x_axis": "POS_X / 256", "y_axis": 0}}"#,
        )
        .unwrap();
        let set = BlockModifier::read(&root);
        let entry = set.resolve_index("foo:moss", &|_| false).unwrap();
        let custom = CustomTints {
            maps: Colormaps::read(&root),
            set,
            slots: vec![(entry, 0, Vec::new())],
            ..Default::default()
        };
        let at = |x| SampleContext {
            x,
            ..SampleContext::default()
        };
        assert_eq!(custom.sample(0, &at(0.0)), 0x00_0000);
        assert_eq!(custom.sample(0, &at(200.0)), 0xC8_0A14);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_slot_whose_colormap_reads_the_biome_id_changes_with_the_biome() {
        let root = pack("biome-id");
        let dir = root.join("assets/foo/polytone/block_modifiers");
        std::fs::write(
            dir.join("moss.json"),
            r#"{"colormap": {"x_axis": "biome_id", "y_axis": 0, "biome_id_mapper": {"plains": 0, "desert": 1, "texture_size": 2}}}"#,
        )
        .unwrap();
        let set = BlockModifier::read(&root);
        let entry = set.resolve_index("foo:moss", &|_| false).unwrap();
        let custom = CustomTints {
            maps: Colormaps::read(&root),
            set,
            slots: vec![(entry, 0, Vec::new())],
            ..Default::default()
        };
        let biome = |biome| SampleContext {
            biome,
            ..SampleContext::default()
        };
        assert_ne!(
            custom.sample(0, &biome("minecraft:plains")),
            custom.sample(0, &biome("minecraft:desert"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_slot_samples_its_colormap_by_the_biomes_temperature() {
        let root = pack("sample");
        let set = BlockModifier::read(&root);
        let entry = set.resolve_index("foo:moss", &|_| false).unwrap();
        let custom = CustomTints {
            maps: Colormaps::read(&root),
            set,
            slots: vec![(entry, 0, Vec::new())],
            ..Default::default()
        };
        assert_eq!(custom.len(), 1);
        let climate = |temperature, downfall| SampleContext {
            temperature,
            downfall,
            ..SampleContext::default()
        };
        assert_eq!(custom.sample(0, &climate(0.0, 0.5)), 0x00_0000);
        assert_eq!(custom.sample(0, &climate(1.0, 0.5)), 0xC8_0A14);
        assert_eq!(
            custom.default_color(0),
            custom.sample(0, &climate(0.8, 0.4))
        );
        assert_eq!(custom.sample(7, &climate(0.5, 0.5)), 0xFF_FFFF);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn property_positions_follow_each_propertys_value_order_in_the_block() {
        let block: Vec<Vec<(&str, &str)>> = ["north", "south"]
            .into_iter()
            .flat_map(|facing| {
                ["true", "false"]
                    .into_iter()
                    .map(move |powered| vec![("facing", facing), ("powered", powered)])
            })
            .collect();
        assert_eq!(property_positions(&block, 0), [(0, 2), (0, 2)]);
        assert_eq!(property_positions(&block, 3), [(1, 2), (1, 2)]);
        assert_eq!(property_positions(&block, 2), [(1, 2), (0, 2)]);
        assert!(property_positions(&block, 9).is_empty());
    }

    #[test]
    fn resolver_slots_keep_the_built_in_five_apart_from_custom_ones() {
        let slots: Vec<usize> = [
            Resolver::Grass,
            Resolver::Foliage,
            Resolver::Dry,
            Resolver::Water,
            Resolver::FlowingWater,
            Resolver::Custom(0),
            Resolver::Custom(3),
        ]
        .into_iter()
        .map(Resolver::slot)
        .collect();
        assert_eq!(slots, [0, 1, 2, 3, 4, 5, 8]);
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tint {
    None,
    Grass,
    /// `BlockTintSources.grassBlock`: grass in the world, none on its particles.
    GrassBlock,
    TallGrassUpper,
    SugarCane,
    LilyPad,
    Foliage,
    DryFoliage,
    Water,
    Constant(u32),
    Redstone(u8),
    Stem(u8),
    Custom(u16),
}
/// Per-state data the mesher needs on every block, flattened for speed.
#[derive(Clone, Copy)]
struct Info {
    /// `isSolidRender`.
    solid: bool,
    /// `isCollisionShapeFullBlock`: AO faces flush with a full block sample outside it.
    full: bool,
    /// `isLightPermeable`: diagonal AO samples are taken through such side blocks.
    permeable: bool,
    /// `getShadeBrightness` (ambient occlusion contribution).
    shade: f32,
    emission: u8,
    /// `hdr_tier`.
    tier: u8,
    /// `emissiveRendering`: drawn and sampled at full brightness.
    emissive: bool,
    fluid: FluidState,
    model: bool,
    /// The state has a block entity (candidates for block-entity renderers).
    block_entity: bool,
    tints: [Tint; 2],
    tint_count: u8,
    /// `OffsetType` as (max horizontal, max vertical): vertical 0 for XZ.
    offset: Option<(f32, f32)>,
    /// A Polytone block modifier's render type, over the model's own layer.
    render_type: Option<BlockRenderType>,
    /// A Polytone block modifier's break particles: bit 0 turns them off, bit 1 leaves them untinted.
    break_particles: u8,
    /// `isSolid()` (legacy), for fluid corner heights.
    legacy_solid: bool,
    /// `HalfTransparentBlock`/`LeavesBlock`: water sides show the overlay sprite.
    overlay: bool,
    /// `LeavesBlock`: with opaque leaves the faces between two leaf blocks are skipped.
    leaves: bool,
    /// A glass pane: connected-texture tiles take the cube's UVs on it (OptiFine's pane models
    /// drop vanilla's mirrored faces).
    pane: bool,
    /// A full opaque cube: `RenderShape::Model`, `can_occlude`, `solid_render`
    /// and a full collision shape. The only block leaf culling treats as solid.
    opaque_cube: bool,
    blocks_flow: bool,
    ice: bool,
    sturdy: u8,
    /// Occlusion face per direction: 0 empty, 1 the full-block singleton, 2 partial.
    face: [u8; 6],
    /// Height from the bottom over which face `d`, flush with the `d` side, covers
    /// the full width (vertical faces: 1 when the whole square is covered).
    cover: [f32; 6],
}
/// Derived per-state facts, exposed for the section-mesh parity gate.
#[derive(Clone, Copy, Debug)]
pub struct MeshFacts {
    pub shade: f32,
    pub emissive: bool,
    pub legacy_solid: bool,
    pub light_permeable: bool,
    pub solid_render: bool,
    pub full_collision: bool,
    pub emission: u8,
    pub overlay: bool,
    pub tint_sources: u8,
}
pub struct MeshTables {
    info: Vec<Info>,
    pub visibility: FaceVisibility,
    water_still: u16,
    water_flow: u16,
    water_overlay: u16,
    lava_still: u16,
    lava_flow: u16,
    animated_layers: Vec<bool>,
    custom: CustomTints,
    lava_tint: [u32; 2],
}
#[derive(Default)]
struct CustomTints {
    maps: Colormaps,
    set: Modifiers<BlockModifier>,
    slots: Vec<(usize, i32, Vec<(u32, u32)>)>,
    redstone: [Option<u32>; 16],
}
fn property_positions(block: &[Vec<(&str, &str)>], own: usize) -> Vec<(u32, u32)> {
    let Some(state) = block.get(own) else {
        return Vec::new();
    };
    state
        .iter()
        .map(|(name, value)| {
            let mut seen: Vec<&str> = Vec::new();
            for other in block {
                if let Some((_, v)) = other.iter().find(|(n, _)| n == name) {
                    if !seen.contains(v) {
                        seen.push(v);
                    }
                }
            }
            let position = seen.iter().position(|v| v == value).unwrap_or(0);
            (position as u32, seen.len() as u32)
        })
        .collect()
}

fn state_property_positions(registry: &BlockRegistry, id: BlockStateId) -> Vec<(u32, u32)> {
    let Some(state) = registry.state(id) else {
        return Vec::new();
    };
    let same = |at: u32| registry.state(BlockStateId(at)).is_some_and(|s| s.name == state.name);
    let mut first = id.0;
    while first > 0 && same(first - 1) {
        first -= 1;
    }
    let mut last = id.0;
    while same(last + 1) {
        last += 1;
    }
    let block: Vec<Vec<(&str, &str)>> = (first..=last)
        .filter_map(|at| registry.state(BlockStateId(at)))
        .map(|s| {
            s.properties
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect()
        })
        .collect();
    property_positions(&block, (id.0 - first) as usize)
}

impl CustomTints {
    fn redstone(&self, power: u8) -> u32 {
        self.redstone
            .get(usize::from(power))
            .copied()
            .flatten()
            .map_or_else(|| redstone_color(power), |color| color & 0xFF_FFFF)
    }
    fn len(&self) -> usize {
        self.slots.len()
    }
    fn sample(&self, slot: u16, at: &SampleContext) -> u32 {
        let Some((entry, index, state)) = self.slots.get(usize::from(slot)) else {
            return 0xFF_FFFF;
        };
        let at = SampleContext { state, ..*at };
        self.set
            .get(*entry)
            .and_then(|modifier| modifier.tint.as_ref())
            .and_then(|tint| tint.color(*index, &self.maps, &at))
            .map_or(0xFF_FFFF, |color| color & 0xFF_FFFF)
    }
    fn color(&self, slot: u16, biome: &BiomeInfo, index: u16, [x, y, z]: [i32; 3]) -> u32 {
        self.sample(
            slot,
            &SampleContext {
                x: f64::from(x),
                y: f64::from(y),
                z: f64::from(z),
                temperature: f64::from(biome.temperature),
                downfall: f64::from(biome.downfall),
                biome: &biome.name,
                biome_index: u32::from(index),
                item_damage: 0.0,
                state: &[],
            },
        )
    }
    fn default_color(&self, slot: u16) -> u32 {
        self.sample(
            slot,
            &SampleContext {
                temperature: 0.8,
                downfall: 0.4,
                ..SampleContext::default()
            },
        )
    }
}
fn stem_color(age: u8) -> u32 {
    let a = u32::from(age);
    (a * 32) << 16 | (255 - a * 8) << 8 | (a * 4)
}
fn redstone_color(power: u8) -> u32 {
    // RedstoneWireBlock.COLORS
    let f = f32::from(power) / 15.0;
    let r = f * 0.6 + if f > 0.0 { 0.4 } else { 0.3 };
    let g = (f * f * 0.7 - 0.5).clamp(0.0, 1.0);
    let b = (f * f * 0.6 - 0.7).clamp(0.0, 1.0);
    ((r * 255.0) as u32) << 16 | ((g * 255.0) as u32) << 8 | (b * 255.0) as u32
}
impl MeshTables {
    /// Whether `state`'s terrain particles spawn (`spawn_particles_on_break`) and take its tint
    /// (`tinted_breaking_particles`), as a Polytone block modifier set them.
    pub fn break_particles(&self, state: BlockStateId) -> (bool, bool) {
        let flags = self
            .info
            .get(state.0 as usize)
            .map_or(0, |info| info.break_particles);
        (flags & 1 == 0, flags & 2 == 0)
    }
    pub fn apply_polytone_colors(&mut self, root: &std::path::Path) {
        let colors = horizon_polytone::colors::PackColors::read(root);
        self.custom.redstone = std::array::from_fn(|power| colors.redstone(power as u8));
    }
    pub fn apply_polytone_fluid_tints(&mut self, root: &std::path::Path) {
        let [still, flowing] = horizon_polytone::fluid_modifiers::lava_colors(root);
        self.lava_tint = [still.unwrap_or(0xFF_FFFF), flowing.unwrap_or(0xFF_FFFF)];
    }
    pub fn lava_tint(&self, kind: FluidKind) -> u32 {
        match kind {
            FluidKind::Lava => self.lava_tint[0],
            FluidKind::FlowingLava => self.lava_tint[1],
            _ => 0xFF_FFFF,
        }
    }
    pub fn apply_polytone_block_tints(
        &mut self,
        facts: &BlockFacts,
        root: &std::path::Path,
        registry: &BlockRegistry,
        block_in_tag: &dyn Fn(&str, &str) -> bool,
    ) {
        horizon_client_core::pack_colors::set_map_colors(Default::default());
        let set = BlockModifier::read(root);
        if set.is_empty() {
            return;
        }
        let maps = Colormaps::read(root);
        let mut map_colors = std::collections::HashMap::new();
        let mut slots: Vec<(usize, i32, Vec<(u32, u32)>)> = Vec::new();
        let mut warned = std::collections::HashSet::new();
        for (id, state) in facts.states.iter().enumerate() {
            let name = if state.name.contains(':') {
                state.name.to_string()
            } else {
                format!("minecraft:{}", state.name)
            };
            let Some(entry) = set.resolve_index(&name, &|tag| block_in_tag(tag, &name)) else {
                continue;
            };
            let Some(modifier) = set.get(entry) else {
                continue;
            };
            if let Some(color) = modifier
                .map_color
                .as_deref()
                .and_then(horizon_client_core::pack_colors::map_color_id)
            {
                map_colors.insert(id as u32, color);
            }
            let Some(info) = self.info.get_mut(id) else {
                continue;
            };
            if let Some(can_occlude) = modifier.can_occlude {
                let state_id = BlockStateId(id as u32);
                if self.visibility.set_can_occlude(state_id, can_occlude) {
                    info.solid = self.visibility.is_solid_render(state_id);
                    info.permeable = !info.solid || state.dampening == 0;
                    for d in Direction::ALL {
                        if let Some((face_id, shape)) = self.visibility.occlusion_face(state_id, d)
                        {
                            info.face[d as usize] = face_id.min(2) as u8;
                            info.cover[d as usize] = fluid::coverage(shape, d);
                        }
                    }
                }
            }
            if modifier.spawn_particles_on_break == Some(false) {
                info.break_particles |= 1;
            }
            if modifier.tinted_breaking_particles == Some(false) {
                info.break_particles |= 2;
            }
            if let Some(render_type) = modifier.render_type {
                info.render_type = Some(render_type);
            }
            if let Some(offset) = modifier.offset {
                info.offset = offset_limits(offset);
            }
            let Some(tint) = modifier.tint.as_ref() else {
                continue;
            };
            for index in 0..2i32 {
                let replacement = match tint.source(index) {
                    None => continue,
                    Some(ColorSource::Flat(color)) => Tint::Constant(color & 0xFF_FFFF),
                    Some(source) if source.resolves(&maps) => {
                        let state_props = if source.uses_state(&maps) {
                            state_property_positions(registry, BlockStateId(id as u32))
                        } else {
                            Vec::new()
                        };
                        let key = (entry, index, state_props);
                        let slot = match slots.iter().position(|s| *s == key) {
                            Some(slot) => slot,
                            None => {
                                slots.push(key);
                                slots.len() - 1
                            }
                        };
                        let Ok(slot) = u16::try_from(slot) else {
                            continue;
                        };
                        Tint::Custom(slot)
                    }
                    Some(_) => {
                        if warned.insert(name.clone()) {
                            log::warn!(
                                "block_modifiers: the colormap of {name} is missing, so its tint isn't applied"
                            );
                        }
                        continue;
                    }
                };
                info.tints[index as usize] = replacement;
                info.tint_count = info.tint_count.max(index as u8 + 1);
            }
        }
        horizon_client_core::pack_colors::set_map_colors(map_colors);
        self.custom = CustomTints {
            maps,
            set,
            slots,
            redstone: self.custom.redstone,
        };
    }
    pub fn new(
        assets: &Assets,
        render: &RenderAssets,
        facts: &BlockFacts,
        visibility: FaceVisibility,
    ) -> crate::Result<Self> {
        // Terrain vertices keep the sprite layer below `OPAQUE_LAYER`.
        let layers = render.sprite_layers.values().max().map_or(0, |l| l + 1);
        if layers > u32::from(OPAQUE_LAYER) {
            return Err(
                format!("{layers} block sprites, terrain vertices index {OPAQUE_LAYER}").into(),
            );
        }
        let layer = |name: &str| -> crate::Result<u16> {
            render
                .sprite_layers
                .get(name)
                .map(|&l| l as u16)
                .ok_or_else(|| format!("missing fluid sprite {name}").into())
        };
        let max_animated = render.animations.iter().map(|a| a.layer).max().unwrap_or(0);
        let mut animated_layers = vec![false; max_animated as usize + 1];
        for animation in &render.animations {
            animated_layers[animation.layer as usize] = true;
        }
        let mut covers = std::collections::HashMap::new();
        let mut info = Vec::with_capacity(facts.states.len());
        for (id, s) in facts.states.iter().enumerate() {
            let state = assets
                .registry
                .state(BlockStateId(id as u32))
                .ok_or("missing registry state")?;
            let props = &state.properties;
            let prop = |k: &str| -> u8 { props.get(k).and_then(|v| v.parse().ok()).unwrap_or(0) };
            let name = s.name.strip_prefix("minecraft:").unwrap_or(&s.name);
            // BlockColors.createDefault: tint sources by block.
            let (tints, tint_count) = match name {
                "large_fern" | "tall_grass" => {
                    if props.get("half").map(String::as_str) == Some("upper") {
                        ([Tint::TallGrassUpper; 2], 1)
                    } else {
                        ([Tint::Grass; 2], 1)
                    }
                }
                "fern" | "short_grass" | "potted_fern" | "bush" => ([Tint::Grass; 2], 1),
                "grass_block" => ([Tint::GrassBlock; 2], 1),
                "sugar_cane" => ([Tint::SugarCane; 2], 1),
                "pink_petals" | "wildflowers" => ([Tint::None, Tint::Grass], 2),
                "spruce_leaves" => ([Tint::Constant(0x61_9961); 2], 1),
                "birch_leaves" => ([Tint::Constant(0x80_A755); 2], 1),
                "oak_leaves" | "jungle_leaves" | "acacia_leaves" | "dark_oak_leaves" | "vine"
                | "mangrove_leaves" => ([Tint::Foliage; 2], 1),
                "leaf_litter" => ([Tint::DryFoliage; 2], 1),
                "water_cauldron" => ([Tint::Water; 2], 1),
                // Their in-world colour is the particle-only source's -1.
                "water" | "bubble_column" => ([Tint::None; 2], 1),
                "redstone_wire" => ([Tint::Redstone(prop("power")); 2], 1),
                "attached_melon_stem" | "attached_pumpkin_stem" => {
                    ([Tint::Constant(0xE0_C71C); 2], 1)
                }
                "melon_stem" | "pumpkin_stem" => ([Tint::Stem(prop("age")); 2], 1),
                "lily_pad" => ([Tint::LilyPad; 2], 1),
                _ => ([Tint::None; 2], 0),
            };
            // getShadeBrightness overrides; the default is 0.2 for full collision shapes.
            let overrides = [
                "TransparentBlock",
                "BarrierBlock",
                "LightBlock",
                "StructureVoidBlock",
            ];
            let shade = if overrides.iter().any(|c| s.has_class(c)) {
                1.0
            } else if s.has_class("SoulSandBlock") || s.has_class("MudBlock") {
                0.2
            } else if s.has_class("SnowLayerBlock") {
                if prop("layers") == 8 { 0.2 } else { 1.0 }
            } else if s.full_collision {
                0.2
            } else {
                1.0
            };
            let emissive = name == "magma_block"
                || (matches!(name, "sculk_sensor" | "calibrated_sculk_sensor")
                    && props.get("sculk_sensor_phase").map(String::as_str) == Some("active"));
            // OffsetType.XZ/XYZ with getMaxHorizontalOffset/getMaxVerticalOffset.
            let offset = s.random_offset.then(|| {
                let horizontal = if s.has_class("SpeleothemBlock") {
                    0.125
                } else {
                    0.25
                };
                let vertical = match name {
                    "small_dripleaf" => 0.1,
                    "short_grass" | "fern" | "short_dry_grass" | "tall_dry_grass" => 0.2,
                    _ => 0.0,
                };
                (horizontal, vertical)
            });
            let mut face = [0u8; 6];
            let mut cover = [0f32; 6];
            // A server's visibility knows no state (`FaceVisibility::empty`):
            // it meshes no fluid, so these stay unset.
            for d in Direction::ALL
                .into_iter()
                .filter(|_| !visibility.is_empty())
            {
                let (face_id, shape) = visibility
                    .occlusion_face(BlockStateId(id as u32), d)
                    .ok_or("missing occlusion face")?;
                face[d as usize] = face_id.min(2) as u8;
                cover[d as usize] = *covers
                    .entry((face_id, d as u8))
                    .or_insert_with(|| fluid::coverage(shape, d));
            }
            info.push(Info {
                solid: s.solid_render,
                full: s.full_collision,
                permeable: !s.solid_render || s.dampening == 0,
                shade,
                emission: s.emission,
                tier: hdr_tier(name, s.emission),
                emissive,
                fluid: FluidState::from_block(state)?,
                model: s.render_shape == RenderShape::Model,
                block_entity: s.block_entity,
                tints,
                tint_count,
                offset,
                render_type: None,
                break_particles: 0,
                legacy_solid: s.legacy_solid,
                overlay: s.has_class("HalfTransparentBlock") || s.has_class("LeavesBlock"),
                leaves: s.has_class("LeavesBlock"),
                pane: s.has_class("IronBarsBlock") && name.ends_with("glass_pane"),
                opaque_cube: leaf_culling::opaque_cube(
                    s.render_shape,
                    s.can_occlude,
                    s.solid_render,
                    s.full_collision,
                ),
                blocks_flow: assets.blocks_fluid_flow.contains(&*s.name),
                ice: s.has_class("IceBlock"),
                sturdy: s.sturdy_full,
                face,
                cover,
            });
        }
        Ok(Self {
            info,
            visibility,
            water_still: layer("minecraft:block/water_still")?,
            water_flow: layer("minecraft:block/water_flow")?,
            water_overlay: layer("minecraft:block/water_overlay")?,
            lava_still: layer("minecraft:block/lava_still")?,
            lava_flow: layer("minecraft:block/lava_flow")?,
            animated_layers,
            custom: CustomTints::default(),
            lava_tint: [0xFF_FFFF; 2],
        })
    }
    /// Whether a terrain sprite layer has an animated clip.
    pub fn is_animated(&self, layer: u16) -> bool {
        self.animated_layers
            .get(layer as usize)
            .copied()
            .unwrap_or(false)
    }
    pub fn facts(&self, state: BlockStateId) -> Option<MeshFacts> {
        let i = self.info.get(state.0 as usize)?;
        Some(MeshFacts {
            shade: i.shade,
            emissive: i.emissive,
            legacy_solid: i.legacy_solid,
            light_permeable: i.permeable,
            solid_render: i.solid,
            full_collision: i.full,
            emission: i.emission,
            overlay: i.overlay,
            tint_sources: i.tint_count,
        })
    }
    /// Whether `state` is a full opaque cube: the only block leaf culling
    /// treats as a solid neighbour. Glass, fluids, slabs, stairs and models
    /// that only partly fill their block are not.
    pub fn opaque_cube(&self, state: BlockStateId) -> bool {
        self.info
            .get(state.0 as usize)
            .is_some_and(|i| i.opaque_cube)
    }
    /// `BlockTintSource.color(state)`: block-model colour without a level.
    /// `grass` is `GrassColor.getDefaultColor()` from the active pack's colormap.
    /// Untinted faces, blank sources and invalid tint indices return `None`.
    pub fn default_tint(&self, state: BlockStateId, index: i32, grass: u32) -> Option<u32> {
        let info = self.info.get(state.0 as usize)?;
        if index < 0 || index >= i32::from(info.tint_count) {
            return None;
        }
        Some(match info.tints[index as usize] {
            Tint::None | Tint::SugarCane | Tint::Water => return None,
            Tint::Grass | Tint::GrassBlock | Tint::TallGrassUpper => grass & 0xFF_FFFF,
            Tint::Foliage => 0x48_B518,
            Tint::DryFoliage => 0x5C_3C32,
            Tint::LilyPad => 0x71_C35C,
            Tint::Constant(c) => c,
            Tint::Redstone(p) => self.custom.redstone(p),
            Tint::Stem(age) => stem_color(age),
            Tint::Custom(slot) => self.custom.default_color(slot),
        })
    }
    /// `TerrainParticle`'s colour: tint source 0's `colorAsTerrainParticle`,
    /// which is the in-world (biome-blended) colour except on grass blocks,
    /// whose dirt crumbs stay untinted. `None` when the state has no source.
    /// `region[dz][dx]` are the chunks around `pos`'s chunk (centre 1,1).
    pub fn terrain_particle_tint(
        &self,
        state: BlockStateId,
        pos: [i32; 3],
        region: &[[Option<&Chunk>; 3]; 3],
        biomes: &Biomes,
        zoom: BiomeZoom,
        blend_radius: i32,
    ) -> Option<u32> {
        let info = self.info.get(state.0 as usize)?;
        if info.tints[0] == Tint::GrassBlock {
            return None;
        }
        let [x, y, z] = pos;
        let origin = [x >> 4, z >> 4, y & !15];
        let mut tints = Tints::new(region, biomes, zoom, blend_radius, origin, &self.custom);
        Mesher::tint(info, 0, &mut tints, [x & 15, y & 15, z & 15])
    }
    /// `BlockColors` for each of the state's tint indices at `pos`, as the
    /// chunk mesher tints them (grass blocks included): `None` for an
    /// untinted (-1) layer. For block models drawn outside the chunk mesh.
    pub fn block_tints(
        &self,
        state: BlockStateId,
        pos: [i32; 3],
        region: &[[Option<&Chunk>; 3]; 3],
        biomes: &Biomes,
        zoom: BiomeZoom,
        blend_radius: i32,
    ) -> impl Fn(i32) -> Option<u32> + use<> {
        let sources = self.info.get(state.0 as usize).map(|info| {
            let [x, y, z] = pos;
            let origin = [x >> 4, z >> 4, y & !15];
            let mut tints = Tints::new(region, biomes, zoom, blend_radius, origin, &self.custom);
            let local = [x & 15, y & 15, z & 15];
            let colors = [0, 1].map(|i| Mesher::tint(info, i, &mut tints, local));
            (colors, i32::from(info.tint_count))
        });
        move |index| {
            let (colors, count) = sources?;
            if index < 0 || index >= count {
                return None;
            }
            colors[(index as usize).min(1)]
        }
    }
    /// `ModelBlockRenderer.tesselateFlat`'s light coords (`LightCoordsUtil`
    /// packing, the quad's own emission included) for `quad` of `state`
    /// drawn as the only block at `pos`, as `MovingBlockRenderState` gives
    /// it: `light` is the world's stored light (sky << 4 | block) at a
    /// position. For block models drawn outside the chunk mesh.
    pub fn flat_light(
        &self,
        state: BlockStateId,
        pos: [i32; 3],
        quad: &horizon_assets::bake::ModelQuad,
        light: impl Fn([i32; 3]) -> u8,
    ) -> u32 {
        let own = self.info.get(state.0 as usize);
        let full = own.is_some_and(|i| i.full);
        let at = lighting::flat_position(pos, &quad.positions, quad.facing, quad.cull, full);
        let packed = light(at);
        let coords = match own {
            Some(own) => lighting::packed_coords(own, packed),
            None => u32::from(packed & 15) << 4 | u32::from(packed >> 4) << 20,
        };
        lighting::with_emission(coords, quad.light_emission)
    }
    /// `BlockState.getOffset` for blocks with a random model offset.
    pub fn offset(&self, state: BlockStateId, x: i32, z: i32) -> Option<[f64; 3]> {
        offset(self.info.get(state.0 as usize)?, x, z)
    }
}
fn offset_limits(offset: BlockOffset) -> Option<(f32, f32)> {
    match offset {
        BlockOffset::None => None,
        BlockOffset::Xz => Some((0.25, 0.0)),
        BlockOffset::Xyz => Some((0.25, 0.2)),
    }
}
fn render_layer(
    render_type: Option<BlockRenderType>,
    model: (bool, bool, bool),
) -> (bool, bool, bool) {
    match render_type {
        None => model,
        Some(BlockRenderType::Solid) => (false, true, true),
        Some(BlockRenderType::Cutout) => (false, false, false),
        Some(BlockRenderType::Translucent) => (true, false, false),
    }
}
#[cfg(test)]
mod block_field_tests {
    use super::*;

    #[test]
    fn offset_types_set_the_most_a_block_moves() {
        assert_eq!(offset_limits(BlockOffset::None), None);
        assert_eq!(offset_limits(BlockOffset::Xz), Some((0.25, 0.0)));
        assert_eq!(offset_limits(BlockOffset::Xyz), Some((0.25, 0.2)));
    }

    #[test]
    fn a_render_type_overrides_the_models_layer_and_none_keeps_it() {
        let model = (true, false, false);
        assert_eq!(render_layer(None, model), model);
        assert_eq!(
            render_layer(Some(BlockRenderType::Solid), model),
            (false, true, true)
        );
        assert_eq!(
            render_layer(Some(BlockRenderType::Cutout), (false, true, false)),
            (false, false, false)
        );
        assert_eq!(
            render_layer(Some(BlockRenderType::Translucent), (false, true, false)),
            (true, false, false)
        );
    }
}
/// `OffsetType.XZ`/`XYZ`: a per-column jitter from `Mth.getSeed(x, 0, z)`.
fn offset(info: &Info, x: i32, z: i32) -> Option<[f64; 3]> {
    let (horizontal, vertical) = info.offset?;
    let seed = position_seed(BlockPos::new(x, 0, z));
    let nibble = |shift: u32| ((seed >> shift) & 15) as f32 / 15.0;
    let h = f64::from(horizontal);
    Some([
        ((f64::from(nibble(0)) - 0.5) * 0.5).clamp(-h, h),
        (f64::from(nibble(4)) - 1.0) * f64::from(vertical),
        ((f64::from(nibble(8)) - 0.5) * 0.5).clamp(-h, h),
    ])
}
/// Border width: smooth lighting samples up to two blocks out along a face normal.
const B: i32 = 2;
const P: usize = 16 + 2 * B as usize;
#[inline]
fn pi(x: i32, y: i32, z: i32) -> usize {
    ((y + B) as usize * P + (z + B) as usize) * P + (x + B) as usize
}
/// Blocks and light of one section plus a `B`-block border.
#[derive(Default)]
struct Padded {
    blocks: Vec<u32>,
    light: Vec<u8>,
}
impl Padded {
    #[cfg(test)]
    fn new(region: &[[Option<&Chunk>; 3]; 3], sy: i32) -> Self {
        let mut pad = Self::default();
        pad.fill(region, sy, &mut Box::new([0; 4096]));
        pad
    }
    fn fill(&mut self, region: &[[Option<&Chunk>; 3]; 3], sy: i32, own: &mut [u32; 4096]) {
        self.blocks.resize(P * P * P, 0);
        self.blocks.fill(0);
        self.light.resize(P * P * P, 0);
        let (blocks, light) = (&mut self.blocks, &mut self.light);
        let base_y = region[1][1].map_or(MIN_Y, Chunk::min_y) + sy * 16;
        // The section itself is unpacked in one pass; the border cells of the
        // neighbouring sections are read one by one.
        own.fill(0);
        let center = region[1][1].map(|c| &c.sections[sy as usize]);
        if let Some(section) = center {
            section.unpack(own);
        }
        for y in -B..16 + B {
            let wy = base_y + y;
            for z in -B..16 + B {
                for x in -B..16 + B {
                    let chunk = region[((z + 16) >> 4) as usize][((x + 16) >> 4) as usize];
                    let i = pi(x, y, z);
                    if let Some(c) = chunk {
                        blocks[i] =
                            if (0..16).contains(&x) && (0..16).contains(&y) && (0..16).contains(&z)
                            {
                                own[(y << 8 | z << 4 | x) as usize]
                            } else {
                                c.get(x & 15, wy, z & 15)
                            };
                        light[i] = c.light(x & 15, wy, z & 15);
                    } else if let Some(c) = region[1][1] {
                        // A neighbour not loaded continues this chunk's edge
                        // column. As lit air, the outermost chunks' water drew
                        // a wall toward it (fluids show both sides), a light
                        // sheet in the water where far terrain carries on.
                        // Vanilla draws no chunk without its neighbours.
                        let (ex, ez) = (x.clamp(0, 15), z.clamp(0, 15));
                        blocks[i] = c.get(ex, wy, ez);
                        light[i] = c.light(ex, wy, ez);
                    } else {
                        light[i] = 0xF0;
                    }
                }
            }
        }
    }
}
/// Per-worker temporary arrays. They never hold resource-pack references or
/// geometry still owned by the renderer, and total about 150 KiB per worker
/// (the leaf mask adds 8,000 cells, depths and a queue).
#[derive(Default)]
pub(crate) struct MeshScratch {
    padded: Padded,
    own: Option<Box<[u32; 4096]>>,
    visibility: Vec<usize>,
    leaf: leaf_culling::LeafMask,
}
#[cfg(test)]
mod leaf_culling_tests;
#[cfg(test)]
mod reuse_tests;
/// Set on a terrain vertex's sprite layer when its texture alpha must be ignored.
pub const OPAQUE_LAYER: u16 = 1 << 15;
/// The bits of `TerrainVertex::color`'s alpha byte that hold how brightly its face shines
/// in HDR output (`gfx/hdr.rs`): 15 minus the tier, plus 4 for one that shines all over
/// (`WHOLE`), so the usual 0xFF means none. The byte's high nibble carries the quad's face
/// (`fluid_face` adds the fluid marker); the shaders ignore the vertex alpha, so both
/// travel to the material stage untouched.
pub const EMISSION_BITS: u32 = 0x0F00_0000;
/// HDR tiers, by the kind of light rather than its level: a candle's flame is as bright as
/// a torch's, it only lights less around it. 0 stays as in SDR.
pub const LOW: u8 = 1;
pub const INCANDESCENT: u8 = 2;
pub const BRIGHT: u8 = 3;
/// The sun and lightning.
pub const VERY_BRIGHT: u8 = 4;
/// Added to a tier: the light source shines all over (a froglight), not only where its
/// sprite is brightest (a torch's flame, not its handle). See `gfx/hdr.rs` `Masks`.
pub const WHOLE: u8 = 8;
/// `color` marked as shining at `tier` (0 to `VERY_BRIGHT`, plus `WHOLE`).
pub fn emitting(color: u32, tier: u8) -> u32 {
    let level = (tier & !WHOLE).min(VERY_BRIGHT);
    let code = if level > 0 && tier & WHOLE != 0 {
        level + 4
    } else {
        level
    };
    color & !EMISSION_BITS | u32::from(15 - code) << 24
}
/// The high nibble of `TerrainVertex::color`'s alpha byte: the quad's face (`Direction`
/// as usize, 0 to 5), with 0x8 added on a fluid quad. `terrain.wgsl` reads only the low
/// nibble (the emission); the material stage of Horizon's own packs reads the high nibble
/// (`gfx/native_material.rs`) and the non-flat atlas decode reads the face
/// (`gfx/pack_atlas.rs`); whether the fluid is water or lava follows from the pass that
/// draws it.
pub const FLUID_FACE_BITS: u32 = 0xF000_0000;
/// `color` marked as a fluid quad of face `face` (`Direction` as usize, 0 to 5).
pub fn fluid_face(color: u32, face: usize) -> u32 {
    debug_assert!(face < 6);
    color & !FLUID_FACE_BITS | 0x8000_0000 | (face as u32) << 28
}
/// The HDR tier of block `name` (no namespace), which emits light `level`.
pub fn hdr_tier(name: &str, level: u8) -> u8 {
    match name {
        _ if level == 0 => 0,
        "glowstone"
        | "soul_lantern"
        | "soul_torch"
        | "soul_wall_torch"
        | "beacon"
        | "end_rod"
        | "furnace"
        | "redstone_lamp"
        | "brewing_stand"
        | "enchanting_table"
        | "medium_amethyst_bud"
        | "small_amethyst_bud" => BRIGHT,
        "campfire" | "soul_campfire" | "soul_fire" | "lava_cauldron" | "crying_obsidian"
        | "amethyst_cluster" | "large_amethyst_bud" => BRIGHT | WHOLE,
        "torch" | "wall_torch" | "lantern" | "sea_lantern" => INCANDESCENT,
        "fire" | "lava" => INCANDESCENT | WHOLE,
        // Glowing at every charge, not only the brighter ones.
        "respawn_anchor" => INCANDESCENT,
        "ochre_froglight" | "verdant_froglight" | "pearlescent_froglight" | "jack_o_lantern" => {
            LOW | WHOLE
        }
        "redstone_torch" | "redstone_wall_torch" | "magma_block" | "shroomlight" => LOW,
        // Its flame is a particle; the cake's frosting must not shine in daylight.
        _ if name.ends_with("candle_cake") => 0,
        _ if name.ends_with("candle") => LOW,
        // One tier at every oxidation stage, waxed or not.
        _ if name.ends_with("copper_bulb") => LOW,
        // A faint glow in the dark, as in SDR.
        "glow_lichen" | "sea_pickle" | "brown_mushroom" | "dragon_egg" | "end_portal_frame"
        | "ender_chest" => 0,
        _ if level >= 10 => INCANDESCENT,
        _ => LOW,
    }
}
const UNSET: u32 = u32::MAX;
const NO_BIOME: u16 = u16::MAX;
/// The `ColorResolver`s `ClientLevel` caches block tints for.
#[derive(Clone, Copy)]
enum Resolver {
    Grass,
    Foliage,
    Dry,
    Water,
    FlowingWater,
    Custom(u16),
}
impl Resolver {
    fn slot(self) -> usize {
        match self {
            Resolver::Grass => 0,
            Resolver::Foliage => 1,
            Resolver::Dry => 2,
            Resolver::Water => 3,
            Resolver::FlowingWater => 4,
            Resolver::Custom(slot) => 5 + usize::from(slot),
        }
    }
}
/// Biome tints of one block layer: the zoomed biome of every block of the
/// layer plus the blend radius around it, and the blended colours per column.
struct Layer {
    zoomed: Vec<u16>,
    colors: Vec<[u32; 256]>,
}
/// `ClientLevel.calculateBlockTint` behind a per-layer `BlockTintCache`: each
/// block averages the colours of the biomes `BiomeManager.getBiome` picks (the
/// eight-corner zoom) over a `(2r+1)^2` square at the block's own height.
/// Layers and columns are only computed when a tinted block asks for them.
struct Tints<'a> {
    region: &'a [[Option<&'a Chunk>; 3]; 3],
    biomes: &'a Biomes,
    zoom: BiomeZoom,
    radius: i32,
    plains: u16,
    custom: &'a CustomTints,
    /// Chunk x, chunk z and the section's lowest block y.
    origin: [i32; 3],
    layers: [Option<Box<Layer>>; 16],
}
impl<'a> Tints<'a> {
    fn new(
        region: &'a [[Option<&'a Chunk>; 3]; 3],
        biomes: &'a Biomes,
        zoom: BiomeZoom,
        radius: i32,
        origin: [i32; 3],
        custom: &'a CustomTints,
    ) -> Self {
        Self {
            region,
            biomes,
            zoom,
            radius: radius.clamp(0, 7),
            plains: biomes.id("minecraft:plains"),
            custom,
            origin,
            layers: Default::default(),
        }
    }
    /// The biome at block `(x, y, z)` (section-local x/z, y in 0..16): `BiomeManager.getBiome`
    /// over the loaded chunks, plains where there is none.
    fn biome(&self, x: i32, y: i32, z: i32) -> &'a str {
        let [cx, cz, base_y] = self.origin;
        let q = self
            .zoom
            .quart_at_block(BlockPos::new(cx * 16 + x, base_y + y, cz * 16 + z));
        let (rx, rz) = ((q[0] >> 2) - cx + 1, (q[2] >> 2) - cz + 1);
        let id = if (0..3).contains(&rx) && (0..3).contains(&rz) {
            self.region[rz as usize][rx as usize].map_or(self.plains, |c| {
                c.biome((q[0] & 3) * 4, q[1] * 4, (q[2] & 3) * 4)
            })
        } else {
            self.plains
        };
        &self.biomes.get(id).name
    }
    /// The blended tint of block `(x, y, z)` (section-local x/z, y in 0..16).
    fn get(&mut self, resolver: Resolver, x: i32, y: i32, z: i32) -> u32 {
        let r = self.radius;
        let dim = (16 + 2 * r) as usize;
        let layer = self.layers[y as usize].get_or_insert_with(|| {
            Box::new(Layer {
                zoomed: vec![NO_BIOME; dim * dim],
                colors: vec![[UNSET; 256]; 5 + self.custom.len()],
            })
        });
        let slot = (z * 16 + x) as usize;
        let cached = layer.colors[resolver.slot()][slot];
        if cached != UNSET {
            return cached;
        }
        let [cx, cz, base_y] = self.origin;
        let (bx, by, bz) = (cx * 16, base_y + y, cz * 16);
        let (mut red, mut green, mut blue) = (0, 0, 0);
        for dz in -r..=r {
            for dx in -r..=r {
                let cell = ((z + dz + r) as usize) * dim + (x + dx + r) as usize;
                let mut biome = layer.zoomed[cell];
                if biome == NO_BIOME {
                    // BiomeManager.getBiome over the loaded chunks (plains
                    // where there is none).
                    let q = self
                        .zoom
                        .quart_at_block(BlockPos::new(bx + x + dx, by, bz + z + dz));
                    let (rx, rz) = ((q[0] >> 2) - cx + 1, (q[2] >> 2) - cz + 1);
                    biome = if (0..3).contains(&rx) && (0..3).contains(&rz) {
                        self.region[rz as usize][rx as usize].map_or(self.plains, |c| {
                            c.biome((q[0] & 3) * 4, q[1] * 4, (q[2] & 3) * 4)
                        })
                    } else {
                        self.plains
                    };
                    layer.zoomed[cell] = biome;
                }
                let c = match resolver {
                    Resolver::Grass => {
                        self.biomes
                            .grass(biome, f64::from(bx + x + dx), f64::from(bz + z + dz))
                    }
                    Resolver::Foliage => self.biomes.get(biome).foliage,
                    Resolver::Dry => self.biomes.get(biome).dry_foliage,
                    Resolver::Water => self.biomes.get(biome).water,
                    Resolver::FlowingWater => self.biomes.get(biome).flowing_water,
                    Resolver::Custom(slot) => self.custom.color(
                        slot,
                        self.biomes.get(biome),
                        biome,
                        [bx + x + dx, by, bz + z + dz],
                    ),
                };
                red += c >> 16 & 255;
                green += c >> 8 & 255;
                blue += c & 255;
            }
        }
        let n = ((2 * r + 1) * (2 * r + 1)) as u32;
        let color = (red / n) << 16 | (green / n) << 8 | (blue / n);
        layer.colors[resolver.slot()][slot] = color;
        color
    }
}
/// Packs 8-bit RGB into the vertex's RGBA8 (red in the low byte), opaque.
fn pack_rgb([r, g, b]: [u32; 3]) -> u32 {
    0xFF00_0000 | b << 16 | g << 8 | r
}
/// Vanilla light coords (block*16 in the low half, sky*16 in the high half) to
/// the vertex layout (sky*16 in bits 0..8, block*16 in bits 8..16).
fn pack_coords(coords: u32) -> u16 {
    ((coords >> 16 & 0xFF) | (coords & 0xFF) << 8) as u16
}
pub struct Mesher<'a> {
    /// CardinalLighting.NETHER: brighter up/down faces.
    pub nether_shading: bool,
    /// A shader pack lights the faces (its `oldLighting` off): no face shading in the colours.
    pub shader_pack_lighting: bool,
    pub assets: &'a Assets,
    pub render: &'a RenderAssets,
    pub tables: &'a MeshTables,
    pub biomes: &'a Biomes,
    pub visibility: FaceVisibility,
    /// The client's biome zoom (the hashed world seed `BiomeManager` holds).
    pub zoom: BiomeZoom,
    /// The `biomeBlendRadius` option, 0 to 7.
    pub blend_radius: i32,
    /// The `ao` option: smooth lighting for models that allow it.
    pub smooth_lighting: bool,
    /// The `cutoutLeaves` option (fancy graphics); off makes leaves opaque.
    pub cutout_leaves: bool,
    /// What the worker does with leaf faces inside a canopy.
    pub leaf_culling: LeafCullingMode,
}
impl Mesher<'_> {
    /// `region[dz][dx]` are the chunks around the meshed column (centre 1,1).
    pub fn mesh(&mut self, region: &[[Option<&Chunk>; 3]; 3], sy: i32) -> SectionMesh {
        self.mesh_reusing(
            region,
            sy,
            SectionMesh::default(),
            &mut MeshScratch::default(),
        )
    }
    pub(crate) fn mesh_reusing(
        &mut self,
        region: &[[Option<&Chunk>; 3]; 3],
        sy: i32,
        mut out: SectionMesh,
        scratch: &mut MeshScratch,
    ) -> SectionMesh {
        out.clear();
        let center = region[1][1].expect("centre chunk");
        let section = &center.sections[sy as usize];
        if section.is_uniform(0) {
            return out;
        }
        let own = scratch.own.get_or_insert_with(|| Box::new([0; 4096]));
        scratch.padded.fill(region, sy, own);
        let pad = &scratch.padded;
        out.visibility = visibility_reusing(pad, &self.tables.info, &mut scratch.visibility);
        let base_y = center.min_y() + sy * 16;
        if self.leaf_culling.is_interior() {
            scratch
                .leaf
                .prepare(self.leaf_culling, pad, &self.tables.info, region, base_y);
        }
        let mut tints = Tints::new(
            region,
            self.biomes,
            self.zoom,
            self.blend_radius,
            [center.x, center.z, base_y],
            &self.tables.custom,
        );
        let info = &self.tables.info;
        let catalog = &self.render.model_catalog;
        let mut models = Vec::new();
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    let id = pad.blocks[pi(x, y, z)];
                    if id == 0 {
                        continue;
                    }
                    let state = &info[id as usize];
                    if state.block_entity {
                        out.block_entities
                            .push(([center.x * 16 + x, base_y + y, center.z * 16 + z], id));
                    }
                    if state.emission > 0 {
                        out.lights
                            .push(([center.x * 16 + x, base_y + y, center.z * 16 + z], id));
                    }
                    let block_opaque = |s: &Info| s.solid || (!self.cutout_leaves && s.leaves);
                    if block_opaque(state)
                        && Direction::ALL.iter().all(|d| {
                            let [dx, dy, dz] = d.normal();
                            block_opaque(&info[pad.blocks[pi(x + dx, y + dy, z + dz)] as usize])
                        })
                    {
                        continue;
                    }
                    // Cull buried interior leaf blocks surrounded on all 6 sides by leaves or
                    // solid blocks so dense tree canopies do not emit thousands of hidden layers.
                    if self.cutout_leaves
                        && state.leaves
                        && Direction::ALL.iter().all(|d| {
                            let [dx, dy, dz] = d.normal();
                            let ni = &info[pad.blocks[pi(x + dx, y + dy, z + dz)] as usize];
                            ni.solid || ni.leaves
                        })
                    {
                        continue;
                    }
                    if state.fluid.kind() != FluidKind::Empty {
                        let resolver = if state.fluid.kind() == FluidKind::FlowingWater {
                            Resolver::FlowingWater
                        } else {
                            Resolver::Water
                        };
                        let water = tints.get(resolver, x, y, z);
                        let shade = (self.nether_shading, self.shader_pack_lighting);
                        fluid::tesselate(self.tables, shade, pad, water, &mut out, [x, y, z]);
                    }
                    if !state.model {
                        continue;
                    }
                    let world = BlockPos::new(center.x * 16 + x, base_y + y, center.z * 16 + z);
                    if catalog
                        .models_at(BlockStateId(id), world, &mut models)
                        .is_err()
                    {
                        continue;
                    }
                    // ModelBlockRenderer: the first part decides smooth lighting
                    // for all; light-emitting blocks are always lit flat.
                    let Some(first) = models.first() else {
                        continue;
                    };
                    let ao = self.smooth_lighting && state.emission == 0 && first.ambient_occlusion;
                    let origin = match offset(state, world.x, world.z) {
                        Some(o) => [
                            x as f32 + o[0] as f32,
                            y as f32 + o[1] as f32,
                            z as f32 + o[2] as f32,
                        ],
                        None => [x as f32, y as f32, z as f32],
                    };
                    let mut visible = [false; 6];
                    let mut force_opaque_face = [false; 6];
                    let interior_leaf = state.leaves
                        && self.leaf_culling.is_interior()
                        && scratch.leaf.interior(self.leaf_culling, x, y, z);
                    for d in Direction::ALL {
                        let [dx, dy, dz] = d.normal();
                        let neighbor = pad.blocks[pi(x + dx, y + dy, z + dz)];
                        let other = &info[neighbor as usize];
                        if state.leaves && other.leaves {
                            if !self.cutout_leaves {
                                visible[d as usize] = false;
                                continue;
                            }
                            if self.leaf_culling == LeafCullingMode::Hollow
                                && leaf_culling::in_section(x + dx, y + dy, z + dz)
                            {
                                visible[d as usize] = false;
                                continue;
                            }
                            let other_surrounded = Direction::ALL.iter().all(|nd| {
                                let [nx, ny, nz] = nd.normal();
                                let ni = &info[pad.blocks[pi(x + dx + nx, y + dy + ny, z + dz + nz)]
                                    as usize];
                                ni.solid || ni.leaves
                            });
                            if other_surrounded {
                                // Boundary between the outer cutout leaf shell and the buried
                                // canopy core: render as opaque so looking through outer leaf
                                // holes shows tinted foliage while Early-Z/FPK kills overdraw.
                                visible[d as usize] = true;
                                force_opaque_face[d as usize] = true;
                            } else {
                                // Shared seam between two outer-shell leaf blocks: cull internal
                                // double-faces while keeping all outer air-facing sides cutout.
                                visible[d as usize] = false;
                            }
                            continue;
                        }
                        visible[d as usize] = self
                            .visibility
                            .should_render_face(BlockStateId(id), BlockStateId(neighbor), d, true)
                            .unwrap_or(true);
                    }
                    let connected = &self.render.connected;
                    for model in &models {
                        for face in &model.faces {
                            if face.quad.cull.is_some_and(|d| !visible[d as usize]) {
                                continue;
                            }
                            // A pane's top and bottom strips between stacked panes, with
                            // connected textures.
                            if state.pane
                                && !connected.is_empty()
                                && let Some(dy) = match face.quad.facing {
                                    ModelDirection::Up => Some(1),
                                    ModelDirection::Down => Some(-1),
                                    _ => None,
                                }
                            {
                                let p = &face.quad.positions;
                                // Only on the block's top or bottom plane: a pack's own pane
                                // model may have ledges between.
                                let plane = if dy > 0 { 1.0 } else { 0.0 };
                                let on_edge = p.iter().all(|v| (v[1] - plane).abs() < 1e-4);
                                let centre =
                                    [0, 2].map(|k| p.iter().map(|v| v[k]).sum::<f32>() / 4.0);
                                let other = pad.blocks[pi(x, y + dy, z)];
                                if on_edge && connected.stacked_pane_hides(id, other, centre) {
                                    continue;
                                }
                            }
                            let force_opaque = (!self.cutout_leaves && state.leaves)
                                || face
                                    .quad
                                    .cull
                                    .is_some_and(|d| force_opaque_face[d as usize]);
                            self.face(
                                pad,
                                &mut tints,
                                &mut out,
                                [x, y, z],
                                origin,
                                face,
                                ao,
                                (id, state),
                                world,
                                force_opaque,
                                interior_leaf,
                            );
                        }
                    }
                }
            }
        }
        out.finish_sprite_layers();
        out
    }
    /// `BlockColors` tint source `index`, or `None` for an untinted (-1) layer.
    fn tint(state: &Info, index: i32, tints: &mut Tints, [x, y, z]: [i32; 3]) -> Option<u32> {
        if index < 0 || index >= i32::from(state.tint_count) {
            return None;
        }
        Some(match state.tints[(index as usize).min(1)] {
            Tint::None => return None,
            Tint::Grass | Tint::GrassBlock | Tint::SugarCane => tints.get(Resolver::Grass, x, y, z),
            Tint::TallGrassUpper => tints.get(Resolver::Grass, x, y, z),
            Tint::Foliage => tints.get(Resolver::Foliage, x, y, z),
            Tint::DryFoliage => tints.get(Resolver::Dry, x, y, z),
            Tint::Water => tints.get(Resolver::Water, x, y, z),
            Tint::Constant(c) => c,
            Tint::LilyPad => 0x20_8030,
            Tint::Redstone(p) => tints.custom.redstone(p),
            Tint::Stem(age) => stem_color(age),
            Tint::Custom(slot) => tints.get(Resolver::Custom(slot), x, y, z),
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn face(
        &self,
        pad: &Padded,
        tints: &mut Tints,
        out: &mut SectionMesh,
        pos: [i32; 3],
        origin: [f32; 3],
        face: &BakedFace,
        ao: bool,
        (id, state): (u32, &Info),
        world: BlockPos,
        force_opaque: bool,
        interior_leaf: bool,
    ) {
        let q = &face.quad;
        // A quad's own light (a model's glowing part) may raise the tier; whether it
        // shines all over stays the block's.
        let tier = (state.tier & !WHOLE).max(hdr_tier("", q.light_emission)) | state.tier & WHOLE;
        let shade_face = q.shade_direction_override.unwrap_or(q.facing);
        let directional = if self.shader_pack_lighting {
            1.0
        } else {
            lighting::cardinal(self.nether_shading, shade_face)
        };
        // Grey level per vertex before tinting, and vanilla light coords.
        let (gray, coords) = if ao {
            let info = &self.tables.info;
            let (brightness, coords) =
                lighting::ambient_occlusion(pad, info, state, pos, &q.positions, q.facing);
            let gray = brightness.map(|b| lighting::scale(lighting::gray(b), directional));
            (gray, coords)
        } else {
            let coords = match q.cull {
                Some(d) => lighting::coords(pad, state, lighting::step(pos, d)),
                None => lighting::flat(pad, state, pos, &q.positions, q.facing),
            };
            ([lighting::gray(directional); 4], [coords; 4])
        };
        let tint = Self::tint(state, q.tint_index, tints, pos);
        let (translucent, _opaque, force_opaque) = render_layer(
            state.render_type,
            (face.translucent, face.opaque, force_opaque),
        );
        // OptiFine's connected textures: another sprite, or one per quarter, and the overlays
        // drawn over it (a few per face at most; more are dropped).
        let connected = &self.render.connected;
        let mut overlays = [None; 8];
        let mut count = 0;
        let pick = if connected.is_empty() {
            Pick::Keep
        } else {
            let mut push = |overlay| {
                if let Some(slot) = overlays.get_mut(count) {
                    *slot = Some(overlay);
                    count += 1;
                }
            };
            let ctm_face = CtmFace::ALL[q.facing as usize];
            let tints = &*tints;
            connected.pick(
                id,
                face.layer as u16,
                ctm_face,
                [world.x, world.y, world.z],
                |n| pad.blocks[pi(pos[0] + n[0], pos[1] + n[1], pos[2] + n[2])],
                || Some(tints.biome(pos[0], pos[1], pos[2])),
                // A pane's tiles are drawn with the cube's UVs (below), so that is its texture.
                || {
                    if state.pane {
                        Some(CtmAxes::cube(ctm_face))
                    } else {
                        CtmAxes::texture(&q.positions, &q.uv)
                    }
                },
                &mut push,
            )
        };
        let vertex = |tint: Option<u32>, i: usize, uv: [f32; 2]| {
            let g = gray[i] as u32;
            let rgb = match tint {
                Some(t) => [16, 8, 0].map(|shift| g * (t >> shift & 255) / 255),
                None => [g; 3],
            };
            let p = q.positions[i];
            (
                TerrainVertex::new(
                    [p[0] + origin[0], p[1] + origin[1], p[2] + origin[2]],
                    uv,
                    0,
                    (emitting(pack_rgb(rgb), tier) & !FLUID_FACE_BITS)
                        | (((q.facing as u32) & 0x7) << 28),
                    pack_coords(lighting::with_emission(coords[i], q.light_emission)),
                ),
                uv,
            )
        };
        // Vanilla's pane models mirror some faces' textures; OptiFine's don't, so a tile's
        // borders land where the neighbours are: on a pane, tiles take the cube's own UVs.
        let standard = || q.positions.map(|p| standard_uv(q.facing, p));
        let tiled = !matches!(pick, Pick::Keep);
        let uv = if state.pane && tiled {
            standard()
        } else {
            q.uv
        };
        let corners: [(TerrainVertex, [f32; 2]); 4] =
            std::array::from_fn(|i| vertex(tint, i, uv[i]));
        // Opaque leaves (forceOpaque), quads over opaque texels and leaves a leaf-culling mode
        // proved internal draw in the solid layer: no alpha cutout.
        let force_solid = !self.cutout_leaves && state.leaves || force_opaque || interior_leaf;
        let own = TileLayer::Layer {
            layer: face.layer as u16,
            translucent,
            opaque: face.opaque && !face.translucent,
        };
        let tile = |t: TileLayer| in_face_pass(t, own, translucent);
        match pick {
            Pick::Keep => self.quad(out, force_solid, own, corners.map(|c| c.0)),
            Pick::Tile(t) => self.quad(out, force_solid, tile(t), corners.map(|c| c.0)),
            Pick::Quarters(tiles) => {
                let cuts = cuts(&corners);
                for s in cuts.windows(2) {
                    for t in cuts.windows(2) {
                        let piece = [(s[0], t[0]), (s[1], t[0]), (s[1], t[1]), (s[0], t[1])]
                            .map(|(s, t)| bilinear(&corners, s, t));
                        let quarter = quarter_of(&piece);
                        self.quad(out, force_solid, tile(tiles[quarter]), piece.map(|c| c.0));
                    }
                }
            }
            Pick::Nothing => {}
        }
        // Overlays: the face again, after it (equal depth passes), tinted as their rule says.
        // `layer=cutout` is an alpha cutout whatever the tile's alpha, but over a translucent
        // face it must be in the translucent pass too, or the face would draw over it.
        // Most faces have none: nothing below runs for them.
        if count == 0 {
            return;
        }
        let face_translucent = !matches!(pick, Pick::Nothing) && translucent;
        // Overlay tiles face the standard way too (Continuity: "overlay textures always have
        // the standard orientation"), whatever turns the model's own UVs. Over a `ctm_compact`
        // face, the same pieces: the same depths and sort centres.
        let cuts = match pick {
            Pick::Quarters(_) => cuts(&corners),
            _ => Cuts([0.0, 1.0, 1.0, 1.0], 2),
        };
        let standard = standard();
        for overlay in overlays[..count].iter().flatten().copied() {
            let tint = overlay.tint.and_then(|(index, block)| {
                let info = block
                    .and_then(|b| self.tables.info.get(b as usize))
                    .unwrap_or(state);
                Self::tint(info, index, tints, pos)
            });
            let tile = TileLayer::Layer {
                layer: overlay.layer,
                translucent: overlay.translucent || face_translucent,
                opaque: false,
            };
            let whole: [(TerrainVertex, [f32; 2]); 4] =
                std::array::from_fn(|i| vertex(tint, i, standard[i]));
            for s in cuts.windows(2) {
                for t in cuts.windows(2) {
                    let piece = [(s[0], t[0]), (s[1], t[0]), (s[1], t[1]), (s[0], t[1])]
                        .map(|(s, t)| bilinear(&whole, s, t).0);
                    self.quad(out, false, tile, piece);
                }
            }
        }
    }
    /// One terrain quad with sprite `tile` in the pass `tile` says (`force_solid`: the solid
    /// pass, no alpha cutout, whatever the sprite). Every vertex takes its layer.
    fn quad(
        &self,
        out: &mut SectionMesh,
        force_solid: bool,
        tile: TileLayer,
        mut v: [TerrainVertex; 4],
    ) {
        let TileLayer::Layer {
            layer,
            translucent,
            opaque,
        } = tile
        else {
            return;
        };
        if self.tables.is_animated(layer) {
            out.note_sprite_layer(layer);
        }
        let translucent = translucent && !force_solid;
        let layer = if opaque && !translucent || force_solid {
            layer | OPAQUE_LAYER
        } else {
            layer
        };
        let target = if translucent {
            &mut out.translucent
        } else {
            &mut out.solid
        };
        for vertex in &mut v {
            vertex.layer = layer;
        }
        target.extend(v);
    }
}
/// The cuts of a `ctm_compact` face, in quad parameters, without allocating: the first `.1`
/// of `.0`.
struct Cuts([f32; 4], usize);
impl std::ops::Deref for Cuts {
    type Target = [f32];
    fn deref(&self) -> &[f32] {
        &self.0[..self.1]
    }
}
/// Where a quad's edge from corner 0 to corner `to` (1 for `s`, 3 for `t`) crosses the
/// sprite's middle line, the line its quarters meet on; `None` for an edge that stays on one
/// side (a slab's side).
fn crossing(c: &[(TerrainVertex, [f32; 2]); 4], to: usize) -> Option<f32> {
    let (a, b) = (c[0].1, c[to].1);
    // The UV the edge runs along.
    let k = usize::from((b[1] - a[1]).abs() > (b[0] - a[0]).abs());
    let at = (0.5 - a[k]) / (b[k] - a[k]);
    (at > 0.0 && at < 1.0).then_some(at)
}
/// The cuts of a `ctm_compact` face, the same along `s` and `t`: both edges' crossings. Pieces
/// on the quad's 0-2 diagonal are then square, so their own triangles lie on the quad's and a
/// split face shades exactly like the whole one; the others lie on one side of it.
fn cuts(c: &[(TerrainVertex, [f32; 2]); 4]) -> Cuts {
    let mut out = Cuts([0.0; 4], 1);
    let (mut s, mut t) = (crossing(c, 1), crossing(c, 3));
    if s > t {
        std::mem::swap(&mut s, &mut t);
    }
    for at in [s, t].into_iter().flatten().chain([1.0]) {
        if out.0[out.1 - 1] < at {
            out.0[out.1] = at;
            out.1 += 1;
        }
    }
    out
}
/// Tile `t` as drawn over a face whose own sprite is `own`, in the face's pass
/// (`own_translucent`): CTM picks a texture, not a render layer (OptiFine draws a tile in the
/// block's). The tile's texels only drop the alpha test when all are opaque. `<skip>` and
/// `<default>` are the face's own sprite.
fn in_face_pass(t: TileLayer, own: TileLayer, own_translucent: bool) -> TileLayer {
    match t {
        TileLayer::Layer { layer, opaque, .. } => TileLayer::Layer {
            layer,
            translucent: own_translucent,
            opaque,
        },
        TileLayer::Skip | TileLayer::Default => own,
    }
}
/// The UV a vanilla cube's face gives the block-local point `p` (`BlockElement`'s default
/// UVs), in sprite units: up is north on the top face, south on the bottom one, and up on the
/// sides.
fn standard_uv(facing: ModelDirection, [x, y, z]: [f32; 3]) -> [f32; 2] {
    use ModelDirection as D;
    match facing {
        D::Down => [x, 1.0 - z],
        D::Up => [x, z],
        D::North => [1.0 - x, 1.0 - y],
        D::South => [x, 1.0 - y],
        D::West => [z, 1.0 - y],
        D::East => [1.0 - z, 1.0 - y],
    }
}
/// The quarter of the sprite (top-left, top-right, bottom-left, bottom-right) a piece of a
/// quad lies in, by its UV centre (v grows downward).
fn quarter_of(piece: &[(TerrainVertex, [f32; 2]); 4]) -> usize {
    let [u, v] = [0, 1].map(|k| piece.iter().map(|c| c.1[k]).sum::<f32>() / 4.0);
    usize::from(v >= 0.5) * 2 + usize::from(u >= 0.5)
}
/// The vertex at `(s, t)` across a quad's corners (`s` from corner 0 to 1, `t` from 0 to 3),
/// with its UV in sprite units: a quarter of a `ctm_compact` face. Blended within the quad's
/// two triangles (0-1-2 and 0-2-3), as the GPU blends the whole quad, so a split face shades
/// like an unsplit one.
fn bilinear(c: &[(TerrainVertex, [f32; 2]); 4], s: f32, t: f32) -> (TerrainVertex, [f32; 2]) {
    let w = if s >= t {
        [1.0 - s, s - t, t, 0.0]
    } else {
        [1.0 - t, 0.0, s, t - s]
    };
    let mix = |f: &dyn Fn(&(TerrainVertex, [f32; 2])) -> f32| {
        (0..4).map(|i| w[i] * f(&c[i])).sum::<f32>()
    };
    // Packed bytes (colour, light) blend one by one.
    let bytes = |field: fn(&TerrainVertex) -> u32, count: u32| {
        (0..count)
            .map(|k| (mix(&|c| (field(&c.0) >> (8 * k) & 255) as f32).round() as u32) << (8 * k))
            .sum::<u32>()
    };
    let color = bytes(|v| v.color, 4);
    let light = bytes(|v| u32::from(v.light), 2) as u16;
    let pos = [0, 1, 2].map(|k| mix(&|c| c.0.pos[k]));
    let uv = [0, 1].map(|k| mix(&|c| c.1[k]));
    (TerrainVertex::new(pos, uv, 0, color, light), uv)
}
/// Snapshot of the 3x3 chunk neighbourhood used by a worker job.
pub type Region = [[Option<Arc<Chunk>>; 3]; 3];
pub fn borrow(region: &Region) -> [[Option<&Chunk>; 3]; 3] {
    std::array::from_fn(|z| std::array::from_fn(|x| region[z][x].as_deref()))
}

#[cfg(test)]
mod quarter_tests {
    use super::*;

    fn corner(pos: [f32; 3], uv: [f32; 2], red: u32, light: u16) -> (TerrainVertex, [f32; 2]) {
        (TerrainVertex::new(pos, uv, 0, 0xFF00_0000 | red, light), uv)
    }

    #[test]
    fn quarters_blend_the_corners_by_triangle() {
        // Only corner 2 is lit: the GPU's triangles (0-1-2, 0-2-3) put half of it in the
        // middle, where a bilinear blend would put a quarter and the other diagonal none.
        let c = [
            corner([0.0, 0.0, 0.0], [0.0, 0.0], 0, 0),
            corner([1.0, 0.0, 0.0], [1.0, 0.0], 0, 0),
            corner([1.0, 1.0, 0.0], [1.0, 1.0], 200, 0x2010),
            corner([0.0, 1.0, 0.0], [0.0, 1.0], 0, 0),
        ];
        let (centre, uv) = bilinear(&c, 0.5, 0.5);
        assert_eq!(centre.pos, [0.5, 0.5, 0.0]);
        assert_eq!(uv, [0.5, 0.5]);
        assert_eq!(centre.color, 0xFF00_0000 | 100);
        assert_eq!(centre.light, 0x1008, "sky and block light blend apart");
        // Off the diagonal, on the 0-1-2 triangle: corner 2 weighs t.
        assert_eq!(bilinear(&c, 0.75, 0.25).0.color & 255, 50);
        assert_eq!(bilinear(&c, 0.5, 0.0).0.pos, [0.5, 0.0, 0.0]);
    }

    #[test]
    fn compact_faces_cut_where_the_sprite_does() {
        // A full face: cut in the middle both ways.
        let full = [
            corner([0.0, 1.0, 0.0], [0.0, 0.0], 0, 0),
            corner([1.0, 1.0, 0.0], [1.0, 0.0], 0, 0),
            corner([1.0, 0.0, 0.0], [1.0, 1.0], 0, 0),
            corner([0.0, 0.0, 0.0], [0.0, 1.0], 0, 0),
        ];
        assert_eq!(*cuts(&full), [0.0, 0.5, 1.0]);
        // A dirt path's side, v from 1/16: the sprite's middle is 7/15 of the way down; both
        // directions are cut there and at the middle of u.
        let mut path = full;
        path[0].1 = [0.0, 1.0 / 16.0];
        path[1].1 = [1.0, 1.0 / 16.0];
        assert_eq!(
            *cuts(&path),
            [0.0, (0.5 - 1.0 / 16.0) / (15.0 / 16.0), 0.5, 1.0]
        );
        // A slab's lower side (v 0.5..1) crosses the middle only along u.
        let mut slab = full;
        slab[0].1 = [0.0, 0.5];
        slab[1].1 = [1.0, 0.5];
        assert_eq!(crossing(&slab, 3), None);
        assert_eq!(*cuts(&slab), [0.0, 0.5, 1.0]);
        // Quarters by UV centre: top-left, top-right, bottom-left, bottom-right.
        let piece = |s0: f32, t0: f32| {
            [
                (s0, t0),
                (s0 + 0.5, t0),
                (s0 + 0.5, t0 + 0.5),
                (s0, t0 + 0.5),
            ]
            .map(|(s, t)| bilinear(&full, s, t))
        };
        assert_eq!(
            [
                piece(0.0, 0.0),
                piece(0.5, 0.0),
                piece(0.0, 0.5),
                piece(0.5, 0.5)
            ]
            .map(|p| quarter_of(&p)),
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn a_tile_draws_in_its_faces_pass() {
        // Conquest's grass blade tile: a few partly clear texels, over an opaque face.
        let blade = TileLayer::Layer {
            layer: 5,
            translucent: true,
            opaque: false,
        };
        let face = |translucent| TileLayer::Layer {
            layer: 1,
            translucent,
            opaque: !translucent,
        };
        let cut = TileLayer::Layer {
            layer: 5,
            translucent: false,
            opaque: false,
        };
        assert_eq!(in_face_pass(blade, face(false), false), cut);
        // Over stained glass the tile blends, as the face does.
        let blend = TileLayer::Layer {
            layer: 5,
            translucent: true,
            opaque: false,
        };
        assert_eq!(in_face_pass(blade, face(true), true), blend);
        assert_eq!(
            in_face_pass(TileLayer::Default, face(false), false),
            face(false)
        );
    }

    #[test]
    fn overlays_take_the_cubes_own_uvs() {
        use horizon_assets::model::Direction as D;
        // A top face: the north-west corner is the sprite's top-left, so a tile's top edge is
        // north whatever the model's turn.
        assert_eq!(standard_uv(D::Up, [0.0, 1.0, 0.0]), [0.0, 0.0]);
        assert_eq!(standard_uv(D::Up, [1.0, 1.0, 1.0]), [1.0, 1.0]);
        // A north face seen from the north: its top-left is the east top corner.
        assert_eq!(standard_uv(D::North, [1.0, 1.0, 0.0]), [0.0, 0.0]);
        assert_eq!(standard_uv(D::East, [1.0, 0.0, 1.0]), [0.0, 1.0]);
        assert_eq!(standard_uv(D::Down, [0.0, 0.0, 1.0]), [0.0, 0.0]);
    }
}
