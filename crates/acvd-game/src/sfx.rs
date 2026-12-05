//! FFX effects (`sfx/acv_commoneffects.ffxbnd`, read by `acvd_formats::ffx`) played in the
//! world: billboards and `model/sfx/sfx_m` models on static nodes, point lights, and particle
//! clusters drawn as one camera-facing batch mesh each. Which node templates and appearance
//! actions are drawn, and how each param slot is read, is in `sheets/ffx_actions.csv`; nearly
//! all of it is inferred from the effect files, not traced in the 360 code.
//!
//! An effect plays at its [`Sfx`] entity, effect +Z along the entity's +Z. Effect-space
//! offsets and angles are in FLVER axes and mirror on X like the models. The AC's FLVER effect
//! points become [`EffectPoint`] entities; [`boosters`] lights the `param/mapsfxparam.bin`
//! booster effects on them the way the 360 dispatcher `0x828932a0` does.

use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::sync::Arc;

use acvd_data::find;
use acvd_data::generated::sfx::{
    MapSfxparamSt, PARAM_ENVSFXPARAM_BIN, PARAM_GROUNDSFXPARAM_BIN, PARAM_MAPSFXPARAM_BIN,
};
use acvd_formats::ffx::{self, Param, ParamList, Value};
use acvd_formats::vfs::{self, Disc};
use bevy::asset::{AssetId, RenderAssetUsages};
use bevy::camera::visibility::{NoFrustumCulling, VisibilitySystems};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::math::{Affine2, Affine3A};
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::transform::TransformSystems;

use acvd_render::app::ShotMark;

use crate::collision::{Collision, GroundSurface, Layer};
use crate::control::{self, Pilot};

const EFFECTS: &str = "sfx/acv_commoneffects.ffxbnd";
const MODELS: &str = "model/sfx/sfx_m.bnd.dcx";
/// Point-light lumens at colour alpha 1; not game data (the FFX light has colour and radius only).
const LIGHT_LUMENS: f32 = 400_000.0;
/// Action 82 (point sprite) size 1 drawn as this many metres; not game data.
const POINT_SPRITE_METRES: f32 = 0.12;
/// Action 82 sparks stretch along their velocity over this many seconds; not game data.
const POINT_SPRITE_STREAK: f32 = 0.02;
/// Horizontal speed, metres per tick, above which a grounded boost still counts as moving
/// when the stick is neutral. The 360 ground-boost slot (`0x828225e8`) simply is not called
/// while standing; this threshold is the stand-in.
const BOOST_MOVING: f32 = 0.05;
/// Stick component past which a side booster group fires (`0x82013518`, 0.1).
const SIDE_STICK: f32 = 0.1;
/// Full-stick glide effect scale. Slots `+0x34` / `+0x38` clamp the stick length to global
/// param 0 `+0x498` and pass that as both intensities (mode 1). A full stick measured 0.6
/// (`private/xenia/boost_vfx.txt`).
const GLIDE_SFX_SCALE: f32 = 0.6;
/// Glide main and foot effects: slots `+0x744` / `+0x748` of the sfx id table at object
/// `+0x740`. `0x82891e18` sets them to 131 / 120 and the `MAP_SFXPARAM_ST` copy `0x82891e68`
/// skips them. The 360 starts 131 four times and 120 twice when a glide begins, and never 1379
/// or 303 (`private/xenia/glide_ids.jsonl`).
const GLIDE_MAIN: i32 = 131;
const GLIDE_FOOT: i32 = 120;
/// One-shot booster modes from the 360 dispatcher `0x828932a0` (r7 mode):
/// 3 kick = 119 (`0x82893ec0` writes +0x776), 4 wall jump = 137 (+0x778), 5 high boost = 766.
const KICK: i32 = 119;
const WALL_JUMP: i32 = 137;
const HIGH_BOOST: i32 = 766;
/// Air-glide ribbon trails: `f0000134` (action 40) fires on the air-entry dummies from TAE
/// anims 63..70 frame 15-18 (`tae/ac/motion_ow_disarm/own*.tae`), then follows the glide until
/// it ends. Design 5010 has three of the six sockets (core 213/218, arm 223), matching the three
/// starts in `private/xenia/glide_ids.jsonl`.
const GLIDE_TRAIL: i32 = 134;
/// Main nozzles (31..34, main/glide jets) and leg foot nozzles (21..24, foot 301 / glide 120).
/// Each slot record built by `0x82893ec0` is `{+8 effect id, +0xc dummy id}`; captured live in
/// `private/xenia/P4D_GLIDE.jsonl`. `0x82892f08` selects the group.
const MAIN_NOZZLES: std::ops::RangeInclusive<u8> = 31..=34;
const LEG_NOZZLES: std::ops::RangeInclusive<u8> = 21..=24;
/// Front-mounted `l2_boost`/`r2_boost` nozzles (core dummies 25/26, then 27/28). The sfx row
/// calls this effect `ac_back_booster` (302); `0x82893ec0` records 25..28 -> 302 and design
/// 5010 carries the dummies while 5001 does not (`sheets/assembly_slots.csv`).
const FRONT_NOZZLES: std::ops::RangeInclusive<u8> = 25..=28;
/// Quick Boost effect scales fed to `0x82891ce8` (`> 1.0 => ac_qb_large 305`, `< 1.0 =>
/// ac_qb_shortage 304`, `== 1.0 => ac_qb_normal 303`).
const QB_SHORTAGE_SCALE: f32 = 0.75;
const QB_LARGE_SCALE: f32 = 1.5;
/// `param/groundsfxparam.bin` row IDs (`0x82835570` -> `0x82833d54`, `0x829ee1d0`).
const GROUND_ROW_WALK: u32 = 1;
const GROUND_ROW_LAND: u32 = 2;
const GROUND_ROW_SLIDE: u32 = 3;
const GROUND_ROW_KICK: u32 = 7;
/// Minimum horizontal speed (m/tick) for grounded boost/slide dust emission (`groundsfxparam` row 3).
const GROUND_SLIDE_SPEED: f32 = 0.25;
/// Height clearance (m, `0x82382688` `water_y - 5.0 < ac_y`) for near-water continuous spray
/// (`envsfxparam.bin` row 0 `water_spray_sfx_id = 1420`).
const WATER_SPRAY_CLEARANCE: f32 = 6.0;
/// Additive FFX are blended in display-referred space on the 360 (`Sfx_SimpleSpriteType0.fpo`
/// / `Sfx_TracerType0.fpo`: two authored 0.5 layers add to 1.0). Bevy blends in linear HDR, so
/// an authored 0.5 becomes `srgb_to_linear(0.5) = 0.214` and two layers only reach 0.428
/// (about 0.68 sRGB). This gain restores the display-equivalent energy per additive layer:
/// `2 * 0.5 * 4.25 * srgb_to_linear(0.5) = 1.82`, just past the m4000 `bloom_threshold`
/// 0.9 * 2 = 1.8 HDR cutoff, while one 0.5 layer stays below it. Alpha-blended smoke keeps
/// its authored linear colour and is never boosted.
const ADDITIVE_FX_HDR_GAIN: f32 = 4.25;

pub struct SfxPlugin {
    pub disc: Disc,
}

impl Plugin for SfxPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(Dir(self.disc.clone()))
            .add_systems(Startup, setup)
            .add_systems(
                Update,
                (
                    boosters.after(control::pilot),
                    qb_sfx.after(control::pilot),
                    ground_and_water_sfx
                        .after(control::pilot)
                        .after(crate::pose::animate),
                    tae_events.after(crate::pose::animate),
                    preview,
                ),
            )
            .add_systems(
                PostUpdate,
                (simulate, probe_shot, sweep)
                    .chain()
                    .after(TransformSystems::Propagate)
                    .before(VisibilitySystems::CheckVisibility),
            );
    }
}

#[derive(Resource)]
pub(crate) struct Dir(pub(crate) Disc);

/// A live action-43 distortion quad (`FXParticleAppearance_Distortion`, `0x835b7330` /
/// `0x835b9580`). The [`crate::haze`] pass projects it to screen and samples `s1206_n` like the
/// 360 `Sfx_DistortionType1` shader.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct HazeFx {
    /// World-space quad size in metres (slots 3/4).
    pub width: f32,
    pub height: f32,
    /// In-plane rotation, radians (slot 13 integrated over the node's life).
    pub angle: f32,
    /// Scene UV offset strength (slot 7, shader `c7.x`).
    pub strength: f32,
    /// Edge falloff exponent (slot 6, shader `c6.y`).
    pub power: f32,
    /// Normal-map UV phase (slots 9/10, shader `c9.x` / `c10.x`).
    pub normal_scale: Vec2,
    /// Output tint/alpha (slot 16, shader `c20`).
    pub color: Vec4,
}

/// A live action-107 radial-blur shockwave (`FXParticleAppearance_RadialBlur`, `0x835b3658`).
/// The [`crate::radial_blur`] pass projects the marker's world origin and applies
/// `Sfx_BlurType1.fpo`'s 8-sample radial blur over the authored 30->60 m radius.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct RadialBlurFx {
    /// World-space radius in metres (slots 3/4).
    pub radius_x: f32,
    pub radius_y: f32,
    /// Blur strength (slot 6, 1.0 -> 0.2 -> 0 on f0000766).
    pub strength: f32,
    /// Authored colour/alpha (slot 5).
    pub color: Vec4,
}

/// Animated blade hilt..tip segment supplied to an [`Sfx`] while a melee swing runs. FFX
/// action 61 beam models and action 40 ribbons use this instead of a static effect point.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct BladeSegment {
    pub hilt: Vec3,
    pub tip: Vec3,
}

impl BladeSegment {
    pub fn dir(&self) -> Vec3 {
        (self.tip - self.hilt).normalize_or(Vec3::NEG_Z)
    }

    pub fn length(&self) -> f32 {
        (self.tip - self.hilt).length()
    }
}

/// A playing effect. Effects end on their own when every node's life is over; [`Sfx::stop`]
/// ends the nodes that never would. The entity despawns when its effect ends.
#[derive(Component)]
pub struct Sfx {
    pub id: i32,
    /// Group intensity passed by the 360 slot player (`0x828923f8` f1). It is not a geometry
    /// scale: glide 131/120 keep scale 1.0 and modulate colour/emission strength only.
    pub intensity: f32,
    stopping: bool,
    run: Option<Run>,
}

impl Sfx {
    pub fn new(id: i32) -> Self {
        Self {
            id,
            intensity: 1.0,
            stopping: false,
            run: None,
        }
    }

    pub fn with_intensity(id: i32, intensity: f32) -> Self {
        Self {
            id,
            intensity,
            stopping: false,
            run: None,
        }
    }

    pub fn stop(&mut self) {
        self.stopping = true;
    }
}

/// An FFX effect point of a part: dummy colour byte 1, local +Z along the dummy's forward.
#[derive(Component)]
pub struct EffectPoint {
    pub id: u8,
    pub column: &'static str,
    /// Effects currently parented here, with the uniform scale last applied.
    playing: Vec<(i32, Entity, f32)>,
}

/// Spawns FFX effects triggered by animation TAE kind `0` events (360 `0x8289acd0`) on the
/// matching [`EffectPoint`] dummy socket.
fn tae_events(
    mut commands: Commands,
    motion: Option<Res<crate::pose::Motion>>,
    points: Query<(Entity, &EffectPoint)>,
) {
    let Some(motion) = motion else { return };
    for ev in &motion.tae_events {
        if let crate::pose::TaeFired::Ffx {
            ffx_id,
            dummy_id,
            scale,
        } = ev
        {
            if *ffx_id > 0 {
                // Prefer AC body/arm/rack sockets over weapon sockets when dummy IDs overlap
                // (e.g. bay-shift dummies 1/2 live on `arms`/`rack_*`).
                let target = points
                    .iter()
                    .find(|(_, p)| {
                        p.id == *dummy_id
                            && matches!(p.column, "arms" | "core" | "legs" | "rack_r" | "rack_l")
                    })
                    .or_else(|| points.iter().find(|(_, p)| p.id == *dummy_id));
                if let Some((entity, _)) = target {
                    commands.spawn((
                        Sfx::new(*ffx_id),
                        Transform::from_scale(Vec3::splat(*scale)),
                        Visibility::default(),
                        ChildOf(entity),
                    ));
                }
            }
        }
    }
}

/// Plays effect `.0` in front of the AC, again each time it ends (`--sfx <id>`).
#[derive(Resource)]
pub struct Preview(pub i32);

/// Spawns `rig`'s effect points under the part's `joints` (bone `i` is `joints[i]`, the last
/// joint carries dummies without a bone).
pub fn effect_points(
    commands: &mut Commands,
    rig: &acvd_render::Rig,
    joints: &[Entity],
    column: &'static str,
) {
    for e in &rig.effects {
        let Some(&joint) = e.bone.and_then(|b| joints.get(b)).or(joints.last()) else {
            continue;
        };
        let forward = mirror(Vec3::from(e.forward)).normalize_or(Vec3::Z);
        let transform = Transform::from_translation(mirror(Vec3::from(e.position)))
            .with_rotation(Quat::from_rotation_arc(Vec3::Z, forward));
        commands.spawn((
            EffectPoint {
                id: e.id,
                column,
                playing: Vec::new(),
            },
            transform,
            Visibility::default(),
            ChildOf(joint),
        ));
    }
}

fn mirror(v: Vec3) -> Vec3 {
    Vec3::new(-v.x, v.y, v.z)
}

// ---------------------------------------------------------------------------------------------
// Library: effect definitions, textures and models, loaded on first use.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MaterialKey {
    texture: Option<AssetId<Image>>,
    blend: Blend,
    /// Full-precision float bits: overbright HDR colours must not alias onto 1.0 after a
    /// `[u8; 4]` quantise (two distinct additive materials would share one handle).
    color: [u32; 4],
}

#[derive(Resource)]
struct Library {
    disc: Disc,
    effects: HashMap<i32, Option<Arc<Vec<Arc<NodeDef>>>>>,
    textures: HashMap<String, Option<Handle<Image>>>,
    models: HashMap<i32, Option<Arc<Vec<Part>>>>,
    /// Shared [`StandardMaterial`] cache keyed by `(texture, blend, quantized_srgba)` so particle
    /// clusters and static billboards/models reuse identical materials instead of allocating a
    /// new GPU material per spawned effect.
    shared_materials: HashMap<MaterialKey, Handle<StandardMaterial>>,
    packs: acvd_render::Packs,
    quad: Handle<Mesh>,
    /// Billboard quad with tangents, so a normal map can refract (action 43).
    #[allow(dead_code)]
    haze: Handle<Mesh>,
    dot: Handle<Image>,
    seed: u32,
}

/// One mesh of an sfx model, with a CPU copy for particle batches.
struct Part {
    mesh: Handle<Mesh>,
    texture: Option<Handle<Image>>,
    positions: Vec<Vec3>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    /// Model-space span along +Z, used to stretch a beam model from hilt to tip.
    z_min: f32,
    z_max: f32,
}

impl Part {
    fn z_span(&self) -> f32 {
        (self.z_max - self.z_min).max(0.001)
    }
}

fn setup(
    mut commands: Commands,
    dir: Res<Dir>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
) {
    let n = 32u32;
    let mut dot = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let d = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) / n as f32 * 2.0 - Vec2::ONE;
            let a = (1.0 - d.length()).clamp(0.0, 1.0);
            dot.extend([255, 255, 255, (a * a * 255.0) as u8]);
        }
    }
    let dot = Image::new(
        Extent3d {
            width: n,
            height: n,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        dot,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    let mut haze = Mesh::from(Rectangle::new(1.0, 1.0));
    // A camera-facing quad with a flat normal does not bend a head-on view. The normal map
    // only applies when the mesh has tangents.
    if let Err(err) = haze.generate_tangents() {
        warn!("heat-haze tangents: {err}");
    }
    commands.insert_resource(Library {
        disc: dir.0.clone(),
        effects: HashMap::new(),
        textures: HashMap::new(),
        models: HashMap::new(),
        shared_materials: HashMap::new(),
        packs: acvd_render::Packs::default(),
        quad: meshes.add(Rectangle::new(1.0, 1.0)),
        haze: meshes.add(haze),
        dot: images.add(dot),
        seed: 0x2545_f491,
    });
}

fn color_bits(c: Vec4) -> [u32; 4] {
    [c.x.to_bits(), c.y.to_bits(), c.z.to_bits(), c.w.to_bits()]
}

fn cached_material(
    cache: &mut HashMap<MaterialKey, Handle<StandardMaterial>>,
    texture: Option<Handle<Image>>,
    blend: Blend,
    color: Vec4,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    let key = MaterialKey {
        texture: texture.as_ref().map(|h| h.id()),
        blend,
        color: color_bits(color),
    };
    cache
        .entry(key)
        .or_insert_with(|| {
            materials.add(StandardMaterial {
                base_color: fx_color(color, blend),
                base_color_texture: texture,
                unlit: true,
                alpha_mode: match blend {
                    Blend::Alpha => AlphaMode::Blend,
                    Blend::Add => AlphaMode::Add,
                },
                double_sided: true,
                cull_mode: None,
                fog_enabled: false,
                ..default()
            })
        })
        .clone()
}

impl Library {
    fn effect(&mut self, id: i32) -> Option<Arc<Vec<Arc<NodeDef>>>> {
        let disc = &self.disc;
        self.effects
            .entry(id)
            .or_insert_with(|| {
                let read = || -> anyhow::Result<ffx::Effect> {
                    ffx::read(&vfs::open(disc, &format!("{EFFECTS}|f{id:07}.ffx"))?)
                };
                match read() {
                    Ok(e) => {
                        // Action-95 muzzle effects keep their visual nodes in the effect-level
                        // params1 list; action 95 itself is an empty 64-slot container. Other
                        // effects (action 14/79) keep them in the first state's actions.
                        let roots = nodes(&e.params1)
                            .into_iter()
                            .chain(
                                e.states
                                    .first()
                                    .into_iter()
                                    .flat_map(|s| &s.actions)
                                    .flat_map(|a| nodes(&a.params)),
                            )
                            .collect();
                        Some(Arc::new(roots))
                    }
                    Err(err) => {
                        warn!("sfx {id}: {err:#}");
                        None
                    }
                }
            })
            .clone()
    }

    fn texture(&mut self, id: i32, images: &mut Assets<Image>) -> Option<Handle<Image>> {
        if id <= 0 {
            return None;
        }
        // Distortion textures are stored as `s1206_n` (the normal map), not `s1206`.
        self.texture_named(&format!("s{id:04}"), images)
            .or_else(|| self.texture_named(&format!("s{id:04}_n"), images))
    }

    fn texture_named(&mut self, name: &str, images: &mut Assets<Image>) -> Option<Handle<Image>> {
        if let Some(t) = self.textures.get(name) {
            return t.clone();
        }
        let found = acvd_data::textures_named(name)
            .find(|t| t.pack.starts_with("model/sfx/"))
            .or_else(|| acvd_data::textures_named(name).next());
        let handle = match found.map(|t| self.packs.texture(&self.disc, t)) {
            Some(Ok(img)) => Some(images.add(img)),
            Some(Err(e)) => {
                warn!("sfx texture {name}: {e:#}");
                None
            }
            None => {
                warn!("sfx texture {name}: not on the disc");
                None
            }
        };
        self.textures.insert(name.to_owned(), handle.clone());
        handle
    }

    fn model(
        &mut self,
        id: i32,
        meshes: &mut Assets<Mesh>,
        images: &mut Assets<Image>,
    ) -> Option<Arc<Vec<Part>>> {
        if let Some(m) = self.models.get(&id) {
            return m.clone();
        }
        let loaded = match acvd_render::model(&self.disc, &format!("{MODELS}|s{id:04}.flv")) {
            Ok(l) => l,
            Err(e) => {
                warn!("sfx model {id}: {e:#}");
                self.models.insert(id, None);
                return None;
            }
        };
        let mut parts = Vec::new();
        for m in loaded {
            let positions: Vec<Vec3> = match m.mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
                Some(VertexAttributeValues::Float32x3(p)) => {
                    p.iter().map(|&p| Vec3::from(p)).collect()
                }
                _ => continue,
            };
            let uvs = match m.mesh.attribute(Mesh::ATTRIBUTE_UV_0) {
                Some(VertexAttributeValues::Float32x2(u)) => u.clone(),
                _ => vec![[0.0; 2]; positions.len()],
            };
            let indices = match m.mesh.indices() {
                Some(i) => i.iter().map(|i| i as u32).collect(),
                None => continue,
            };
            let texture = m
                .diffuse
                .as_deref()
                .and_then(|name| self.texture_named(name, images));
            let z_min = positions.iter().map(|p| p.z).fold(f32::MAX, f32::min);
            let z_max = positions.iter().map(|p| p.z).fold(f32::MIN, f32::max);
            parts.push(Part {
                mesh: meshes.add(m.mesh),
                texture,
                positions,
                uvs,
                indices,
                z_min,
                z_max,
            });
        }
        let parts = Some(Arc::new(parts));
        self.models.insert(id, parts.clone());
        parts
    }
}

// ---------------------------------------------------------------------------------------------
// Curves and param readers.

#[derive(Clone, Debug, Default)]
struct Curve {
    keys: Vec<(f32, f32)>,
    step: bool,
    cyclic: bool,
}

impl Curve {
    fn constant(v: f32) -> Self {
        Self {
            keys: vec![(0.0, v)],
            ..default()
        }
    }

    fn at(&self, t: f32) -> f32 {
        sample(&self.keys, t, self.step, self.cyclic, |a, b, f| {
            a + (b - a) * f
        })
        .unwrap_or(0.0)
    }
}

#[derive(Clone, Debug)]
struct ColorCurve {
    keys: Vec<(f32, Vec4)>,
    step: bool,
    cyclic: bool,
}

impl ColorCurve {
    fn at(&self, t: f32) -> Vec4 {
        sample(&self.keys, t, self.step, self.cyclic, |a, b, f| {
            a.lerp(b, f)
        })
        .unwrap_or(Vec4::ONE)
    }
}

/// Keyframes at seconds `keys[i].0`; `cyclic` repeats them over the last key's time.
fn sample<T: Copy>(
    keys: &[(f32, T)],
    t: f32,
    step: bool,
    cyclic: bool,
    lerp: impl Fn(T, T, f32) -> T,
) -> Option<T> {
    let (first, last) = (keys.first()?, keys.last()?);
    let t = if cyclic && last.0 > 0.0 {
        t.rem_euclid(last.0)
    } else {
        t
    };
    if t <= first.0 {
        return Some(first.1);
    }
    for w in keys.windows(2) {
        let (a, b) = (w[0], w[1]);
        if t < b.0 {
            return Some(if step || b.0 <= a.0 {
                a.1
            } else {
                lerp(a.1, b.1, (t - a.0) / (b.0 - a.0))
            });
        }
    }
    Some(last.1)
}

/// Sequence modes follow the runtime class order Step, Cyclic, Linear, LinearCyclic, Cubic,
/// CubicCyclic: float kinds 9..14, colour kinds 17..22; int kinds 3 step, 5 linear, 6 cyclic.
fn float_curve(p: Option<&Param>) -> Curve {
    let Some(p) = p else {
        return Curve::constant(0.0);
    };
    match &p.value {
        Value::Float(v) | Value::Tick(v) => Curve::constant(*v),
        Value::Int(v) => Curve::constant(*v as f32),
        Value::FloatKeys(k) => Curve {
            keys: k.clone(),
            step: matches!(p.kind, 9 | 10),
            cyclic: matches!(p.kind, 10 | 12),
        },
        Value::CubicKeys(k) => Curve {
            keys: k.iter().map(|(t, v)| (*t, v[0])).collect(),
            step: false,
            cyclic: p.kind == 14,
        },
        Value::IntKeys(k) => Curve {
            keys: k.iter().map(|(t, v)| (*t, *v as f32)).collect(),
            step: p.kind == 3,
            cyclic: p.kind == 6,
        },
        Value::FloatPair(a, b) | Value::TickPair(a, b) => Curve::constant((a + b) / 2.0),
        Value::Scaled(inner, _) => float_curve(Some(inner)),
        _ => Curve::constant(0.0),
    }
}

fn color_curve(p: Option<&Param>) -> ColorCurve {
    let one = |keys| ColorCurve {
        keys,
        step: false,
        cyclic: false,
    };
    let Some(p) = p else {
        return one(vec![(0.0, Vec4::ONE)]);
    };
    match &p.value {
        Value::Color(c) => one(vec![(0.0, Vec4::from(*c))]),
        Value::ColorKeys(k) => ColorCurve {
            keys: k.iter().map(|(t, c)| (*t, Vec4::from(*c))).collect(),
            step: matches!(p.kind, 17 | 18),
            cyclic: matches!(p.kind, 18 | 20),
        },
        Value::CubicColorKeys(k) => ColorCurve {
            keys: k.iter().map(|(t, c)| (*t, Vec4::from(c[0]))).collect(),
            step: false,
            cyclic: p.kind == 22,
        },
        Value::ScaledColor(inner, _) => color_curve(Some(inner)),
        _ => one(vec![(0.0, Vec4::ONE)]),
    }
}

/// A value sampled once per particle: a curve at the emitter's age times `1 ± spread`, or a
/// uniform range.
#[derive(Clone, Debug)]
enum Spread {
    Curve(Curve, f32),
    Range(f32, f32),
}

impl Spread {
    fn read(p: Option<&Param>) -> Self {
        match p.map(|p| &p.value) {
            Some(Value::Scaled(inner, s)) => Spread::Curve(float_curve(Some(inner)), *s),
            Some(Value::FloatPair(a, b) | Value::TickPair(a, b)) => Spread::Range(*a, *b),
            None => Spread::Curve(Curve::constant(1.0), 0.0),
            _ => Spread::Curve(float_curve(p), 0.0),
        }
    }

    fn sample(&self, t: f32, rng: &mut Rng) -> f32 {
        match self {
            Spread::Curve(c, s) => c.at(t) * (1.0 + s * rng.signed()),
            Spread::Range(a, b) => rng.range((*a, *b)),
        }
    }
}

fn param(l: &ParamList, i: usize) -> Option<&Param> {
    l.params.get(i)
}

fn tick(l: &ParamList, i: usize) -> f32 {
    match l.get(i) {
        Some(Value::Tick(t) | Value::Float(t) | Value::TickPair(t, _) | Value::FloatPair(t, _)) => {
            *t
        }
        Some(Value::Int(i)) => *i as f32,
        _ => 0.0,
    }
}

fn int(l: &ParamList, i: usize) -> i32 {
    match l.get(i) {
        Some(Value::Int(v) | Value::Id(v)) => *v,
        Some(Value::IntKeys(k)) => k.first().map_or(0, |k| k.1),
        _ => 0,
    }
}

/// FFX `Arg(group, index)` (param kinds 44..47, 59, 60, 66, 71, 87) is a reference into the
/// effect instance's argument bank. The arg forwarder `0x830f0080`/`0x830f03a8` resolves it
/// through `0x8311f258`, which serves banks 1 (ints at `+0x50`), 2 (floats at `+0x7c`) and 3
/// (vectors at `+0x90`/`+0x80`) and returns null for every other group. The shipped boost
/// effects author `Arg(5,0)` on actions 10/28/71; a handler that reads the slot gets the raw
/// `(group, index)` pair so the null bank-5 reference is accounted for without inventing a
/// value. 0x835b1548 never indexes slot 0, so it is inert on action 71.
fn arg(l: &ParamList, i: usize) -> (i32, i32) {
    match l.get(i) {
        Some(Value::Arg(group, index)) => (*group, *index),
        _ => (0, 0),
    }
}

fn pair(l: &ParamList, i: usize) -> (f32, f32) {
    match l.get(i) {
        Some(Value::FloatPair(a, b) | Value::TickPair(a, b)) => (*a, *b),
        Some(Value::IntPair(a, b)) => (*a as f32, *b as f32),
        Some(Value::Float(v) | Value::Tick(v)) => (*v, *v),
        _ => (0.0, 0.0),
    }
}

fn tint(l: &ParamList, i: usize) -> (Vec4, Vec4) {
    match l.get(i) {
        Some(Value::ColorPair(a, b)) => (Vec4::from(*a), Vec4::from(*b)),
        Some(Value::Color(c)) => (Vec4::from(*c), Vec4::from(*c)),
        _ => (Vec4::ONE, Vec4::ONE),
    }
}

fn action(l: &ParamList, i: usize) -> Option<(i32, &ParamList)> {
    match l.get(i) {
        Some(Value::Node(id, list)) if *id != 0 => Some((*id, list)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Definitions read from the effect tree.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Blend {
    Add,
    Alpha,
}

/// Blend slot values: 2 on smoke (alpha), 4 on flames and flashes (additive). Others are drawn
/// additive.
fn blend(v: i32) -> Blend {
    if v == 2 {
        Blend::Alpha
    } else {
        Blend::Add
    }
}

/// Node transform action 36 (offset xyz, rotation xyz in degrees, then their random ranges) or
/// 35 (offset, rotation).
#[derive(Clone, Debug, Default)]
struct Xf {
    offset: Vec3,
    rotation: Vec3,
    offset_rand: Vec3,
    rotation_rand: Vec3,
}

impl Xf {
    fn read(a: Option<(i32, &ParamList)>) -> Self {
        let Some((id, l)) = a else {
            return Self::default();
        };
        let v3 = |i| Vec3::new(tick(l, i), tick(l, i + 1), tick(l, i + 2));
        match id {
            36 => Self {
                offset: v3(0),
                rotation: v3(3),
                offset_rand: v3(6),
                rotation_rand: v3(9),
            },
            35 => Self {
                offset: v3(0),
                rotation: v3(3),
                ..default()
            },
            _ => Self::default(),
        }
    }

    fn sample(&self, rng: &mut Rng) -> Affine3A {
        let mut r3 = || Vec3::new(rng.signed(), rng.signed(), rng.signed());
        let o = self.offset + self.offset_rand * r3();
        let r = (self.rotation + self.rotation_rand * r3()) * (PI / 180.0);
        Affine3A::from_rotation_translation(
            Quat::from_euler(EulerRot::YXZ, -r.y, r.x, -r.z),
            mirror(o),
        )
    }
}

/// Flipbook: `cols` columns, `total` frames row by row, frame index from `key` (wrapping).
#[derive(Clone, Debug, Default)]
struct Frames {
    cols: u32,
    total: u32,
    key: Curve,
}

impl Frames {
    fn new(cols: i32, total: i32, key: Option<&Param>) -> Self {
        Self {
            cols: cols.max(1) as u32,
            total: total.max(1) as u32,
            key: float_curve(key),
        }
    }

    fn rect(&self, t: f32, start: f32) -> (Vec2, Vec2) {
        if self.total <= 1 {
            return (Vec2::ZERO, Vec2::ONE);
        }
        let rows = self.total.div_ceil(self.cols);
        let f = ((self.key.at(t) + start).floor().max(0.0) as u32) % self.total;
        let scale = Vec2::new(1.0 / self.cols as f32, 1.0 / rows as f32);
        (
            Vec2::new((f % self.cols) as f32, (f / self.cols) as f32) * scale,
            scale,
        )
    }
}

/// Action-59 slots that `0x835b8840` reads and stores but that the camera-facing path of
/// `0x835b9768` does not evaluate for these effects. They are kept so the audit sees every
/// authored slot and the tests can pin the traced values; the draw only consumes the fields
/// on [`Look::Billboard`].
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
struct BillboardExtra {
    /// Slot 12 `def+0x24`: second texture id. The clone `0x8319a200` at `0x8319a2b4` picks
    /// technique 3/5 (alpha/add with a second sampler) when this is non-zero.
    second_texture: i32,
    /// Slot 13 `def+0xa0`: forwarded by the node update `0x83199db8` at `0x8319a010`.
    material_arg0: i32,
    /// Slot 14 `def+0xa4`: forwarded by `0x83199ec0`/`0x8319a068`.
    material_arg1: i32,
    /// Slot 16 `def+0x50`: evaluated at `0x835b99a8` and consumed by the frame/UV path at
    /// `0x835ba378` (the boost effects author a single zero key).
    uv_curve: Curve,
    /// Slot 17 `def+0x18`.
    anchor: f32,
    /// Slot 20 `def+0x60`: only accepted as an int-key track (`0x835b8a5c`, kind 3); the
    /// boost effects author a pair and `0x835b8b5c` substitutes the empty default.
    frame_range: (i32, i32),
    /// Slot 23 `def+0x48`: pair track (boost effects author `(1,1)`).
    uv_scale: (f32, f32),
    /// Slot 24 `def+0xb0`: the draw branches on `fade < 0` at `0x835b9f0c`; the boost effects
    /// author -1 (simple quad path).
    fade: f32,
    /// Slot 29 `def+0xb4` bit 1: the draw takes the multi-texture corner path at `0x835ba54c`.
    flag29: i32,
    /// Slots 25/26 `def+0x70`/`0x78`: only accepted as kind-6 int tracks (`0x835b8c04`,
    /// `0x835b8c68`); the boost effects author float keys and the default track is used.
    loop_a: Curve,
    loop_b: Curve,
    /// Slot 27 `def+0xa8`.
    depth: f32,
    /// Slot 28 tick and slots 31/32/34. `0x835b8840` never indexes offsets `0x70`/`0x7c`/
    /// `0x80`/`0x88`; the cluster-billboard reader `0x835b1548` (action 71) does.
    tick: f32,
    flag31: i32,
    curve32: Curve,
    flag34: i32,
    /// Slots 18/19/30/33/35/36/37: never indexed by `0x835b8840` (the action-71 reader
    /// `0x835b1548` reads 18/19/30/31/32/35); parsed so the audit accounts for every
    /// authored slot in the shared 38-slot FFX param list.
    tail: [i32; 7],
}

/// Action 61 `AppFxParticleAppearance_Model` slots that the reader `0x8311a928` copies into
/// the runtime action object but the mode-2 draw `0x82c711d8` does not evaluate for the
/// ac_boost effects. The reader is registered for ids 3 and 61 by `0x82c70750` through
/// `0x8311c650` and writes the runtime object at `def+0x18..0xcc`:
/// `[10]`->`+0x4c`, `[11]`->`+0x50`, `[12]`->`+0x54`, `[13]`->`+0x60`, `[14]`->`+0x58`,
/// `[19]`->`+0xc0`, `[20]`->`+0xc4`, `[22]/[24]`->`+0x90`, `[23]/[25]`->`+0x98`,
/// `[26]`->`+0x30`, `[27]`->`+0x5c`, `[28]`->`+0x18`, `[31]`->`+0x80`, `[32]`->`+0x88`,
/// `[33]`->`+0x2c`, `[34]`->`+0xc8`. The constructor `0x82c6f6b0` consumes slots 10/11/12
/// (`0x82c6f0d0`, `0x82c6f808`, `0x82bda760`) and 13/14/15/16/17 (per-part frame track
/// gated by `[13] != 0`, `0x82c6f7b8`); every ac_boost effect authors `[13] = (0,0)`, so that
/// track is skipped. Slot 20 is clamped to `0..0x20` into the render state by `0x82c6f3c0`;
/// slot 33 sets the instance `+0x30` flag at `0x82c6fd04`; slots 19/27/28/31/32/34 have no
/// consumer in `0x82c6f000..0x82c72000` (fields.csv `0xc0`/`0x5c`/`0x18`/`0x80`/`0x88`/
/// `0xc8` reads are absent). `0x8311a928` stops at slot 34, so `35..=54` are the shared action
/// tail, never indexed by the model class; they are parsed so the audit accounts for the whole
/// 55-slot list.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
struct ModelExtra {
    /// Slot 10 `def+0x4c`: second model id passed to the model resource lookup
    /// `0x82cfca50` from `0x82c6f0d0` (0 on every ac_boost action 61).
    second_model: i32,
    /// Slot 11 `def+0x50`: model-part id handed to `0x82bda760` by `0x82c6f0f0`.
    part: i32,
    /// Slot 12 `def+0x54`: non-zero becomes the boolean `r5` argument of `0x82bda760`
    /// (`0x82c6f844`/`0x82c6f854`).
    part_flag: i32,
    /// Slot 13 `def+0x60`: TickPair gate for the per-part frame track; `(0,0)` skips it at
    /// `0x82c6f844`/`0x82c6f9bc`.
    part_span: (f32, f32),
    /// Slot 14 `def+0x58`: float `f3` argument of `0x82bda760` (`0x82c6f874`).
    part_anim: f32,
    /// Slot 19 `def+0xc0`: stored by `0x8311a928`, never read by the model class.
    render_flag: i32,
    /// Slot 20 `def+0xc4`: clamped to `0..0x20` and written to the six render-state words
    /// by `0x82c6f3c0`.
    render_state: i32,
    /// Slot 22 `def+0x90`: float-key sequence copied as the initial-tick track of the slot-24
    /// sequence (copy at `0x82c6f398`); not read by the mode-2 draw.
    uv_curve: Curve,
    /// Slot 24 `def+0x90`: `FXFloatSequenceParamWithInitialTick` range.
    uv_range: (f32, f32),
    /// Slot 23 `def+0x98`: float-key sequence for the slot-25 track.
    uv_curve2: Curve,
    /// Slot 25 `def+0x98`: sequence range (copy at `0x82c6f4d4`).
    uv_range2: (f32, f32),
    /// Slot 26 `def+0x30`: with slot 8 selects instance flag `+0x31` at `0x82c6fd04`
    /// (`0x82c6fd14`..`0x82c6fd38`).
    flag26: i32,
    /// Slot 27 `def+0x5c`: evaluated by `0x8311a928` and stored; no class consumer.
    tick27: f32,
    /// Slot 28 `def+0x18`: reader `+0x18`, no class consumer.
    time28: f32,
    /// Slot 31 `def+0x80`: sequence copied by `0x82c6f5d8`; not read by the mode-2 draw.
    curve31: Curve,
    /// Slot 32 `def+0x88`: sequence copied by `0x82c6f65c`.
    curve32: Curve,
    /// Slot 33 `def+0x2c`: non-zero sets instance `+0x30` at `0x82c6fd04`.
    flag33: i32,
    /// Slot 34 `def+0xc8`: only read when the action has more than 34 params; no class
    /// consumer.
    float34: f32,
    /// Slots 29/30 and 35..=54: not indexed by `0x8311a928`; parsed so the audit accounts
    /// for the whole list. Slots 35..=54 are the shared action tail (tick -1/60, flags 1/1/0,
    /// curves 1.0/5.0), pinned by the disc tests.
    tail_tick: f32,
    tail_ints: [i32; 13],
    tail_curves: [Curve; 8],
}

/// Action-61 scale clamp: `0x83104390` only appends the range pair when the clamp value is not
/// 1.0, and the pair is `(min(v,1), max(v,1)-min(v,1))`.
fn clamp_scale(value: f32, clamp: f32) -> f32 {
    if clamp == 1.0 || clamp <= 0.0 {
        value
    } else {
        value.clamp(clamp.min(1.0), clamp.max(1.0))
    }
}

/// What a static node draws.
#[derive(Clone, Debug)]
enum Look {
    Billboard {
        texture: i32,
        blend: Blend,
        width: Curve,
        height: Curve,
        /// Slot 3 `def+0x30`: width multiplier, evaluated next to the particle width in
        /// `0x835b9768` at `0x835b9950`.
        width_scale: f32,
        /// Slot 4 `def+0x38`: height multiplier (`0x835b9970`).
        height_scale: f32,
        /// Slot 5 `def+0xb4` bit 0: height takes the width value (`0x835b9954`).
        uniform: bool,
        /// Slot 6 `def+0x28`: `orientationType` in the draw `0x835b97b0` (1 = camera-facing;
        /// 2/3/5 permute the quad corners, 4 uses the particle matrix). The boost effects
        /// all author 1.
        #[allow(dead_code)]
        orientation: i32,
        /// Slot 7 `def+0x2c`: forwarded by the clone `0x8319a200` (`0x8319a3cc`/`0x8319a3ec`)
        /// to the render resource manager beside the texture.
        #[allow(dead_code)]
        draw_mode: i32,
        color: ColorCurve,
        frames: Frames,
        rotation: (f32, f32),
        spin: Curve,
        /// Slots 12/13/14/16/17/20/23/24/25/26/27 and the action-71-only tail; see
        /// [`BillboardExtra`].
        #[allow(dead_code)]
        extra: BillboardExtra,
    },
    Model {
        model: i32,
        blend: Blend,
        scale: [Curve; 3],
        /// Slots 4/5/6: per-axis scale clamp around 1.0. `0x83104390` appends a
        /// `(min(v,1), max(v,1)-min(v,1))` range pair to the serialized X/Y/Z curve when
        /// `v != 1.0`; `1.0` writes no pair, leaving the curve unclamped.
        scale_clamp: [f32; 3],
        /// Slot 7 = 1: Y and Z take the X curve (def `+0xcc` in the mode-2 draw `0x82c711d8`).
        uniform: bool,
        color: ColorCurve,
        frames: Frames,
        /// Slot 18 `def+0x70`: int-pair start-frame range added to the slot-15 frame curve
        /// in the draw (`0x82c715d0`); sampled once at birth.
        frame_start: (f32, f32),
        /// Slot 21 `def+0x24`: draw-mode switch `0x82c70860`. Every ac_boost action 61
        /// authors 2, the plain authored-transform path at `0x82c711d8`.
        draw_mode: i32,
        /// Slots the action-61 reader stores but the mode-2 draw does not evaluate, plus the
        /// shared action tail; see [`ModelExtra`].
        #[allow(dead_code)]
        extra: ModelExtra,
    },
    Light {
        color: ColorCurve,
        radius: Curve,
    },
    /// Action 43 heat haze: a camera-facing quad that refracts the scene through `texture`
    /// (the normal map). Width and height are metres. Slots 6..13 are the shader's
    /// `DL_FREG_006..013` constants (`sheets/ffx_actions.csv` row 43); slot 16 is `c20`.
    Haze {
        /// Slot 0 `def+0x2c`: technique family. The parser `0x831992d0` compares it to 1/2/3
        /// at `0x831994c4`; 1 selects `Sfx_DistortionType1` (technique 0xd) and 0 selects
        /// `Sfx_DistortionType0` (0xc) when slot 18 is zero.
        #[allow(dead_code)]
        variant: i32,
        /// Slot 1 `def+0x30`: source track group for the parser's `+0x14/+0x18/+0x1c`
        /// appearance tracks at `0x8319960c`: 1 -> slots 10/11/12, 2 -> slots 18/19/20,
        /// otherwise 10/11/13.
        #[allow(dead_code)]
        track_mode: i32,
        /// Slot 2 `def+0x34`: billboard orientation selector switched by the draw
        /// `0x83198900` at `0x83198cb0` (0 -> `0x83198e04`, 1 -> `0x83198d5c`,
        /// 2 -> `0x83198cc8`; values >= 3 assert). Every ac_boost use is 1.
        #[allow(dead_code)]
        orientation: i32,
        width: Curve,
        height: Curve,
        /// Slot 5 `def+0x18`: static fallback paired with the slot-8 track. The builder
        /// `0x835b7860` passes the slot-5 min/max range and the slot-8 track to
        /// `0x83103108`/`0x83104390` (slots 3/4 pair with tracks 6/7 the same way).
        #[allow(dead_code)]
        falloff: Curve,
        curve6: Curve,
        curve7: Curve,
        /// Slot 8 `def+0x4c`: animated track evaluated by the draw and `c8.x` for the
        /// no-normal `Sfx_DistortionType0/3/4` techniques.
        #[allow(dead_code)]
        curve8: Curve,
        curve9: Curve,
        curve10: Curve,
        /// Slot 11 `def+0x64`: track used only by the slot-0==0 (Type0) variant; the builder
        /// at `0x835b7c84` swaps it for the slot-12/13 pair when slot 0 != 0.
        #[allow(dead_code)]
        curve11: Curve,
        /// Slot 12 `def+0x74`: track used by the slot-0!=0 (Type1) variant (`0x835b7d10`).
        #[allow(dead_code)]
        curve12: Curve,
        spin: Curve,
        #[allow(dead_code)]
        texture: i32,
        /// Slot 15 `def+0xa4`: packed material value handed to `0x82c6b0a8` (register 0x14)
        /// by the draw.
        #[allow(dead_code)]
        slot15: i32,
        color: ColorCurve,
        /// Slot 17 (int curve): parser index for the extra track methods at `0x8319999x`;
        /// 0 on every shipped action-43 use.
        #[allow(dead_code)]
        slot17: i32,
        /// Slot 18 `def+0x24`: the parser's `target+4`; non-zero switches the technique to the
        /// distortion-colour-sampler variants 0x10/0x11 (Type4/5). 249 of 250 uses are 0.
        #[allow(dead_code)]
        color_sampler: Curve,
        /// Slot 19 (int curve): the parser's second branch selector at `0x83199990`;
        /// 0 on every shipped use.
        #[allow(dead_code)]
        slot19: Curve,
        /// Slot 20 `def+0x6c`: track evaluated by the draw (`0x83198f2c`..`0x83198f68`) and
        /// the parser's mode-2 source track (`0x831997e4`).
        #[allow(dead_code)]
        curve20: Curve,
        /// Slot 21 `def+0x18`: float stored by the builder; the draw never reads it.
        #[allow(dead_code)]
        slot21: f32,
        /// Slot 22: no accessor in the action-43 class (the builder stops at the slot-21
        /// accessor `0x835b760c`), but authored 1/0 on the boosted effects.
        #[allow(dead_code)]
        flag22: i32,
        /// Slot 23 (int curve): no accessor in the action-43 class; always 0 on the disc.
        #[allow(dead_code)]
        slot23: Curve,
    },
    /// Action 107 (`0x6b`): `FXParticleAppearance_RadialBlur` (360 `0x83197ba0` -> `0x831971b0`
    /// -> `0x835b3658`, `FXParticleAppearance_RadialBlur.cpp`). Post-process radial blur ring,
    /// not a world-space additive billboard: `radius` is slots 3/4 (metres), `strength` slot 6,
    /// `color` slot 5, and the [`crate::radial_blur`] pass applies the scene blur.
    RadialBlur {
        #[allow(dead_code)]
        texture: i32,
        radius: [Curve; 2],
        strength: Curve,
        color: ColorCurve,
    },
    /// Action 40 ribbon trail: a camera-facing strip left by the parent's world position. Slots
    /// follow `sheets/ffx_actions.csv` row `40` (f0000134: texture s1847, 0.06 m wide, sample
    /// every 1/60 s, 1 s life, 16 segments, white alpha 0.235).
    Ribbon {
        texture: i32,
        blend: Blend,
        width: Curve,
        interval: f32,
        life: f32,
        segments: usize,
        /// Seconds of sample age the segment alpha fades over (slot 15, `def+0x1c`).
        fade: f32,
        color: ColorCurve,
    },
}

/// `s4014` (standard laser blade, 4104/4211) and `s4171` (Moonlight/Another Moon,
/// 4211/4216) are the long energy-core meshes stretched along the live hilt..tip.
/// FFX paths from `ffxtree --params`: f4104 state 0 action 87 -> node 2101 action 79 ->
/// spawner 2024 action 14 -> node 2101 action 61 (4014); f4211/f4216 also carry a
/// state-0 action 40 node (texture 4150) for the swept slash ribbon.
fn is_blade_beam_model(id: i32) -> bool {
    matches!(id, 4014 | 4171)
}

fn look(id: i32, l: &ParamList) -> Option<Look> {
    let p = |i| param(l, i);
    Some(match id {
        59 => Look::Billboard {
            texture: int(l, 0),
            // The clone `0x8319a200` selects technique 4/5 when slot 15 is non-zero and
            // 2/3 when it is zero (`0x8319a320`, `0x8319a38c`); action 71 authors the same
            // enum as slot 5 (2 = smoke alpha, 4 = flame add), so 4/5 are additive.
            blend: if int(l, 15) != 0 {
                Blend::Add
            } else {
                Blend::Alpha
            },
            width: float_curve(p(1)),
            height: float_curve(p(2)),
            width_scale: tick(l, 3),
            height_scale: tick(l, 4),
            uniform: int(l, 5) != 0,
            orientation: int(l, 6),
            draw_mode: int(l, 7),
            color: color_curve(p(8)),
            frames: Frames::new(int(l, 9), int(l, 10), p(11)),
            rotation: pair(l, 21),
            spin: float_curve(p(22)),
            extra: BillboardExtra {
                second_texture: int(l, 12),
                material_arg0: int(l, 13),
                material_arg1: int(l, 14),
                uv_curve: float_curve(p(16)),
                anchor: tick(l, 17),
                frame_range: if param(l, 20).is_some_and(|p| p.kind == 3) {
                    let (a, b) = pair(l, 20);
                    (a as i32, b as i32)
                } else {
                    (0, 0)
                },
                uv_scale: pair(l, 23),
                fade: tick(l, 24),
                flag29: int(l, 29),
                loop_a: float_curve(p(25)),
                loop_b: float_curve(p(26)),
                depth: tick(l, 27),
                tick: tick(l, 28),
                flag31: int(l, 31),
                curve32: float_curve(p(32)),
                flag34: int(l, 34),
                tail: [
                    int(l, 18),
                    int(l, 19),
                    int(l, 30),
                    int(l, 33),
                    int(l, 35),
                    int(l, 36),
                    int(l, 37),
                ],
            },
        },
        107 => Look::RadialBlur {
            texture: int(l, 2),
            radius: [float_curve(p(3)), float_curve(p(4))],
            strength: float_curve(p(6)),
            color: color_curve(p(5)),
        },
        61 => Look::Model {
            model: int(l, 0),
            blend: blend(int(l, 8)),
            scale: [float_curve(p(1)), float_curve(p(2)), float_curve(p(3))],
            scale_clamp: [tick(l, 4), tick(l, 5), tick(l, 6)],
            uniform: int(l, 7) == 1,
            color: color_curve(p(9)),
            frames: Frames::new(int(l, 16), int(l, 17), p(15)),
            frame_start: pair(l, 18),
            draw_mode: int(l, 21),
            extra: ModelExtra {
                second_model: int(l, 10),
                part: int(l, 11),
                part_flag: int(l, 12),
                part_span: pair(l, 13),
                part_anim: tick(l, 14),
                render_flag: int(l, 19),
                render_state: int(l, 20),
                uv_curve: float_curve(p(22)),
                uv_range: pair(l, 24),
                uv_curve2: float_curve(p(23)),
                uv_range2: pair(l, 25),
                flag26: int(l, 26),
                tick27: tick(l, 27),
                time28: tick(l, 28),
                curve31: float_curve(p(31)),
                curve32: float_curve(p(32)),
                flag33: int(l, 33),
                float34: tick(l, 34),
                tail_tick: tick(l, 35),
                tail_ints: [
                    int(l, 29),
                    int(l, 30),
                    int(l, 36),
                    int(l, 37),
                    int(l, 38),
                    int(l, 39),
                    int(l, 40),
                    int(l, 41),
                    int(l, 42),
                    int(l, 45),
                    int(l, 49),
                    int(l, 51),
                    int(l, 54),
                ],
                tail_curves: [
                    float_curve(p(43)),
                    float_curve(p(44)),
                    float_curve(p(46)),
                    float_curve(p(47)),
                    float_curve(p(48)),
                    float_curve(p(50)),
                    float_curve(p(52)),
                    float_curve(p(53)),
                ],
            },
        },
        24 => Look::Light {
            color: color_curve(p(0)),
            radius: float_curve(p(2)),
        },
        // f0000300 node 1: 1.5 m, normal map 1206, 1.35 m out the nozzle. The 360
        // `Sfx_DistortionType1.fpo` constant table maps slots 6/7/9/10 straight to
        // `DL_FREG_006/007/009/010` and slot 16 to `DL_FREG_020`; `0x835b7330` reads
        // slots 0..21 in order and `0x835b9580` builds the billboard from slots 3/4/13.
        // Slot 0 picks the technique family (1 = Type1), slot 18 the colour-sampler
        // variants, slot 1 the parser's source-track group, and slot 2 the draw's
        // orientationType (`0x83198cb0`).
        43 => Look::Haze {
            variant: int(l, 0),
            track_mode: int(l, 1),
            orientation: int(l, 2),
            width: float_curve(p(3)),
            height: float_curve(p(4)),
            falloff: float_curve(p(5)),
            curve6: float_curve(p(6)),
            curve7: float_curve(p(7)),
            curve8: float_curve(p(8)),
            curve9: float_curve(p(9)),
            curve10: float_curve(p(10)),
            curve11: float_curve(p(11)),
            curve12: float_curve(p(12)),
            spin: float_curve(p(13)),
            texture: int(l, 14),
            slot15: int(l, 15),
            color: color_curve(p(16)),
            slot17: int(l, 17),
            color_sampler: float_curve(p(18)),
            slot19: float_curve(p(19)),
            curve20: float_curve(p(20)),
            slot21: tick(l, 21),
            flag22: int(l, 22),
            slot23: float_curve(p(23)),
        },
        // f0000134 child node: s1847 cloud texture, 0.06 m wide, sample every tick, 1 s trail
        // life, 16 segments, white alpha 0.235. The camera-facing strip trails the parent
        // effect point (a core/arm dummy during the air glide).
        40 => Look::Ribbon {
            texture: int(l, 0),
            blend: blend(int(l, 6)),
            width: float_curve(p(7)),
            interval: tick(l, 9).max(1.0 / 240.0),
            life: tick(l, 10).max(0.0),
            segments: int(l, 12).max(1) as usize,
            // Slot 15 is the age span the segment alpha fades over (`def+0x1c`, 0x83197e90:
            // `1 - clamp((cur - prev) / def[0x1c])`). f0000134 stores 0.5 s.
            fade: tick(l, 15),
            color: color_curve(p(16)),
        },
        _ => return None,
    })
}

/// The technique index the 360 action-43 parser selects (`0x831992d0`).
///
/// Slot 0 (`def+0x2c`) is compared to 1/2/3 at `0x831994c4`: 1 -> 0xd/0x11, 2 -> 0xf,
/// 3 -> 0xe, otherwise 0xc/0x10. Slot 18 (`def+0x24`, evaluated as `target+4`) picks the
/// distortion-colour-sampler variant: 0 -> Type1/Type3/Type0, non-zero -> Type5/Type4.
/// The technique maps 1:1 to the `shader/ffx_shader.bnd` entries `Sfx_DistortionType0..5`
/// (0xc..0x11), whose constants are `c6/c7/c8` (Type0/3/4), `c6/c7/c9/c10` (Type1/5) and
/// `c6/c7/c9..c13` (Type2).
fn haze_technique(variant: i32, color_sampler: bool) -> i32 {
    match variant {
        1 => {
            if color_sampler {
                0x11
            } else {
                0xd
            }
        }
        2 => 0xf,
        3 => 0xe,
        _ => {
            if color_sampler {
                0x10
            } else {
                0xc
            }
        }
    }
}

/// Build the action-40 Tracer strip from time-stamped history samples.
///
/// The 360 per-segment update (`0x83197e90`) writes one vertex pair per `segments` sample and
/// evaluates width, colour and alpha from *that sample's* age (`r5+0x10`), not from the node's
/// current age; the alpha fades over `def[0x1c]` (`slot 15`). The strip UVs are
/// `(u across width, v along length)` (`0x83110dd0`: both side vertices share `V`). Vertices are
/// relative to `head`, which is the current effect-point world position.
#[allow(clippy::too_many_arguments)]
fn ribbon_batch(
    pts: &[(f32, Vec3)],
    head: Vec3,
    t: f32,
    life: f32,
    fade_span: f32,
    segments: usize,
    width: &Curve,
    color: &ColorCurve,
    k: f32,
    camera: Vec3,
    blend: Blend,
) -> Batch {
    let mut b = Batch::default();
    let n = pts.len();
    if n < 2 {
        return b;
    }
    // Keep at most `segments` spans by walking the history at an even stride.
    let count = (segments.max(1) + 1).min(n);
    let pick = |i: usize| -> (f32, Vec3) {
        if count == n {
            pts[i]
        } else {
            pts[(i * (n - 1)) / (count - 1)]
        }
    };
    for i in 0..count {
        let (st, p) = pick(i);
        let (_, prev) = pick(i.saturating_sub(1));
        let (_, next) = pick((i + 1).min(count - 1));
        let age = (t - st).clamp(0.0, life);
        let tangent = (next - prev).normalize_or_zero();
        // The 360 strip emitter (`0x83110dd0` / `0x83118b68`) crosses the trail tangent with
        // the view/up tangent pair, not one camera side vector. Emit both perpendicular
        // planes so a 0.06 m glide contrail never disappears edge-on.
        let mut side = tangent.cross(camera - p);
        if side.length_squared() < 1e-8 {
            side = tangent.cross(Vec3::Y);
        }
        if side.length_squared() < 1e-8 {
            side = Vec3::X;
        }
        let half = (width.at(age) * k).max(0.0) * 0.5;
        let side_a = side.normalize() * half;
        let side_b = tangent.cross(side_a).normalize_or_zero() * half;
        let v = if life > 0.0 {
            (age / life).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let c = color.at(age);
        let a = if fade_span > 0.0 {
            (1.0 - age / fade_span).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let col = vertex_color([c.x, c.y, c.z, c.w * a], blend);
        for s in [side_a, side_b] {
            b.pos.push((p - head - s).to_array());
            b.pos.push((p - head + s).to_array());
            b.uv.push([0.0, v]);
            b.uv.push([1.0, v]);
            b.color.push(col);
            b.color.push(col);
        }
    }
    for i in 0..count - 1 {
        // Four vertices per sample: two for each crossed plane.
        let a = (i * 4) as u32;
        b.index.extend([a, a + 1, a + 4, a + 1, a + 5, a + 4]);
        let c = a + 2;
        b.index.extend([c, c + 1, c + 4, c + 1, c + 5, c + 4]);
    }
    b
}

#[derive(Clone, Debug)]
enum Shape {
    Quad { texture: Option<i32>, blend: Blend },
    Model(i32),
}

/// Action 71 `FXClusterAppearance_Billboard`, action-71-only slots. The reader `0x835b1548`
/// indexes the action's param array at `4*slot` and stores the results into the appearance:
/// `[1]`->`+0x2c` texture, `[2]`->`+0x30`, `[3]`->`+0x18/+0x1c/+0x20` life, `[4]`->`+0x34`,
/// `[5]`->`+0x38`, `[6]` columns->`+0x90`, `[7]` frames->`+0x94`, `[8]` start frame,
/// `[9]` frame keys, `[10]/[11]` width/height, `[12]` colour, `[13]` tint,
/// `[14]/[15]/[16]` roll ranges, `[17]/[18]`, `[19]/[20]`, `[21]/[22]` spin curve/range,
/// `[23]`->`+0x24`, `[24]`->`+0xfc`, `[25]`->`+0x100`, `[26]`->`+0x104`, `[27]`->`+0x10c`,
/// `[28]`->`+0x3c`, `[29]/[30]`->technique `+0xe8`, `[31]`->`+0x114` bit 1, `[32]`->`+0x28`
/// and `[35]`->`+0x108` (read only when the action has more than 35 params). Slots
/// `0`, `33`, `34` and `36..=43` are never indexed by `0x835b1548`; they are kept so the
/// audit accounts for the whole 44-slot list and the tests pin the disc values.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
struct ClusterBillboard {
    /// Slot 0 `Arg(5,0)`. The appearance reader never indexes slot 0; bank 5 is not one of
    /// the three banks `0x8311f258` serves, so the reference is null on the disc effects.
    spawner: (i32, i32),
    /// Slot 2 `+0x30`: with slot 30 it picks the draw technique at `0x835b25a4`.
    second_texture: i32,
    /// Slot 4 `+0x34`: orientationType; the draw switch `0x835b2b34` handles 1..5, and every
    /// boost effect authors 1 (camera-facing).
    orientation: i32,
    /// Slots 14/15: X/Y start-roll ranges. Slot 16 is the Z roll used by `ParticleLook::rotation`.
    roll_x: (f32, f32),
    roll_y: (f32, f32),
    /// Slots 17/18 and 19/20: X/Y spin curves and per-particle ranges. Slots 21/22 are the Z
    /// spin used by `ParticleLook::spin`/`spin_range`.
    spin_x: (Curve, (f32, f32)),
    spin_y: (Curve, (f32, f32)),
    /// Slot 23 `+0x24`: the update `0x83196a6c` reads it as a track selector.
    track: i32,
    /// Slots 24/25/26 `+0xfc`/`+0x100`/`+0x104`: secondary track ages. The update samples a
    /// track at `[24]` (`0x83196c0c`) and, when slot 30 is `>= 1.0`, at `[25]`
    /// (`0x83196c64`/`0x83196c78`).
    track_ages: [i32; 3],
    /// Slot 27 `+0x10c`.
    track_time: i32,
    /// Slot 28 `+0x3c`.
    flag28: i32,
    /// Slots 29/30 `+0xe8`/`+0x110`: the technique is 5 when slot 2 is zero and slot 30 is
    /// `>= 1.0`, else 8 when slot 29 is non-zero, else 4 (`0x835b25a4`..`0x835b25cc`). Slot 30
    /// is also the `>= 1.0` gate in the draw `0x835b2c38` and the update `0x83196c64`.
    technique: i32,
    flag29: i32,
    fade_threshold: f32,
    /// Slot 31 `+0x114` bit 1 (`0x835b2598`).
    flag31: i32,
    /// Slot 32 `+0x28`.
    field32: f32,
    /// Slots 33/34: authored zero and not indexed by the reader.
    zero: [i32; 2],
    /// Slot 35 `+0x108`: read only when the action param count is greater than 0x23.
    scale35: f32,
    /// Slots 36..=43, the shared action tail. `0x835b1548` does not index them; the values are
    /// identical on every disc effect with a 44-slot action (tick -1/60, flags 0/0/1,
    /// tracks (0,1)/(0,0), flags 1/0).
    tail_tick: f32,
    tail: [i32; 5],
    tail_40: Curve,
    tail_41: Curve,
}

/// How a cluster's particles look over their age.
#[derive(Clone, Debug)]
struct ParticleLook {
    shape: Shape,
    life: (f32, f32),
    size: [Curve; 3],
    /// Metres per size unit.
    scale: f32,
    color: ColorCurve,
    tint: (Vec4, Vec4),
    rotation: (f32, f32),
    spin: Curve,
    spin_range: (f32, f32),
    frames: Frames,
    start_frame: (f32, f32),
    /// Seconds of travel a streak covers; zero draws a billboard.
    streak: (f32, f32),
    /// Particles stay in the emitting node's frame instead of the world.
    follow: bool,
    /// Action 71 extras; `None` for actions 82/108 and the spark fallback.
    #[allow(dead_code)]
    cluster: Option<ClusterBillboard>,
}

fn particle_look(id: i32, l: &ParamList) -> Option<ParticleLook> {
    let p = |i| param(l, i);
    Some(match id {
        71 => {
            // 0x835b1548 -> 0x835b25a4 selects the draw technique from [2], [29] and [30]:
            // 5 when [2] == 0 and [30] >= 1.0, else 8 when [29] != 0, else 4.
            let second_texture = int(l, 2);
            let flag29 = int(l, 29);
            let fade_threshold = tick(l, 30);
            let technique = if second_texture == 0 && fade_threshold >= 1.0 {
                5
            } else if flag29 != 0 {
                8
            } else {
                4
            };
            ParticleLook {
                shape: Shape::Quad {
                    texture: Some(int(l, 1)),
                    blend: blend(int(l, 5)),
                },
                life: pair(l, 3),
                size: [float_curve(p(10)), float_curve(p(11)), Curve::constant(1.0)],
                scale: 1.0,
                color: color_curve(p(12)),
                tint: tint(l, 13),
                rotation: pair(l, 16),
                spin: float_curve(p(21)),
                spin_range: pair(l, 22),
                frames: Frames::new(int(l, 6), int(l, 7), p(9)),
                start_frame: pair(l, 8),
                streak: (0.0, 0.0),
                follow: false,
                cluster: Some(ClusterBillboard {
                    spawner: arg(l, 0),
                    second_texture,
                    orientation: int(l, 4),
                    roll_x: pair(l, 14),
                    roll_y: pair(l, 15),
                    spin_x: (float_curve(p(17)), pair(l, 18)),
                    spin_y: (float_curve(p(19)), pair(l, 20)),
                    track: int(l, 23),
                    track_ages: [int(l, 24), int(l, 25), int(l, 26)],
                    track_time: int(l, 27),
                    flag28: int(l, 28),
                    technique,
                    flag29,
                    fade_threshold,
                    flag31: int(l, 31),
                    field32: tick(l, 32),
                    zero: [int(l, 33), int(l, 34)],
                    scale35: tick(l, 35),
                    tail_tick: tick(l, 36),
                    tail: [int(l, 37), int(l, 38), int(l, 39), int(l, 42), int(l, 43)],
                    tail_40: float_curve(p(40)),
                    tail_41: float_curve(p(41)),
                }),
            }
        }
        108 => ParticleLook {
            shape: Shape::Model(int(l, 1)),
            life: pair(l, 2),
            size: [float_curve(p(3)), float_curve(p(4)), float_curve(p(5))],
            scale: 1.0,
            color: color_curve(p(6)),
            tint: tint(l, 7),
            rotation: pair(l, 16),
            spin: float_curve(p(12)),
            spin_range: pair(l, 13),
            frames: Frames::new(int(l, 17), int(l, 18), p(19)),
            start_frame: pair(l, 20),
            streak: (0.0, 0.0),
            // Slot 21 is 1 on the main-booster flames (f0000300) and 0 on ground-dust models
            // (f0001406). 1 keeps the particle on the emitter.
            follow: int(l, 21) != 0,
            cluster: None,
        },
        82 => ParticleLook {
            shape: Shape::Quad {
                texture: None,
                blend: blend(int(l, 2)),
            },
            life: pair(l, 1),
            size: [float_curve(p(3)), float_curve(p(3)), Curve::constant(1.0)],
            scale: POINT_SPRITE_METRES,
            color: color_curve(p(9)),
            tint: tint(l, 4),
            rotation: (0.0, 0.0),
            spin: Curve::constant(0.0),
            spin_range: (0.0, 0.0),
            frames: Frames::default(),
            start_frame: (0.0, 0.0),
            streak: (POINT_SPRITE_STREAK, POINT_SPRITE_STREAK),
            follow: false,
            cluster: None,
        },
        _ => return None,
    })
}

/// Spatial emitter shape for a particle cluster (`FXClusterEmitter_*`).
#[derive(Clone, Debug)]
enum EmitterShape {
    /// Actions `28` (`FXClusterEmitter_Cone`, `0x831501b0`), `117`, `4`: cone about +Z of full
    /// apex `angle` degrees (360 = every direction).
    Cone,
    /// Action `30` (`FXClusterEmitter_Circle`, `0x8314ea40` -> `0x8314e558`): horizontal XZ ring
    /// of `radius` metres (slot `[1]`) emitting radially outward at polar angle `angle` (slot `[2]`,
    /// 90° = pure horizontal XZ). Used by walk/landing dust (`f0001404`, `f0001405`).
    Circle { radius: Curve },
    /// Action `31` (`FXClusterEmitter_Sphere`, `0x8314d218` -> `0x8314cd58`): sphere of `radius`
    /// metres (slot `[1]`) emitting outward over full angle `angle` (slot `[2]`). Used by
    /// wall-kick dust (`f0000116`).
    Sphere { radius: Curve },
}

/// Action-28 slot `[6]` (`FXClusterEmitter_Cone`). The def reader `0x8314fdc0` stores the slot at
/// def+0x30; the evaluator `0x831501c8` passes it as `r7` to the shared basis builder `0x83148828`,
/// which asserts `emission type <= 3` (`0x82172834`, "invalid emission type.") and selects the
/// particle basis: `0` = the combined emitter basis, `1` = the global `0x83b687f0` frame,
/// `2` = the global `0x83b68830` frame, `3` = the raw node basis. The two global frames are ±90°
/// X rotations built by `0x836e0ca8` (π/2) and `0x836e0e80` (3π/2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmissionBasis {
    Emitter,
    RotateX90,
    RotateX270,
    Raw,
}

impl EmissionBasis {
    fn from_int(v: i32) -> Self {
        // The 360 asserts on values above 3; shipped effects only use 0, 1 and 2.
        match v {
            1 => Self::RotateX90,
            2 => Self::RotateX270,
            3 => Self::Raw,
            _ => Self::Emitter,
        }
    }

    /// The 360 rotates the emitter's basis by the selected global frame. The rewrite samples the
    /// direction in the node frame, so applying the same rotation to the direction is equivalent.
    fn apply(self, dir: Vec3) -> Vec3 {
        match self {
            Self::Emitter | Self::Raw => dir,
            Self::RotateX90 => Quat::from_rotation_x(FRAC_PI_2) * dir,
            Self::RotateX270 => Quat::from_rotation_x(3.0 * FRAC_PI_2) * dir,
        }
    }
}

/// Action-4 (`0x83123748`) is a spawner action, not a particle emitter: node `2020`/`2024`
/// stores it at slot `[9]` and the handler spawns `count` copies of the node's child effect at
/// random orientations. Slot `[1]` is the cone angle in degrees, slot `[2]` biases the
/// `atan2` tilt, slot `[3]` is the copy count and slot `[4]` selects the orientation mode.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SpawnScatter {
    /// Slot `[0]`: the authored `Arg(group, index)`. `0x83123748` never indexes it; bank 5 is
    /// null through `0x8311f258`, so it carries no spawner state.
    spawner: (i32, i32),
    /// Slot `[2]`: `atan2` denominator bias used at `0x83123988`..`0x831239ac`.
    yaw: f32,
    /// Slot `[3]`: spawn loop count (`0x83123844` decrements it to zero; `<= 0` spawns none).
    count: u32,
    /// Slot `[4]`: orientation switch at `0x83123e54`: `0` random, `1` +45 deg X,
    /// `2` -45 deg X, `3` identity.
    mode: i32,
    /// Slots `[5]`/`[6]`: the handler never indexes them (it reads only `[1]`..`[4]`); retained
    /// so the authored tail is visible to tests and the coverage audit.
    #[allow(dead_code)]
    tail: (i32, i32),
}

/// Where particles start: shape, spread angle, speed, size multipliers, and emitter tint curve.
#[derive(Clone, Debug)]
struct Emitter {
    shape: EmitterShape,
    /// Action-28 slot `[0]`: the spawner `Arg(group, index)`. The Cone def reader `0x8314fdc0`
    /// starts at param index 1 (`lwz r3, 4(r11)`), so slot 0 is never evaluated; every shipped
    /// `ac_boost` cone authors `Arg(5,0)` and `0x8311f258` returns null for bank 5.
    #[allow(dead_code)]
    spawner: (i32, i32),
    angle: f32,
    /// Action-28 slot `[2]`: signed cone-lean fraction. `0x831501c8` samples the slot-2 curve
    /// (def+0x20) and turns it into an offset/scale for the direction generator `0x83148368`:
    /// lean > 0 -> centre = the slot-1 apex angle, spread = 1 - lean; otherwise centre = 0 and
    /// spread = 1 + lean (`0x831502c8`..`0x83150304`). `0` (all `ac_boost` uses) keeps the
    /// validated cone sampler unchanged.
    lean: f32,
    speed: Spread,
    size: [Spread; 3],
    /// Action-28 slot `[6]`.
    emission: EmissionBasis,
    /// Action-28 slot `[7]`: an int the 360 def reader caches on the action at +0x10. The Cone
    /// evaluator (`0x831501c8`) and the wrapper vtable (`0x82172a78` slots +0/+8) read only
    /// def+0x18..+0x30, so this slot does not alter the emitted particles; it is retained so the
    /// authored value is not lost.
    serialized: i32,
    color: ColorCurve,
    /// Action 4 (`0x83123748`) spawner scatter; `None` for the cluster emitters.
    spawn: Option<SpawnScatter>,
}

impl Emitter {
    fn read(a: Option<(i32, &ParamList)>) -> Self {
        let p = |l, i| param(l, i);
        match a {
            Some((28, l)) => Self {
                shape: EmitterShape::Cone,
                spawner: arg(l, 0),
                angle: float_curve(p(l, 1)).at(0.0),
                lean: float_curve(p(l, 2)).at(0.0),
                speed: Spread::read(p(l, 3)),
                size: [
                    Spread::read(p(l, 4)),
                    Spread::read(p(l, 5)),
                    Spread::read(p(l, 8)),
                ],
                emission: EmissionBasis::from_int(int(l, 6)),
                serialized: int(l, 7),
                color: color_curve(p(l, 9)),
                spawn: None,
            },
            Some((30, l)) => Self {
                shape: EmitterShape::Circle {
                    radius: float_curve(p(l, 1)),
                },
                spawner: (0, 0),
                angle: float_curve(p(l, 2)).at(0.0),
                lean: 0.0,
                speed: Spread::read(p(l, 4)),
                size: [
                    Spread::read(p(l, 5)),
                    Spread::read(p(l, 6)),
                    Spread::read(p(l, 10)),
                ],
                emission: EmissionBasis::Emitter,
                serialized: 0,
                color: color_curve(p(l, 12)),
                spawn: None,
            },
            Some((31, l)) => Self {
                shape: EmitterShape::Sphere {
                    radius: float_curve(p(l, 1)),
                },
                spawner: (0, 0),
                angle: float_curve(p(l, 2)).at(0.0),
                lean: 0.0,
                speed: Spread::read(p(l, 4)),
                size: [
                    Spread::read(p(l, 5)),
                    Spread::read(p(l, 6)),
                    Spread::read(p(l, 9)),
                ],
                emission: EmissionBasis::Emitter,
                serialized: 0,
                color: color_curve(p(l, 11)),
                spawn: None,
            },
            Some((117, l)) => Self {
                shape: EmitterShape::Cone,
                spawner: (0, 0),
                angle: float_curve(p(l, 4)).at(0.0),
                lean: 0.0,
                speed: Spread::read(p(l, 6)),
                size: [
                    Spread::read(p(l, 7)),
                    Spread::read(p(l, 8)),
                    Spread::read(p(l, 11)),
                ],
                emission: EmissionBasis::Emitter,
                serialized: 0,
                color: color_curve(p(l, 14)),
                spawn: None,
            },
            Some((4, l)) => {
                // 0x83123748 evaluates params [1]..[4] only: slot 0 (Arg(5,0)), slot 5 and
                // slot 6 are never indexed by the handler. Slot 1 is the cone angle in
                // degrees, slot 2 the atan2 tilt bias, slot 3 the spawn count and slot 4
                // the orientation mode. Node 2020/2024 stores this action at slot [9].
                let mut e = Self::read(None);
                let spawner = arg(l, 0);
                e.spawner = spawner;
                e.angle = float_curve(p(l, 1)).at(0.0);
                e.spawn = Some(SpawnScatter {
                    spawner,
                    yaw: float_curve(p(l, 2)).at(0.0),
                    count: int(l, 3).max(0) as u32,
                    mode: int(l, 4),
                    tail: (int(l, 5), int(l, 6)),
                });
                e
            }
            _ => {
                let one = || Spread::Curve(Curve::constant(1.0), 0.0);
                Self {
                    shape: EmitterShape::Cone,
                    spawner: (0, 0),
                    angle: 0.0,
                    lean: 0.0,
                    speed: Spread::Curve(Curve::constant(0.0), 0.0),
                    size: [one(), one(), one()],
                    emission: EmissionBasis::Emitter,
                    serialized: 0,
                    color: color_curve(None),
                    spawn: None,
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ClusterDef {
    /// Particles per emission over the node's age.
    count: Curve,
    /// Maximum emissions (`< 0` = unlimited; `2023` `[7]` `0x83190afc`, `2032`/`2034` `[7]` `0x83190d28`).
    emissions: i32,
    /// Seconds between emissions; zero emits once.
    interval: f32,
    /// Seconds the node emits; negative while it lives, `>= 0` finite (`0x83190ae8` / `0x83190d20`).
    emit_for: f32,
    max: usize,
    emitter: Emitter,
    look: ParticleLook,
    /// Action 55 (`FXClusterMovement_Acceleration`).
    motion: ClusterMotion,
}

/// Action 55's five serialized params, built by `0x83147910` and evaluated by `0x83147dc8`
/// through the shared cluster kernel `0x8316cd20`. The create stores `[0]`/`[1]`/`[2]` as
/// curves at `+0x18`/`+0x20`/`+0x28`, `[3]` as an int at `+0x30` and `[4]` as a float at
/// `+0x34`.
#[derive(Clone, Debug)]
struct ClusterMotion {
    /// `[0]` Downward acceleration over particle age (m/s², positive falls).
    gravity: Curve,
    /// `[1]` Speed change per second over particle age (negative slows, positive speeds up).
    drag: Curve,
    /// `[2]` Per-particle gravity multiplier sampled as a range (`FloatPair`).
    gravity_range: (f32, f32),
    /// `[4]` Scale of the scene wind/acceleration field: `0x83147dc8` passes `+0x34` as
    /// `f3` and `0x8316ceec` multiplies the vector fetched from the global scene object
    /// (`0x83b687d4`, set through `0x8316ccf0`) by it. Zero on all still-air effects.
    /// `[3]` (int at `+0x30`) is forwarded to the scene resolver at `0x8316d114` and is zero
    /// in every shipped effect, so it carries no state.
    wind_scale: f32,
}

/// The three `FXMovementAcceleration` runtime classes selected by `0x83122c70`: normal
/// acceleration (`0x8316ad00`), the `[3]`-curve variant (`0x8316ac38`) and the path class
/// (`0x8316c180`). All three ticks read the `[1]` acceleration curve at member `+8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionClass {
    Linear,
    Alt,
    Path,
}

/// Node motion: action 1 moves along +Z at a random speed plus acceleration keys; action 34
/// spins about xyz (radians per second, each times a random range); action 113 is the axial
/// spin motion (`[10]` keys, 104.72 rad/s on f0000119/f0000137/f0000303..305) integrated over
/// time instead of sampled at birth, so its ramped keys actually churn the flame cones.
///
/// Action 1 (`FXMovementAcceleration`, `0x8312bb70`) reads its params at offsets 0x00, 0x04,
/// 0x08, 0x0c, 0x10, 0x14 and 0x18: `[0]` speed range (`0x8312bbcc`), `[1]` acceleration curve
/// (`0x8312bdc0`/`0x8316bd9c`), `[2]` acceleration scale range (`0x8316ad00` stores the
/// evaluated value at +4, `0x8316bd9c` multiplies it into the accel curve), `[3]` the type-A
/// transform curve, `[4]` an int clamped to `>= 0` and pushed into the path vector
/// (`0x8312bc84`, `0x82964c10`), `[5]` a space flag tested as `== 1` (`0x8312bc6c`), and `[6]`
/// a float that selects the path class when non-zero (`0x83122d94`). Offset 0x1c (`[7]`) is
/// never read by the handler. `0x83122c70` then picks one of three movement classes:
/// `0x8316ad00` (normal), `0x8316ac38` (`[3]` evaluates non-zero at t=0) or `0x8316c180`
/// (path/`[6]`); all three ticks integrate `[1]` at their `+8` member.
///
/// Action 113 (`0x8312c1e8`, node 2101/2102 slot `[6]`) reuses the same base mover with slots
/// `[0]` speed, `[1]` acceleration curve, `[2]` acceleration scale, `[3]` type-A curve, `[4]`
/// path int and `[5]` class float, then adds a spin state built by `0x83169fa0` from
/// `[6]/[7]`, `[8]/[9]`, `[10]/[11]` (xyz rate curve x range) and `[13]`. `0x8316a128` ticks
/// that state: it builds the delta rotation from the three rate pairs and composes it with the
/// node's orientation quaternion at node+0x10; `[13]` bit 0 selects the `0x8316a418` vs
/// `0x8316a44c` composition branch (set = node-side product, clear = parent-side product).
/// `[12]` (0x30 in the action) has no accessor in
/// `0x8312c1e8` and is authored 0/2 only, so it carries no runtime state.
#[derive(Clone, Debug)]
struct Motion {
    speed: (f32, f32),
    accel: Curve,
    /// Action 1 `[2]`: sampled once per node and multiplied into the acceleration curve.
    accel_scale: (f32, f32),
    /// Action 1 `[3]`: type-A base-vector curve (all shipped keys start at zero).
    accel_alt: Curve,
    /// Action 1 `[4]`: path elements (`max(slot, 0)`); non-zero selects the path class.
    path: u32,
    /// Action 1 `[5]`: `== 1` routes the final position through the particle matrix
    /// (`0x8316bfcc`/`0x8316b390`); the flat node model's translation is already composed.
    local_space: bool,
    /// Action 1 `[6]`: non-zero selects the path/acceleration class (`0x8316c180`). Action 113
    /// `[5]` feeds the same source field (it has no local-space flag).
    accel_class: f32,
    spin: [(Curve, (f32, f32)); 3],
    /// Action 113 spin rate keys and random ranges; `[6]`/`[8]`/`[10]` in the action list.
    spin_keys: [(Curve, (f32, f32)); 3],
    /// Action 113 `[13]` bit 0 clear: compose the spin delta on the parent side
    /// (`0x8316a44c`); set uses the node-side product (`0x8316a418`), the common case.
    spin_parent: bool,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            speed: (0.0, 0.0),
            accel: Curve::constant(0.0),
            accel_scale: (1.0, 1.0),
            accel_alt: Curve::constant(0.0),
            path: 0,
            local_space: false,
            accel_class: 0.0,
            spin: std::array::from_fn(|_| (Curve::constant(0.0), (0.0, 0.0))),
            spin_keys: std::array::from_fn(|_| (Curve::constant(0.0), (0.0, 0.0))),
            spin_parent: false,
        }
    }
}

impl Motion {
    /// The movement class `0x83122c70` selects from action 1's `[3]`/`[4]`/`[6]` values.
    fn class(&self) -> MotionClass {
        if self.path > 0 || self.accel_class != 0.0 {
            MotionClass::Path
        } else if self.accel_alt.at(0.0) != 0.0 {
            MotionClass::Alt
        } else {
            MotionClass::Linear
        }
    }

    fn read(a: Option<(i32, &ParamList)>) -> Self {
        match a {
            Some((1, l)) => {
                // `0x8312bb70` stops at offset 0x18; slot 7 is present in the file but unused.
                let _slot7 = int(l, 7);
                Self {
                    speed: pair(l, 0),
                    accel: float_curve(param(l, 1)),
                    accel_scale: pair(l, 2),
                    accel_alt: float_curve(param(l, 3)),
                    path: int(l, 4).max(0) as u32,
                    local_space: int(l, 5) == 1,
                    accel_class: float_curve(param(l, 6)).at(0.0),
                    ..default()
                }
            }
            Some((34, l)) => Self {
                spin: [0, 2, 4].map(|i| (float_curve(param(l, i)), pair(l, i + 1))),
                ..default()
            },
            Some((113, l)) => {
                // `0x8312c1e8` feeds 0x83122c70 the base mover (slots 0..5) and 0x83169fa0 the
                // spin state (slots 6..11/13). Slot 12 (+0x30) is never loaded; disc authors
                // only 0 or 2 there.
                let _slot12 = int(l, 12);
                Self {
                    speed: pair(l, 0),
                    accel: float_curve(param(l, 1)),
                    accel_scale: pair(l, 2),
                    accel_alt: float_curve(param(l, 3)),
                    path: int(l, 4).max(0) as u32,
                    accel_class: float_curve(param(l, 5)).at(0.0),
                    spin_keys: [
                        (float_curve(param(l, 6)), pair(l, 7)),
                        (float_curve(param(l, 8)), pair(l, 9)),
                        (float_curve(param(l, 10)), pair(l, 11)),
                    ],
                    spin_parent: int(l, 13) & 1 == 0,
                    ..default()
                }
            }
            _ => Self::default(),
        }
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Static,
    /// Spawns `count` copies of `child` every `interval` (once when zero), `emissions` times
    /// (negative never stops). Action 4 (`0x83123748`) supplies the count and the random
    /// orientation; nodes without it fall back to node slot `[7]` and a plain cone.
    Spawner {
        count: u32,
        emissions: i32,
        interval: f32,
        angle: f32,
        scatter: Option<SpawnScatter>,
        child: Vec<Arc<NodeDef>>,
    },
    Cluster(Arc<ClusterDef>),
}

#[derive(Clone, Debug)]
struct NodeDef {
    /// Seconds; negative never ends.
    life: f32,
    delay: f32,
    /// Whether `stop` cuts a finite-life node short (`2101` `[1]` `0x83190db8`, `2020`/`2024` `[1]`
    /// `0x83190964`, `2031`/`2035` `[11]` `0x83190bd8`, `2023` `[2]` `0x83190a7c`, `2032`/`2034`
    /// `[12]` `0x83190cd0`). Infinite-life nodes (`life < 0`) always stop on `stop`.
    stop_on_stop: bool,
    xf: Xf,
    look: Option<Look>,
    motion: Motion,
    children: Vec<Arc<NodeDef>>,
    /// Node 2117/2118 camera-distance LOD thresholds; empty for ordinary nodes.
    lod_distances: Vec<f32>,
    kind: Kind,
}

/// The param-37 nodes of a list (an action 14/79 container's params).
fn nodes(l: &ParamList) -> Vec<Arc<NodeDef>> {
    l.params
        .iter()
        .filter_map(|p| match &p.value {
            Value::Node(id, list) if p.kind == 37 && *id != 0 => node(*id, list).map(Arc::new),
            _ => None,
        })
        .collect()
}

fn children(l: &ParamList, i: usize) -> Vec<Arc<NodeDef>> {
    match (param(l, i).map(|p| p.kind), l.get(i)) {
        (Some(37), Some(Value::Node(id, list))) if *id != 0 => {
            node(*id, list).map(Arc::new).into_iter().collect()
        }
        // Node-list containers: 14 (8 slots), 79 (1), 87 (16, `0x8311d4e8` action 0x57 ->
        // `li r5,0x10`), 92 (32, `0x8311d4e8` action 0x5c -> `li r5,0x20`) and 58 (node list
        // with a 32-int weight table, e.g. f0000111 2031[0]; all weights are 1 on disc).
        (_, Some(Value::Node(14 | 58 | 79 | 87 | 92, list))) => nodes(list),
        _ => Vec::new(),
    }
}

/// Picks the static transform and the moving offset from a node's two transform slots. The
/// 360 stores action 35/36 (`Xf`) beside action 1 (`FXMovementAcceleration`) in either order:
/// node 2020/2024 use slots 10/11 and 2031/2035 use slots 2/3 (f0000097 2020[10]=1 and [11]=35;
/// f0000198 2031[2]=1 and [3]=36), and both offsets are composed.
fn transform_pair(
    l: &ParamList,
    slots: [usize; 2],
) -> (Option<(i32, &ParamList)>, Option<(i32, &ParamList)>) {
    let xf = slots
        .iter()
        .find_map(|&i| action(l, i).filter(|a| matches!(a.0, 35 | 36)));
    let motion = slots
        .iter()
        .find_map(|&i| action(l, i).filter(|a| matches!(a.0, 1 | 34 | 113)));
    (xf, motion)
}

fn node(id: i32, l: &ParamList) -> Option<NodeDef> {
    let p = |i| param(l, i);
    let mut n = NodeDef {
        life: -1.0,
        delay: 0.0,
        stop_on_stop: false,
        xf: Xf::default(),
        look: None,
        motion: Motion::default(),
        children: Vec::new(),
        lod_distances: Vec::new(),
        kind: Kind::Static,
    };
    match id {
        2101 | 2102 => {
            (n.life, n.delay) = (tick(l, 0), tick(l, 3));
            n.stop_on_stop = int(l, 1) != 0;
            match action(l, 4) {
                Some((10003, a)) => n.kind = Kind::Cluster(Arc::new(sparks(a))),
                Some((a, al)) => n.look = look(a, al),
                None => {}
            }
            n.xf = Xf::read(action(l, 5));
            n.motion = Motion::read(action(l, 6));
            n.children = children(l, 8);
        }
        2117 | 2118 => {
            // Five LOD slots with four camera-distance thresholds. Node 2117 is the
            // action-95 muzzle root (params1); 2118 is the 1269 cartridge root (state 0).
            for i in 0..5 {
                if let (Some(37), Some(Value::Node(id, list))) =
                    (param(l, i).map(|p| p.kind), l.get(i))
                {
                    if *id != 0 {
                        if let Some(child) = node(*id, list) {
                            n.children.push(Arc::new(child));
                        }
                    }
                }
            }
            n.lod_distances = (5..9).map(|i| int(l, i).max(0) as f32).collect();
        }
        2020 | 2024 => {
            (n.life, n.delay) = (tick(l, 0), tick(l, 4));
            n.stop_on_stop = int(l, 1) != 0;
            let emitter = Emitter::read(action(l, 9));
            let scatter = emitter.spawn;
            // f0000120's 2020 ([5] 3, [6] 1/6 s, [7] 1) keeps exactly three s1020 copies per
            // nozzle, born about 0.18 s apart, and spawns no more (`private/xenia/glide_scale.jsonl`).
            // Action 4's slot [3] is the 360 spawn loop count (`0x83123844`), so it wins when
            // present; node [7] is only the fallback for the 505 spawner nodes without action 4.
            n.kind = Kind::Spawner {
                count: scatter.map_or(int(l, 7).max(1) as u32, |s| s.count),
                emissions: int(l, 5),
                interval: tick(l, 6),
                angle: emitter.angle,
                scatter,
                child: children(l, 8),
            };
            let (xf, motion) = transform_pair(l, [10, 11]);
            n.xf = Xf::read(xf);
            n.motion = Motion::read(motion);
        }
        2121 => {
            // Eight child nodes followed by the action-1 movement and action-35 offset; f0002204
            // stores the same pair (motion [8], xf [9]) under its LOD root.
            for i in 0..8 {
                n.children.extend(children(l, i));
            }
            n.motion = Motion::read(action(l, 8));
            n.xf = Xf::read(action(l, 9));
            (n.life, n.delay) = (tick(l, 14), tick(l, 13));
        }
        3000 => {
            // Action-3 model look node: xf [5], movement [6], action-79 child list [8]
            // (f0000727). The look itself is not wired yet.
            (n.life, n.delay) = (tick(l, 9), tick(l, 0));
            n.xf = Xf::read(action(l, 5));
            n.motion = Motion::read(action(l, 6));
            n.children = children(l, 8);
        }
        2031 | 2035 => {
            // TickPair spawner (`0x83190b70`): e.g. f0001404 walk-dust rock debris.
            (n.life, n.delay) = (pair(l, 9).0, tick(l, 7));
            n.stop_on_stop = int(l, 11) != 0;
            let emitter = Emitter::read(action(l, 1));
            let scatter = emitter.spawn;
            let emis = pair(l, 6);
            n.kind = Kind::Spawner {
                count: scatter.map_or(int(l, 10).max(1) as u32, |s| s.count),
                emissions: ((emis.0 + emis.1) * 0.5).round() as i32,
                interval: pair(l, 8).0,
                angle: emitter.angle,
                scatter,
                child: children(l, 0),
            };
            let (xf, motion) = transform_pair(l, [2, 3]);
            n.xf = Xf::read(xf);
            n.motion = Motion::read(motion);
        }
        2023 => {
            let look = action(l, 11).and_then(|(a, al)| particle_look(a, al))?;
            (n.life, n.delay) = (tick(l, 0), tick(l, 5));
            n.stop_on_stop = int(l, 2) != 0 || int(l, 9) != 0;
            n.kind = Kind::Cluster(Arc::new(ClusterDef {
                count: float_curve(p(6)),
                emissions: int(l, 7),
                interval: tick(l, 8),
                emit_for: tick(l, 1),
                max: cluster_max(int(l, 10)),
                emitter: Emitter::read(action(l, 12)),
                look,
                motion: gravity(action(l, 13)),
            }));
            n.xf = Xf::read(action(l, 14));
            n.motion = Motion::read(action(l, 15));
            n.children = children(l, 17);
        }
        2032 | 2034 => {
            let look = action(l, 0).and_then(|(a, al)| particle_look(a, al))?;
            (n.life, n.delay) = (pair(l, 16).0, tick(l, 8));
            n.stop_on_stop = int(l, 12) != 0 || int(l, 13) != 0;
            n.kind = Kind::Cluster(Arc::new(ClusterDef {
                count: float_curve(p(10)),
                emissions: pair(l, 7).0.round() as i32,
                interval: pair(l, 9).0,
                emit_for: pair(l, 11).0,
                max: cluster_max(int(l, 14)),
                emitter: Emitter::read(action(l, 1)),
                look,
                motion: gravity(action(l, 2)),
            }));
            n.xf = Xf::read(action(l, 3));
            n.motion = Motion::read(action(l, 4));
            n.children = children(l, 17);
        }
        _ => return None,
    }
    Some(n)
}

/// Live-particle cap; -1 has none (f0000131's glide jet, one s1011 every 1/12 s for 1 s).
fn cluster_max(v: i32) -> usize {
    if v < 0 {
        usize::MAX
    } else {
        v.max(1) as usize
    }
}

/// Cluster motion action 55, `FXClusterMovement_Acceleration` (registered by `0x83147ed0`
/// as type `0x37`). `0x83147910` deserializes five params; `0x83147dc8` (vtable `0x82172710`
/// `+0xc`) evaluates them through `0x8316cd20`. Slot meanings traced to the terminal math:
/// `[0]` gravity keys, `[1]` speed-change keys, `[2]` gravity multiplier range, `[3]`
/// scene-resolver int (always zero), `[4]` scene wind scale.
fn gravity(a: Option<(i32, &ParamList)>) -> ClusterMotion {
    match a {
        Some((55, l)) => ClusterMotion {
            gravity: float_curve(param(l, 0)),
            drag: float_curve(param(l, 1)),
            gravity_range: if param(l, 2).is_some() {
                pair(l, 2)
            } else {
                (1.0, 1.0)
            },
            wind_scale: match param(l, 4).map(|p| &p.value) {
                Some(Value::Float(v)) => *v,
                Some(Value::Int(v)) => *v as f32,
                _ => 0.0,
            },
        },
        _ => ClusterMotion {
            gravity: Curve::constant(0.0),
            drag: Curve::default(),
            gravity_range: (1.0, 1.0),
            wind_scale: 0.0,
        },
    }
}

/// Action 10003, a self-contained spark burst drawn as streaks: [0] texture, [1] life, [2] blend,
/// [3] width, [4] streak seconds, [5] max, [9] count, [12] cone angle, [14] speed range,
/// [16] gravity range.
fn sparks(l: &ParamList) -> ClusterDef {
    let width = float_curve(param(l, 3));
    ClusterDef {
        count: Curve::constant(int(l, 9) as f32),
        emissions: 1,
        interval: 0.0,
        emit_for: -1.0,
        max: int(l, 5).max(int(l, 9)).max(1) as usize,
        emitter: Emitter {
            shape: EmitterShape::Cone,
            spawner: (0, 0),
            angle: float_curve(param(l, 12)).at(0.0),
            lean: 0.0,
            speed: Spread::Range(pair(l, 14).0, pair(l, 14).1),
            size: [
                Spread::read(param(l, 3)).with_curve(1.0),
                Spread::Curve(Curve::constant(1.0), 0.0),
                Spread::Curve(Curve::constant(1.0), 0.0),
            ],
            emission: EmissionBasis::Emitter,
            serialized: 0,
            color: color_curve(None),
            spawn: None,
        },
        look: ParticleLook {
            shape: Shape::Quad {
                texture: Some(int(l, 0)),
                blend: blend(int(l, 2)),
            },
            life: pair(l, 1),
            size: [width.clone(), width, Curve::constant(1.0)],
            scale: 1.0,
            color: color_curve(param(l, 6)),
            tint: tint(l, 7),
            rotation: (0.0, 0.0),
            spin: Curve::constant(0.0),
            spin_range: (0.0, 0.0),
            frames: Frames::default(),
            start_frame: (0.0, 0.0),
            streak: pair(l, 4),
            follow: false,
            cluster: None,
        },
        motion: ClusterMotion {
            gravity: Curve::constant(1.0),
            drag: Curve::constant(0.0),
            gravity_range: pair(l, 16),
            wind_scale: 0.0,
        },
    }
}

impl Spread {
    /// The same spread around a constant `v`.
    fn with_curve(self, v: f32) -> Self {
        match self {
            Spread::Curve(_, s) => Spread::Curve(Curve::constant(v), s),
            r => r,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Runtime.

struct Rng(u32);

impl Rng {
    fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x >> 8) as f32 / 16_777_216.0
    }

    fn signed(&mut self) -> f32 {
        self.next() * 2.0 - 1.0
    }

    fn range(&mut self, (a, b): (f32, f32)) -> f32 {
        a + (b - a) * self.next()
    }

    /// A direction within the cone of full apex `angle` degrees about +Z.
    fn cone(&mut self, angle: f32) -> Vec3 {
        let half = (angle.abs() * 0.5).to_radians().min(PI);
        let cos = 1.0 - self.next() * (1.0 - half.cos());
        let sin = (1.0 - cos * cos).max(0.0).sqrt();
        let phi = self.next() * TAU;
        Vec3::new(sin * phi.cos(), sin * phi.sin(), cos)
    }

    /// Action-28 slot `[2]` cone lean. The 360 direction generator `0x83148368` combines a
    /// per-particle random with the slot-1 apex angle through `0x831501c8`'s offset/scale:
    /// `lean > 0` -> centre = apex, spread = `1 - lean`; otherwise centre = 0, spread =
    /// `1 + lean`. Sampling the reduced cone and tilting its axis by the centre reproduces
    /// those two end points (lean ±1 collapses to the axis or the `lean > 0` offset).
    fn cone_biased(&mut self, angle: f32, lean: f32) -> Vec3 {
        let lean = lean.clamp(-1.0, 1.0);
        if lean == 0.0 {
            return self.cone(angle);
        }
        let (centre, spread) = if lean > 0.0 {
            (angle, angle * (1.0 - lean))
        } else {
            (0.0, angle * (1.0 + lean))
        };
        let dir = self.cone(spread.max(0.0));
        Quat::from_rotation_x(centre.to_radians()) * dir
    }

    /// Action-4 spawn orientation (`0x83123748`). Slot `[1]` is scaled by the
    /// `atan2(slot2, 1 + slot2)` tilt at `0x83123988..0x831239ac`, then converted to radians
    /// (`0x820277c8` = 1/57.2958); the uniform azimuth is `0x831239bc..0x83123a18`. Mode `[4]`
    /// is the switch at `0x83123e54`: `3` = identity, `1`/`2` compose the fixed pi/4 matrices
    /// built from `0x8216f288` (5*pi/4) and `0x8216f280` (3*pi/4) at `0x83123b84`/`0x83123cf4`.
    fn spawn_turn(&mut self, angle: f32, s: SpawnScatter) -> Quat {
        if s.mode == 3 {
            return Quat::IDENTITY;
        }
        let r = self.next();
        let denom = if s.yaw > 0.0 { 1.0 - s.yaw } else { 1.0 + s.yaw };
        let at = (r - 1.0).atan2(denom);
        let frac = if s.yaw > 0.0 { 1.0 - at } else { at };
        let tilt = frac * angle * (PI / 180.0);
        let mut q = Quat::IDENTITY;
        if tilt != 0.0 {
            let az = self.next() * TAU - PI;
            q = Quat::from_rotation_z(az) * Quat::from_rotation_x(tilt);
        }
        match s.mode {
            1 => q * Quat::from_rotation_x(PI / 4.0),
            2 => q * Quat::from_rotation_x(-PI / 4.0),
            _ => q,
        }
    }
}

struct Run {
    nodes: Vec<NodeRt>,
    rng: Rng,
}

/// Entities drawn for one node or cluster.
struct Visual {
    entities: Vec<Entity>,
    material: Handle<StandardMaterial>,
    /// True when `material` comes from [`Library::shared_materials`] and must not be mutated.
    shared_material: bool,
    mesh: Option<Handle<Mesh>>,
}

/// Marks an entity drawn for the [`Sfx`] entity `.0`.
#[derive(Component)]
struct SfxVisual(Entity);

struct Particle {
    pos: Vec3,
    vel: Vec3,
    dir: Quat,
    age: f32,
    life: f32,
    size: Vec3,
    tint: Vec4,
    angle: f32,
    spin: f32,
    frame: f32,
    streak: f32,
    gravity: f32,
    /// Position and `dir` are in world space. Following particles store both in the emitter frame.
    world: bool,
}

struct NodeRt {
    def: Arc<NodeDef>,
    /// Seconds; negative never ends. Spawned copies with an infinite template live for one
    /// pass of their colour and scale keys, otherwise they pile up on the last key.
    life: f32,
    age: f32,
    base: Affine3A,
    speed: f32,
    /// Action-1 `[2]` acceleration scale sampled at birth (`0x8316ad00` `+4`).
    accel_scale: f32,
    travel: f32,
    spin: Vec3,
    /// Action-113 per-axis random rate multipliers sampled at birth.
    spin_key_scale: Vec3,
    /// Action-113 integrated axial spin angle (radians).
    spin_angle: Vec3,
    /// Billboard roll at birth, radians.
    roll: f32,
    /// Action-61 slot 18 start-frame offset sampled at birth (model frame curve offset).
    frame_start: f32,
    /// World matrix of the spawner at birth. A 2020/2024 copy keeps that frame, so a
    /// glide flame stays where the nozzle was instead of riding it onto the last colour key.
    anchor: Option<Affine3A>,
    /// Camera distance captured when the node was born, used by 2117/2118 LOD roots.
    view_dist: f32,
    visual: Option<Visual>,
    children: Vec<NodeRt>,
    /// Seconds to the next emission or spawn.
    emit: f32,
    /// Spawner emissions so far.
    emissions: i32,
    particles: Vec<Particle>,
    batch: Option<Visual>,
    /// Action-40 ribbon history: `(age, world position)` samples, oldest first.
    ribbon: Vec<(f32, Vec3)>,
    /// Action-43 in-plane spin, integrated from slot 13 (radians).
    haze_angle: f32,
}

/// Per-frame context while stepping an effect.
struct Cx<'a, 'w, 's> {
    commands: &'a mut Commands<'w, 's>,
    lib: &'a mut Library,
    meshes: &'a mut Assets<Mesh>,
    materials: &'a mut Assets<StandardMaterial>,
    images: &'a mut Assets<Image>,
    /// Effect group intensity (`0x828923f8` f1); 1.0 for effects started outside the booster
    /// dispatcher. Applied to colour emission, never to geometry.
    intensity: f32,
    camera: Vec3,
    camera_rot: Quat,
    /// Scene wind/acceleration vector from the 360 FX scene object (`0x83b687d4`); action 55
    /// slot `[4]` scales it. The rewrite's maps currently author no wind, so this stays zero.
    wind: Vec3,
    owner: Entity,
    /// Transforms and lights to write to existing visuals once the step is done.
    moves: Vec<(Entity, Transform, Option<PointLight>)>,
    /// Action-43 quads to write to their persistent marker entities.
    haze: Vec<(Entity, HazeFx)>,
    /// Action-107 shockwave markers to write to their persistent entities.
    blur: Vec<(Entity, RadialBlurFx)>,
    /// Animated blade hilt..tip for the melee beam/ribbon nodes.
    blade: Option<BladeSegment>,
    /// Number of non-empty world-space primitives submitted this step (test/telemetry).
    drawn: usize,
}

impl Cx<'_, '_, '_> {
    /// Returns a cached, immutable [`StandardMaterial`] shared across all particle clusters and
    /// static effect visuals with matching `(texture, blend, color)`.
    fn shared_material(
        &mut self,
        texture: Option<Handle<Image>>,
        blend: Blend,
        color: Vec4,
    ) -> Handle<StandardMaterial> {
        cached_material(
            &mut self.lib.shared_materials,
            texture,
            blend,
            color,
            self.materials,
        )
    }

    /// Allocates a unique mutable [`StandardMaterial`] for nodes whose `base_color` or
    /// `uv_transform` animates per frame.
    fn material(
        &mut self,
        texture: Option<Handle<Image>>,
        blend: Blend,
    ) -> Handle<StandardMaterial> {
        self.materials.add(StandardMaterial {
            base_color_texture: texture,
            unlit: true,
            alpha_mode: match blend {
                Blend::Alpha => AlphaMode::Blend,
                Blend::Add => AlphaMode::Add,
            },
            double_sided: true,
            cull_mode: None,
            fog_enabled: false,
            ..default()
        })
    }

    fn spawn(&mut self, bundle: impl Bundle, transform: Transform) -> Entity {
        self.commands
            .spawn((
                bundle,
                transform,
                GlobalTransform::from(transform),
                NoFrustumCulling,
                NotShadowCaster,
                NotShadowReceiver,
                SfxVisual(self.owner),
            ))
            .id()
    }

    fn despawn(&mut self, v: Visual) {
        for e in v.entities {
            self.commands.entity(e).try_despawn();
        }
    }
}

/// Uniform scale of an effect's world transform (its [`Sfx`] entity's scale).
fn scale_of(world: Affine3A) -> f32 {
    world.matrix3.x_axis.length()
}

/// True when every UV already lies inside one flipbook cell, so the frame index must
/// translate the cell instead of scaling a 0–1 quad into it.
fn uvs_in_cell(uvs: &[[f32; 2]], cell: Vec2) -> bool {
    !uvs.is_empty()
        && uvs
            .iter()
            .all(|[u, v]| *u <= cell.x + 0.02 && *v <= cell.y + 0.02)
}

fn srgba(c: Vec4) -> Color {
    Color::srgba(c.x, c.y, c.z, c.w)
}

/// Authored FX colour -> render colour. Additive FX are display-referred on the 360 and take
/// the calibrated HDR gain; alpha-blended FX keep the exact sRGB-authored value so dark smoke
/// and dust are not brightened.
fn fx_color(c: Vec4, blend: Blend) -> Color {
    match blend {
        Blend::Add => {
            let h = additive_hdr(c);
            Color::linear_rgba(h.x, h.y, h.z, h.w)
        }
        Blend::Alpha => srgba(c),
    }
}

/// Display-referred additive RGB -> linear HDR energy with the calibrated gain.
fn additive_hdr(c: Vec4) -> Vec4 {
    let rgb = Color::srgb(c.x.max(0.0), c.y.max(0.0), c.z.max(0.0))
        .to_linear()
        .to_f32_array();
    Vec4::new(
        rgb[0] * ADDITIVE_FX_HDR_GAIN,
        rgb[1] * ADDITIVE_FX_HDR_GAIN,
        rgb[2] * ADDITIVE_FX_HDR_GAIN,
        c.w,
    )
}

/// `AlphaMode::Add` shares Bevy's premultiplied pipeline, and the PBR shader then does the
/// additive case itself: `src.rgb * src.a` with output alpha 0, so the blend is `src + dst`.
/// Scaling RGB by alpha before that squares it and knocks the blue nozzle (alpha about 0.8)
/// down while an alpha-1 orange is left at full strength.
fn vertex_color(c: [f32; 4], blend: Blend) -> [f32; 4] {
    match blend {
        Blend::Add => additive_hdr(Vec4::from_array(c)).to_array(),
        Blend::Alpha => linear(c),
    }
}

fn curve_end(c: &Curve) -> f32 {
    c.keys.last().map(|k| k.0).unwrap_or(0.0)
}

fn color_end(c: &ColorCurve) -> f32 {
    c.keys.last().map(|k| k.0).unwrap_or(0.0)
}

/// How long a spawned node's authored keys run. An infinite template would otherwise
/// sit on its last key forever.
fn look_span(def: &NodeDef) -> f32 {
    let Some(look) = &def.look else {
        return 0.0;
    };
    match look {
        Look::Model {
            scale,
            color,
            frames,
            ..
        } => curve_end(&scale[0])
            .max(curve_end(&scale[1]))
            .max(curve_end(&scale[2]))
            .max(color_end(color))
            .max(curve_end(&frames.key)),
        Look::Billboard {
            width,
            height,
            color,
            frames,
            spin,
            ..
        } => curve_end(width)
            .max(curve_end(height))
            .max(color_end(color))
            .max(curve_end(&frames.key))
            .max(curve_end(spin)),
        Look::Light { color, radius } => color_end(color).max(curve_end(radius)),
        Look::Haze {
            width,
            height,
            spin,
            curve6,
            curve7,
            curve9,
            curve10,
            color,
            ..
        } => curve_end(width)
            .max(curve_end(height))
            .max(curve_end(spin))
            .max(curve_end(curve6))
            .max(curve_end(curve7))
            .max(curve_end(curve9))
            .max(curve_end(curve10))
            .max(color_end(color)),
        Look::RadialBlur {
            radius,
            strength,
            color,
            ..
        } => curve_end(&radius[0])
            .max(curve_end(&radius[1]))
            .max(curve_end(strength))
            .max(color_end(color)),
        Look::Ribbon { .. } => 0.0,
    }
}

/// One action-1 movement tick. `0x83122c70` selects the class from `[3]`/`[4]`/`[6]`, and
/// all three ticks (`0x8316b8e8`, `0x8316bd20`, `0x8316b450`) integrate the `[1]` curve at
/// member `+8` with the `[2]` value stored at `+4` (`0x8316bd9c`/`0x8316ba58`). The speed is
/// the per-tick displacement (`0x8316bd20` adds the vector to the particle position).
fn advance_motion(
    motion: &Motion,
    accel_scale: f32,
    speed: &mut f32,
    travel: &mut f32,
    t: f32,
    dt: f32,
) {
    let accel = match motion.class() {
        MotionClass::Linear | MotionClass::Alt | MotionClass::Path => motion.accel.at(t),
    };
    *speed += accel * accel_scale * dt;
    // `0x8316bfcc`: true sends the summed position through the particle matrix
    // (`0x8316b390`) before storing; our base/spin composition already does that.
    let _local_space = motion.local_space;
    *travel += *speed * dt;
}

/// Action-113 spin composition. `0x8316a128` rewrites only the node orientation at +0x10;
/// the translation at +0 is left alone. `[13]` bit 0 switches between the two quaternion
/// composition branches: `0x8316a418` (set) is the node-side product (the common case),
/// `0x8316a44c` (clear) the parent-side product.
fn spin_pose(base: Affine3A, spin: Quat, travel: f32, parent_side: bool) -> Affine3A {
    let (_, base_rot, base_pos) = base.to_scale_rotation_translation();
    let rot = if parent_side {
        spin * base_rot
    } else {
        base_rot * spin
    };
    Affine3A::from_rotation_translation(rot, base_pos + base_rot * (Vec3::Z * travel))
}

/// One cluster kernel step, matching `0x8316cd20`: gravity `[0]` is integrated over the
/// frame, then speed change `[1]` scales the velocity along its own direction, and the
/// scene vector is scaled by `[4]` and added. `down`/`wind` are already in the particle's
/// space (world for detached particles, emitter-local otherwise).
fn step_particle(p: &mut Particle, m: &ClusterMotion, dt: f32, down: Vec3, wind: Vec3) {
    p.age += dt;
    p.vel += (down * m.gravity.at(p.age) * p.gravity + wind * m.wind_scale) * dt;
    let drag = m.drag.at(p.age);
    let s = p.vel.length();
    if drag != 0.0 && s > 0.0 {
        p.vel *= (s + drag * dt).max(0.0) / s;
    }
    p.pos += p.vel * dt;
    p.angle += p.spin * dt;
}

impl NodeRt {
    fn new(def: Arc<NodeDef>, rng: &mut Rng, turn: Quat, view_dist: f32) -> Self {
        if !def.lod_distances.is_empty() {
            let idx = def
                .lod_distances
                .iter()
                .position(|d| view_dist < *d)
                .unwrap_or(def.children.len().saturating_sub(1))
                .min(def.children.len().saturating_sub(1));
            if let Some(child) = def.children.get(idx) {
                return NodeRt::new(child.clone(), rng, turn, view_dist);
            }
        }
        let base = Affine3A::from_quat(turn) * def.xf.sample(rng);
        let speed = rng.range(def.motion.speed);
        let accel_scale = rng.range(def.motion.accel_scale);
        let spin = Vec3::from_array([0, 1, 2].map(|i| {
            let (c, r) = &def.motion.spin[i];
            c.at(0.0) * rng.range(*r)
        }));
        let spin_key_scale = Vec3::from_array([0, 1, 2].map(|i| {
            let (_, r) = &def.motion.spin_keys[i];
            rng.range(*r)
        }));
        let (roll, frame_start) = match &def.look {
            Some(Look::Billboard { rotation, .. }) => (rng.range(*rotation), 0.0),
            Some(Look::Model { frame_start, .. }) => (0.0, rng.range(*frame_start)),
            _ => (0.0, 0.0),
        };
        let children = match def.kind {
            Kind::Spawner { .. } => Vec::new(),
            _ => def
                .children
                .iter()
                .map(|c| NodeRt::new(c.clone(), rng, Quat::IDENTITY, view_dist))
                .collect(),
        };
        let life = def.life;
        Self {
            def,
            life,
            age: 0.0,
            base,
            speed,
            accel_scale,
            travel: 0.0,
            spin,
            spin_key_scale,
            spin_angle: Vec3::ZERO,
            roll,
            frame_start,
            anchor: None,
            view_dist,
            visual: None,
            children,
            emit: 0.0,
            emissions: 0,
            particles: Vec::new(),
            batch: None,
            ribbon: Vec::new(),
            haze_angle: 0.0,
        }
    }

    /// Advances the node by `dt` under its parent's world transform; false once it and all its
    /// children and particles are done (`0x83190798` node lifecycle state machine).
    fn step(&mut self, parent: Affine3A, dt: f32, stop: bool, rng: &mut Rng, cx: &mut Cx) -> bool {
        let def = self.def.clone();
        // A spawned copy is posed in the spawner's world at birth and then left there.
        let parent = self.anchor.unwrap_or(parent);
        self.age += dt;
        let t = self.age - def.delay;
        if t < 0.0 {
            return !stop;
        }
        if let Some(Look::Haze { spin, .. }) = &def.look {
            self.haze_angle = (self.haze_angle + spin.at(t) * dt).rem_euclid(std::f32::consts::TAU);
        }
        // Negative life runs until stopped (`0x83190d60`, `0x83190a14`, `0x83190c50`).
        // Finite life ends at `t >= life`, or early on `stop` if the node's stop flag is set.
        let own = if self.life < 0.0 {
            !stop
        } else {
            t < self.life && !(stop && def.stop_on_stop)
        };
        // `0x83122c70` selects the movement class from action 1 `[3]`/`[4]`/`[6]`; all three
        // ticks (`0x8316b8e8`, `0x8316bd20`, `0x8316b450`) integrate the `[1]` curve at `+8`,
        // with the `[2]` value stored at `+4` as the acceleration scale.
        advance_motion(
            &def.motion,
            self.accel_scale,
            &mut self.speed,
            &mut self.travel,
            t,
            dt,
        );
        let spin_keys = Vec3::from_array([0, 1, 2].map(|i| def.motion.spin_keys[i].0.at(t)));
        self.spin_angle += spin_keys * self.spin_key_scale * dt;
        let s = self.spin * t + self.spin_angle;
        let spin_rot = Quat::from_euler(EulerRot::YXZ, -s.y, s.x, -s.z);
        let local = spin_pose(self.base, spin_rot, self.travel, def.motion.spin_parent);
        let world = parent * local;
        // A stopped action-40 ribbon keeps drawing its remaining history until the samples age
        // past the trail life.
        let ribbon_has = !self.ribbon.is_empty();
        match (&def.look, own || ribbon_has) {
            (Some(look), true) => self.draw(look, t, parent, world, cx, own),
            _ => {
                if let Some(v) = self.visual.take() {
                    cx.despawn(v);
                }
            }
        }
        let alive = match &def.kind {
            Kind::Static => own,
            Kind::Spawner {
                count,
                emissions,
                interval,
                angle,
                scatter,
                child,
            } => {
                let can_spawn = own && (*emissions < 0 || self.emissions < (*emissions).max(1));
                if can_spawn {
                    self.emit -= dt;
                    if self.emit <= 0.0 {
                        self.emissions += 1;
                        for _ in 0..*count {
                            for c in child {
                                let turn = match scatter {
                                    Some(s) => rng.spawn_turn(*angle, *s),
                                    None => {
                                        Quat::from_rotation_arc(Vec3::Z, rng.cone(*angle))
                                    }
                                };
                                let mut born = NodeRt::new(c.clone(), rng, turn, self.view_dist);
                                if born.life < 0.0 {
                                    born.life = look_span(&born.def).max(1.0 / 60.0);
                                }
                                // f0000301's 2020 child is an infinite model 61 whose colour
                                // runs blue to orange over 2.5 s. Following the nozzle piles
                                // every copy on the last key; the chase camera then only sees
                                // the young blue end of a trail left behind the AC.
                                born.anchor = Some(world);
                                self.children.push(born);
                            }
                        }
                        self.emit = if *interval > 0.0 {
                            self.emit + interval
                        } else {
                            f32::INFINITY
                        };
                    }
                }
                // Spawner stays alive while it still has emissions left (or spawned children live).
                own && (*emissions < 0 || self.emissions < (*emissions).max(1))
            }
            Kind::Cluster(c) => self.cluster(c, t, own, world, dt, rng, cx),
        };
        // Structural children (`anchor.is_none()`) inherit parent expiry as `stop` so an
        // infinite-life child cluster under a finite-life 2101 parent (e.g. f0000098 idle
        // exhaust, f0001404 walk dust, f0001405 landing dust) stops emitting when the parent
        // expires and lets its existing particles fade out. Spawned copies (`anchor.is_some()`)
        // are independent world instances and only stop on effect-level `stop`.
        self.children.retain_mut(|c| {
            let child_stop = if c.anchor.is_some() {
                stop
            } else {
                stop || !own
            };
            let live = c.step(world, dt, child_stop, rng, cx);
            if !live {
                c.clear(cx);
            }
            live
        });
        alive || !self.children.is_empty() || !self.ribbon.is_empty()
    }

    fn clear(&mut self, cx: &mut Cx) {
        for v in [self.visual.take(), self.batch.take()]
            .into_iter()
            .flatten()
        {
            cx.despawn(v);
        }
        for c in &mut self.children {
            c.clear(cx);
        }
    }

    fn draw(
        &mut self,
        look: &Look,
        t: f32,
        parent: Affine3A,
        world: Affine3A,
        cx: &mut Cx,
        emit: bool,
    ) {
        let (_, rot, pos) = world.to_scale_rotation_translation();
        let k = scale_of(world);
        match look {
            Look::Billboard {
                texture,
                blend,
                width,
                height,
                width_scale,
                height_scale,
                uniform,
                color,
                frames,
                spin,
                ..
            } => {
                if self.visual.is_none() {
                    let tex = cx.lib.texture(*texture, cx.images);
                    let static_mat = color.keys.len() <= 1 && frames.total <= 1;
                    let material = if static_mat {
                        cx.shared_material(tex, *blend, color.at(0.0) * cx.intensity)
                    } else {
                        cx.material(tex, *blend)
                    };
                    let e = cx.spawn(
                        (
                            Mesh3d(cx.lib.quad.clone()),
                            MeshMaterial3d(material.clone()),
                        ),
                        Transform::from_translation(pos).with_scale(Vec3::ZERO),
                    );
                    self.visual = Some(Visual {
                        entities: vec![e],
                        material,
                        shared_material: static_mat,
                        mesh: None,
                    });
                }
                let v = self.visual.as_ref().unwrap();
                let roll = self.roll + spin.at(t) * t;
                // Slot 3/4 `def+0x30`/`def+0x38`, multiplied into the particle width/height
                // at `0x835b9950`/`0x835b9970`; bit 0 of `def+0xb4` copies width to height at
                // `0x835b9954`.
                let w = width.at(t) * width_scale;
                let h = if *uniform {
                    w
                } else {
                    height.at(t) * height_scale
                };
                let scale = Vec3::new(w * k, h * k, 1.0);
                let tf = Transform {
                    translation: pos,
                    rotation: cx.camera_rot * Quat::from_rotation_z(roll),
                    scale,
                };
                if !v.shared_material {
                    if let Some(mut m) = cx.materials.get_mut(&v.material) {
                        m.base_color = fx_color(color.at(t) * cx.intensity, *blend);
                        let (o, s) = frames.rect(t, 0.0);
                        m.uv_transform = Affine2::from_scale_angle_translation(s, 0.0, o);
                    }
                }
                cx.moves.push((v.entities[0], tf, None));
            }
            Look::Model {
                model,
                blend,
                scale,
                scale_clamp,
                uniform,
                color,
                frames,
                draw_mode,
                ..
            } => {
                if self.visual.is_none() {
                    let Some(parts) = cx.lib.model(*model, cx.meshes, cx.images) else {
                        return;
                    };
                    let tex = parts.first().and_then(|p| p.texture.clone());
                    let static_mat = color.keys.len() <= 1 && frames.total <= 1;
                    let material = if static_mat {
                        cx.shared_material(tex, *blend, color.at(0.0) * cx.intensity)
                    } else {
                        cx.material(tex, *blend)
                    };
                    let entities = parts
                        .iter()
                        .map(|p| {
                            cx.spawn(
                                (Mesh3d(p.mesh.clone()), MeshMaterial3d(material.clone())),
                                Transform::from_translation(pos).with_scale(Vec3::ZERO),
                            )
                        })
                        .collect();
                    self.visual = Some(Visual {
                        entities,
                        material,
                        shared_material: static_mat,
                        mesh: None,
                    });
                }
                let v = self.visual.as_ref().unwrap();
                // 0x82c70860 switches on def+0x24. Every ac_boost action 61 authors mode 2,
                // whose path at 0x82c711d8 uses the node transform; the 1/3/4/5 preludes only
                // re-permute the billboard basis, so no extra basis is applied here.
                let _mode = *draw_mode;
                let raw = if *uniform {
                    Vec3::splat(scale[0].at(t))
                } else {
                    Vec3::new(scale[0].at(t), scale[1].at(t), scale[2].at(t))
                };
                // Slots 4/5/6 clamp each scale curve around 1.0 (0x83104390).
                let s = Vec3::new(
                    clamp_scale(raw.x, scale_clamp[0]),
                    clamp_scale(raw.y, scale_clamp[1]),
                    clamp_scale(raw.z, scale_clamp[2]),
                );
                let tf = Transform {
                    translation: pos,
                    rotation: rot,
                    scale: s * k,
                };
                if !v.shared_material {
                    // s1020 / s1011 UVs already sit in one atlas cell. Scaling them by the
                    // cell (right for a 0–1 billboard quad) samples an empty corner and the
                    // flame mesh disappears. Slide the cell instead.
                    let (o, s) = frames.rect(t, self.frame_start);
                    let slide = cx
                        .lib
                        .model(*model, cx.meshes, cx.images)
                        .is_some_and(|parts| parts.iter().all(|p| uvs_in_cell(&p.uvs, s)));
                    let material = v.material.clone();
                    if let Some(mut m) = cx.materials.get_mut(&material) {
                        m.base_color = fx_color(color.at(t) * cx.intensity, *blend);
                        m.uv_transform = if slide {
                            Affine2::from_translation(o)
                        } else {
                            Affine2::from_scale_angle_translation(s, 0.0, o)
                        };
                    }
                }
                // f4104/f4211/f4216 put the physical energy-core mesh on the hilt..tip
                // segment. A static card at the effect point leaves the 26 m blade model
                // off the blade; stretch it from the animated hilt and orient its +Z at the
                // tip. Other action-61 models keep their authored effect transform.
                let beam = cx.blade.filter(|_| is_blade_beam_model(*model));
                if let Some(blade) = beam.filter(|b| b.length() > 0.05) {
                    let dir = blade.dir();
                    let beam_rot = Quat::from_rotation_arc(Vec3::Z, dir);
                    let parts = cx.lib.model(*model, cx.meshes, cx.images);
                    for (i, &e) in v.entities.iter().enumerate() {
                        let (z_min, z_span) = parts
                            .as_ref()
                            .and_then(|p| p.get(i))
                            .map_or((0.0, 1.0), |p| (p.z_min, p.z_span()));
                        let scale_z = blade.length() / z_span;
                        let beam_scale =
                            Vec3::new(s.x * k, s.y * k, (s.z * k * scale_z).max(0.001));
                        let translation = blade.hilt - beam_rot * Vec3::Z * (z_min * beam_scale.z);
                        let tf = Transform {
                            translation,
                            rotation: beam_rot,
                            scale: beam_scale,
                        };
                        cx.moves.push((e, tf, None));
                    }
                    cx.drawn += v.entities.len();
                } else {
                    for &e in &v.entities {
                        cx.moves.push((e, tf, None));
                    }
                    cx.drawn += v.entities.len();
                }
            }
            Look::Light { color, radius } => {
                let c = color.at(t);
                let light = PointLight {
                    color: Color::srgb(c.x, c.y, c.z),
                    intensity: LIGHT_LUMENS * c.w.max(0.0) * cx.intensity,
                    range: (radius.at(t) * k).max(0.01),
                    shadow_maps_enabled: false,
                    ..default()
                };
                let tf = Transform::from_translation(pos);
                match &self.visual {
                    Some(v) => cx.moves.push((v.entities[0], tf, Some(light))),
                    None => {
                        let e = cx.spawn(light, tf);
                        self.visual = Some(Visual {
                            entities: vec![e],
                            material: Handle::default(),
                            shared_material: true,
                            mesh: None,
                        });
                    }
                }
            }
            Look::Haze {
                variant,
                color_sampler,
                width,
                height,
                curve6,
                curve7,
                curve9,
                curve10,
                color,
                ..
            } => {
                // Action 43 is a screen-space refraction drawn by `crate::haze`: the marker
                // entity only carries the world position and the shader constants. Slot 0/18
                // pick the 360 technique (`0x831992d0`); the pass implements the Type1
                // normal-map path used by every ac_boost effect.
                let technique = haze_technique(*variant, color_sampler.at(t) != 0.0);
                if !(0xc..=0x11).contains(&technique) {
                    warn!("action 43: unexpected distortion technique {technique:#x}");
                }
                let h = HazeFx {
                    width: width.at(t) * k,
                    height: height.at(t) * k,
                    angle: self.haze_angle,
                    strength: curve7.at(t),
                    power: curve6.at(t),
                    normal_scale: Vec2::new(curve9.at(t), curve10.at(t)),
                    color: color.at(t) * cx.intensity,
                };
                if h.width <= 0.0 || h.height <= 0.0 {
                    return;
                }
                let e = match &self.visual {
                    Some(v) => v.entities[0],
                    None => {
                        let e = cx.spawn((h,), Transform::from_translation(pos));
                        self.visual = Some(Visual {
                            entities: vec![e],
                            material: Handle::default(),
                            shared_material: true,
                            mesh: None,
                        });
                        e
                    }
                };
                cx.haze.push((e, h));
                cx.moves.push((e, Transform::from_translation(pos), None));
            }
            Look::RadialBlur {
                radius,
                strength,
                color,
                ..
            } => {
                // Action 107 (FXParticleAppearance_RadialBlur, 0x835b3658) is a post-process
                // ring, not a world-space card. The marker keeps the world origin so the
                // screen-space pass can project it and scale the authored radius by depth.
                let b = RadialBlurFx {
                    radius_x: radius[0].at(t) * k,
                    radius_y: radius[1].at(t) * k,
                    strength: strength.at(t),
                    color: color.at(t) * cx.intensity,
                };
                let e = match &self.visual {
                    Some(v) => v.entities[0],
                    None => {
                        let e = cx.spawn((b,), Transform::from_translation(pos));
                        self.visual = Some(Visual {
                            entities: vec![e],
                            material: Handle::default(),
                            shared_material: true,
                            mesh: None,
                        });
                        e
                    }
                };
                cx.blur.push((e, b));
                cx.moves.push((e, Transform::from_translation(pos), None));
            }
            Look::Ribbon {
                texture,
                blend,
                width,
                interval,
                life,
                segments,
                fade,
                color,
            } => {
                // Sample the live blade tip when the effect carries a hilt..tip segment;
                // otherwise sample the parent effect point (the dummy), not this node's
                // own offset: f0000134's outer action 34 spins about Y at 201 rad/s, which
                // would alias a 0.1 m offset into noise.
                let anchor = cx
                    .blade
                    .map_or(Vec3::from(parent.translation), |blade| blade.tip);
                if emit {
                    let due = self
                        .ribbon
                        .last()
                        .is_none_or(|(st, _)| t - *st >= *interval);
                    if due {
                        self.ribbon.push((t, anchor));
                    }
                }
                let floor = t - life;
                self.ribbon.retain(|(st, _)| *st >= floor);
                // Keep the live head even between interval samples so the strip reaches the
                // nozzle instead of lagging one sample behind.
                let mut pts: Vec<(f32, Vec3)> = self.ribbon.clone();
                if emit
                    && pts
                        .last()
                        .is_none_or(|(_, p)| p.distance_squared(anchor) > 1e-6)
                {
                    pts.push((t, anchor));
                }
                if pts.len() < 2 {
                    return;
                }
                // 0x83197e90 -> 0x835b48f0 evaluates width, colour and fade *per emitted
                // sample* from that sample's own age (`r5+0x10`), not from the node's current
                // age. The segment alpha is `1 - clamp(age / def[0x1c])`; f0000134's slot 15
                // (`def+0x1c`) is 0.5 s, so only the newest half of the 1 s history is opaque.
                let fade_span = if *fade > 0.0 { *fade } else { *life };
                let b = ribbon_batch(
                    &pts, anchor, t, *life, fade_span, *segments, width, color, k, cx.camera,
                    *blend,
                );
                if self.visual.is_none() {
                    let tex = cx.lib.texture(*texture, cx.images);
                    let material = cx.shared_material(tex, *blend, Vec4::ONE);
                    let mesh = cx.meshes.add(Batch::default().mesh());
                    let e = cx.spawn(
                        (Mesh3d(mesh.clone()), MeshMaterial3d(material.clone())),
                        Transform::from_translation(anchor),
                    );
                    self.visual = Some(Visual {
                        entities: vec![e],
                        material,
                        shared_material: true,
                        mesh: Some(mesh),
                    });
                }
                if !b.pos.is_empty() {
                    cx.drawn += 1;
                }
                let v = self.visual.as_ref().unwrap();
                if let Some(mut m) = v.mesh.as_ref().and_then(|h| cx.meshes.get_mut(h)) {
                    *m = b.mesh();
                }
                cx.moves
                    .push((v.entities[0], Transform::from_translation(anchor), None));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cluster(
        &mut self,
        c: &ClusterDef,
        t: f32,
        own: bool,
        world: Affine3A,
        dt: f32,
        rng: &mut Rng,
        cx: &mut Cx,
    ) -> bool {
        let has_emissions = c.emissions < 0 || self.emissions < c.emissions;
        let in_window =
            c.emit_for < 0.0 || t < c.emit_for || (c.emit_for == 0.0 && self.emissions == 0);
        let emitting = own && has_emissions && in_window;
        if emitting {
            self.emit -= dt;
            while self.emit <= 0.0 {
                if c.emissions >= 0 && self.emissions >= c.emissions {
                    break;
                }
                self.emissions += 1;
                let n = c.count.at(t).round().max(0.0) as usize;
                let local_have = if c.look.follow {
                    self.particles.iter().filter(|p| !p.world).count()
                } else {
                    self.particles.iter().filter(|p| p.world).count()
                };
                for _ in 0..n.min(c.max.saturating_sub(local_have)) {
                    self.particles.push(self.particle(c, t, world, false, rng));
                }
                self.emit = if c.interval > 0.0 {
                    self.emit + c.interval
                } else {
                    f32::INFINITY
                };
            }
        }
        let still_emitting = own
            && (c.emissions < 0 || self.emissions < c.emissions)
            && (c.emit_for < 0.0 || t < c.emit_for);
        let scale = scale_of(world);
        let down_world = Vec3::NEG_Y * scale;
        let down_local = scale * world.inverse().transform_vector3(Vec3::NEG_Y);
        let wind_world = cx.wind * scale;
        let wind_local = scale * world.inverse().transform_vector3(cx.wind);
        for p in &mut self.particles {
            let down = if p.world { down_world } else { down_local };
            let wind = if p.world { wind_world } else { wind_local };
            step_particle(p, &c.motion, dt, down, wind);
        }
        self.particles.retain(|p| p.age < p.life);
        self.draw_batch(c, world, cx);
        still_emitting || !self.particles.is_empty()
    }

    fn particle(
        &self,
        c: &ClusterDef,
        t: f32,
        world: Affine3A,
        force_world: bool,
        rng: &mut Rng,
    ) -> Particle {
        // Slot 7 is cached by the 360 def reader at action+0x10 and never read by the emitter
        // evaluator; keep the authored value checked so the parsed slot is observable.
        debug_assert!((0..=1).contains(&c.emitter.serialized), "action 28 slot 7");
        let (local_offset, dir) = match &c.emitter.shape {
            EmitterShape::Cone => {
                let dir = rng.cone_biased(c.emitter.angle, c.emitter.lean);
                (Vec3::ZERO, c.emitter.emission.apply(dir))
            }
            EmitterShape::Circle { radius } => {
                // Action 30 (`FXClusterEmitter_Circle`): uniform around the horizontal XZ ring of
                // radius `r`, moving radially outward at polar tilt `angle` from +Y (`90°` = XZ).
                let phi = rng.next() * std::f32::consts::TAU;
                let (s, cs) = phi.sin_cos();
                let r = radius.at(t).max(0.0);
                let polar = c.emitter.angle.to_radians();
                let dir =
                    Vec3::new(cs * polar.sin(), polar.cos(), s * polar.sin()).normalize_or(Vec3::X);
                (Vec3::new(cs * r, 0.0, s * r), dir)
            }
            EmitterShape::Sphere { radius } => {
                // Action 31 (`FXClusterEmitter_Sphere`): random direction over `angle` (full apex
                // or full sphere when >= 180°), placed at distance `r` along that direction.
                let dir = rng.cone((c.emitter.angle * 2.0).min(360.0));
                let r = radius.at(t).max(0.0);
                (dir * r, dir)
            }
        };
        let speed = c.emitter.speed.sample(t, rng);
        let size = Vec3::new(
            c.emitter.size[0].sample(t, rng),
            c.emitter.size[1].sample(t, rng),
            c.emitter.size[2].sample(t, rng),
        );
        let tint = c.look.tint.0.lerp(c.look.tint.1, rng.next()) * c.emitter.color.at(t);
        // Slot 21 = 1 (the main-booster flame) stores the particle in the emitter frame, so the
        // jet stays on the nozzle. Slot 21 = 0 leaves it where it was born.
        let in_world = force_world || !c.look.follow;
        let (_, rot, _) = world.to_scale_rotation_translation();
        let (pos, vel, orient) = if in_world {
            (
                world.transform_point3(local_offset),
                world.transform_vector3(dir) * speed,
                rot * Quat::from_rotation_arc(Vec3::Z, dir),
            )
        } else {
            (
                local_offset,
                dir * speed,
                Quat::from_rotation_arc(Vec3::Z, dir),
            )
        };
        Particle {
            pos,
            vel,
            dir: orient,
            age: 0.0,
            life: rng.range(c.look.life).max(0.001),
            size,
            tint,
            angle: rng.range(c.look.rotation),
            spin: c.look.spin.at(0.0) * rng.range(c.look.spin_range),
            frame: rng.range(c.look.start_frame).floor(),
            streak: rng.range(c.look.streak),
            gravity: rng.range(c.motion.gravity_range),
            world: in_world,
        }
    }

    fn draw_batch(&mut self, c: &ClusterDef, world: Affine3A, cx: &mut Cx) {
        let origin = Vec3::from(world.translation);
        let model = match c.look.shape {
            Shape::Model(id) => match cx.lib.model(id, cx.meshes, cx.images) {
                Some(m) => Some(m),
                None => return,
            },
            Shape::Quad { .. } => None,
        };
        let mut b = Batch::default();
        let (right, up) = (cx.camera_rot * Vec3::X, cx.camera_rot * Vec3::Y);
        let k = scale_of(world);
        let blend = match &c.look.shape {
            Shape::Quad { blend, .. } => *blend,
            Shape::Model(_) => Blend::Add,
        };
        for p in &self.particles {
            let l = &c.look;
            let size = Vec3::new(
                l.size[0].at(p.age),
                l.size[1].at(p.age),
                l.size[2].at(p.age),
            ) * p.size
                * l.scale
                * k;
            let color = (l.color.at(p.age) * p.tint * cx.intensity).to_array();
            let rect = l.frames.rect(p.age, p.frame);
            let (center, vel) = if p.world {
                (p.pos, p.vel)
            } else {
                (
                    world.transform_point3(p.pos),
                    world.transform_vector3(p.vel),
                )
            };
            if let Some(parts) = &model {
                // Mesh +Z follows the dummy forward, as in the action 61 draw. s1011 is wide at
                // the nozzle and thins out along +Z: f0000131's glide jet.
                let (_, rot, _) = world.to_scale_rotation_translation();
                let orient = if p.world { p.dir } else { rot * p.dir };
                let m = Affine3A::from_scale_rotation_translation(
                    size,
                    orient * Quat::from_rotation_z(-p.angle),
                    center - origin,
                );
                for part in parts.iter() {
                    b.model(part, m, rect, color, blend);
                }
                continue;
            }
            let (r, u) = if p.streak > 0.0 && vel.length_squared() > 1e-6 {
                let axis = vel.normalize();
                let side = axis.cross(cx.camera - center).normalize_or_zero();
                (
                    side * size.x * 0.5,
                    axis * (vel.length() * p.streak).max(size.y) * 0.5,
                )
            } else {
                let (s, co) = p.angle.sin_cos();
                (
                    (right * co + up * s) * size.x * 0.5,
                    (up * co - right * s) * size.y * 0.5,
                )
            };
            let q = center - origin;
            b.quad([q - r - u, q + r - u, q + r + u, q - r + u], rect, color, blend);
        }
        if self.batch.is_none() {
            let texture = match (&c.look.shape, &model) {
                (Shape::Quad { texture: Some(id), .. }, _) => cx.lib.texture(*id, cx.images),
                (Shape::Quad { texture: None, .. }, _) => Some(cx.lib.dot.clone()),
                (Shape::Model(_), Some(parts)) => parts.first().and_then(|p| p.texture.clone()),
                _ => None,
            };
            let material = cx.shared_material(texture, blend, Vec4::ONE);
            let mesh = cx.meshes.add(b.mesh());
            let e = cx.spawn(
                (Mesh3d(mesh.clone()), MeshMaterial3d(material.clone())),
                Transform::from_translation(origin),
            );
            self.batch = Some(Visual {
                entities: vec![e],
                material,
                shared_material: true,
                mesh: Some(mesh),
            });
            return;
        }
        let v = self.batch.as_ref().unwrap();
        if let Some(mut m) = v.mesh.as_ref().and_then(|h| cx.meshes.get_mut(h)) {
            *m = b.mesh();
        }
        cx.moves
            .push((v.entities[0], Transform::from_translation(origin), None));
    }
}

/// Vertices of a particle batch, relative to the emitter.
#[derive(Default)]
struct Batch {
    pos: Vec<[f32; 3]>,
    uv: Vec<[f32; 2]>,
    color: Vec<[f32; 4]>,
    index: Vec<u32>,
}

impl Batch {
    fn quad(
        &mut self,
        corners: [Vec3; 4],
        (o, s): (Vec2, Vec2),
        color: [f32; 4],
        blend: Blend,
    ) {
        let i = self.pos.len() as u32;
        self.pos.extend(corners.map(|c| c.to_array()));
        self.uv.extend(
            [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]
                .map(|[u, v]| [o.x + u * s.x, o.y + v * s.y]),
        );
        self.color.extend([vertex_color(color, blend); 4]);
        self.index.extend([i, i + 1, i + 2, i, i + 2, i + 3]);
    }

    fn model(
        &mut self,
        part: &Part,
        m: Affine3A,
        (o, _): (Vec2, Vec2),
        color: [f32; 4],
        blend: Blend,
    ) {
        let i = self.pos.len() as u32;
        self.pos.extend(
            part.positions
                .iter()
                .map(|&p| m.transform_point3(p).to_array()),
        );
        // The mesh UVs already sit inside one atlas cell (s1020 is about 0.05–0.08 of a
        // 512-wide strip). Scaling them by the cell size samples a few texels and the card
        // goes flat white. Slide the cell by whole frames instead.
        self.uv
            .extend(part.uvs.iter().map(|[u, v]| [u + o.x, v + o.y]));
        self.color.extend(std::iter::repeat_n(
            vertex_color(color, blend),
            part.positions.len(),
        ));
        self.index.extend(part.indices.iter().map(|&k| i + k));
    }

    fn mesh(mut self) -> Mesh {
        if self.index.is_empty() {
            self.pos = vec![[0.0; 3]; 3];
            self.uv = vec![[0.0; 2]; 3];
            self.color = vec![[0.0; 4]; 3];
            self.index = vec![0, 1, 2];
        }
        let n = self.pos.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.pos);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 0.0, 1.0]; n]);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uv);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.color);
        mesh.insert_indices(Indices::U32(self.index));
        mesh
    }
}

fn linear(c: [f32; 4]) -> [f32; 4] {
    Color::srgba(c[0], c[1], c[2], c[3])
        .to_linear()
        .to_f32_array()
}

#[allow(clippy::too_many_arguments)]
fn simulate(
    time: Res<Time>,
    lib: Option<ResMut<Library>>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SfxVisual>,
            Without<crate::env::WaterReflectionCamera>,
        ),
    >,
    mut effects: Query<(Entity, &mut Sfx, &GlobalTransform, Option<&BladeSegment>)>,
    mut visuals: Query<
        (
            &mut Transform,
            &mut GlobalTransform,
            Option<&mut PointLight>,
            Option<&mut HazeFx>,
            Option<&mut RadialBlurFx>,
        ),
        (With<SfxVisual>, Without<Sfx>),
    >,
) {
    let Some(mut lib) = lib else { return };
    let (camera, camera_rot) = cameras
        .iter()
        .next()
        .map_or((Vec3::ZERO, Quat::IDENTITY), |c| {
            let (_, r, t) = c.to_scale_rotation_translation();
            (t, r)
        });
    let dt = time.delta_secs().min(0.1);
    for (entity, mut sfx, at, blade) in &mut effects {
        let stop = sfx.stopping;
        if sfx.run.is_none() {
            let Some(roots) = lib.effect(sfx.id) else {
                commands.entity(entity).try_despawn();
                continue;
            };
            lib.seed = lib
                .seed
                .wrapping_mul(747_796_405)
                .wrapping_add(2_891_336_453);
            let mut rng = Rng(lib.seed | 1);
            let view_dist = camera.distance(at.translation());
            let nodes = roots
                .iter()
                .map(|d| NodeRt::new(d.clone(), &mut rng, Quat::IDENTITY, view_dist))
                .collect();
            sfx.run = Some(Run { nodes, rng });
        }
        let intensity = sfx.intensity;
        let run = sfx.run.as_mut().unwrap();
        let mut cx = Cx {
            commands: &mut commands,
            lib: &mut lib,
            meshes: &mut meshes,
            materials: &mut materials,
            images: &mut images,
            intensity,
            camera,
            camera_rot,
            wind: Vec3::ZERO,
            owner: entity,
            moves: Vec::new(),
            haze: Vec::new(),
            blur: Vec::new(),
            blade: blade.copied(),
            drawn: 0,
        };
        let world = at.affine();
        let Run { nodes, rng } = run;
        nodes.retain_mut(|n| {
            let live = n.step(world, dt, stop, rng, &mut cx);
            if !live {
                n.clear(&mut cx);
            }
            live
        });
        for (e, tf, light) in std::mem::take(&mut cx.moves) {
            if let Ok((mut t, mut g, l, _, _)) = visuals.get_mut(e) {
                *t = tf;
                *g = GlobalTransform::from(tf);
                if let (Some(mut l), Some(light)) = (l, light) {
                    *l = light;
                }
            }
        }
        for (e, haze) in std::mem::take(&mut cx.haze) {
            if let Ok((_, _, _, Some(mut h), _)) = visuals.get_mut(e) {
                *h = haze;
            }
        }
        for (e, blur) in std::mem::take(&mut cx.blur) {
            if let Ok((_, _, _, _, Some(mut b))) = visuals.get_mut(e) {
                *b = blur;
            }
        }
        if nodes.is_empty() {
            commands.entity(entity).try_despawn();
        }
    }
}

/// Despawns visuals whose effect entity is gone (despawned with its AC, or ended).
fn sweep(
    mut commands: Commands,
    visuals: Query<(Entity, &SfxVisual)>,
    effects: Query<(), With<Sfx>>,
) {
    for (e, v) in &visuals {
        if !effects.contains(v.0) {
            commands.entity(e).try_despawn();
        }
    }
}

/// Booster FX modes from the 360 dispatcher `0x828932a0` (`r7`):
/// 0 normal, 1 glide, 3 kick, 4 wall jump, 5 high boost. These are the numeric IDs the 360
/// switches on; the enum is explicit so the function and its tests cannot drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoostMode {
    Normal = 0,
    Glide = 1,
    Kick = 3,
    WallJump = 4,
    HighBoost = 5,
}

impl BoostMode {
    /// The primary effect id selected by `0x828932a0` for the mode. Normal uses the
    /// `ac_main_booster` map row field; the one-shot modes use the ids written by `0x82893ec0`.
    pub(crate) fn effect_id(self, row: &MapSfxparamSt) -> i32 {
        match self {
            Self::Normal => i32::from(row.ac_main_booster),
            Self::Glide => GLIDE_MAIN,
            Self::Kick => KICK,
            Self::WallJump => WALL_JUMP,
            Self::HighBoost => HIGH_BOOST,
        }
    }

    /// Transform scale applied by the rewrite for modes whose 360 value is a direct instance
    /// scale (kick/wall-jump/high-boost). Glide stays at 1.0: `0x828923f8` receives the stick
    /// value as group *intensity*, not as a geometry scale.
    pub(crate) fn transform_scale(self, ctrl: &acvd_data::generated::ctrl::AcCtrlParam) -> f32 {
        match self {
            Self::Kick => ctrl.kick_sfx_scale,
            Self::WallJump => ctrl.wall_jump_sfx_scale,
            Self::HighBoost => QB_LARGE_SCALE,
            Self::Normal | Self::Glide => 1.0,
        }
    }
}

/// One effect the dispatcher wants on a dummy: id, uniform transform scale, and the group
/// intensity (`0x828923f8` f1). Glide 131/120 use intensity and keep scale 1.0, because the
/// 360 applies f1 through the slot vtable, not by shrinking the cone geometry.
struct Play {
    id: i32,
    scale: f32,
    intensity: f32,
}

/// `0x82825918`: eight 45° sectors of the move stick. 0 is no stick. Values 6, 7 and 8 are the
/// rear three sectors (more than 112.5° off forward). The table at `0x8208fe2c` is
/// `[1, 3, 5, 8, 6, 7, 4, 2]`.
fn rear_stick(stick: Vec2) -> bool {
    if stick.length_squared() < 1e-8 {
        return false;
    }
    let deg = stick.x.atan2(stick.y).to_degrees();
    let index = ((deg + 22.5) / 45.0 + 8.0) as i32 & 7;
    const TABLE: [u8; 8] = [1, 3, 5, 8, 6, 7, 4, 2];
    matches!(TABLE[index as usize], 6 | 7 | 8)
}

/// Effects for one dummy colour. `0x828932a0` / `0x82892f08`, fed by the lists built in
/// `0x82893ec0`:
/// - mode 0 normal: main 300 on nozzles 31-34 and light 299 on 41, foot 301 on 21-24,
///   back 302 on 25-28, all at scale 1.
/// - mode 1 glide (slots `+0x34` and `+0x38`): glide main 131 on 31-34 and glide foot 120 on
///   21-24, both at scale 1 with the clamped stick as group intensity. A rear stick also keeps
///   main 300.
/// - mode 3 kick: 119 at `kick_sfx_scale`; mode 4 wall jump: 137 at `wall_jump_sfx_scale`;
///   mode 5 high boost: 766 at 1.5.
/// - strafe: back 302 on dummies 11/12 (stick x > 0.1) or 13/14 (stick x < -0.1), scale |x|,
///   with the light on 42 or 43.
fn booster_plays(
    id: u8,
    stick: Vec2,
    mode: BoostMode,
    active: bool,
    intensity: f32,
    scale: f32,
    row: &acvd_data::generated::sfx::MapSfxparamSt,
) -> Vec<Play> {
    if !active {
        return Vec::new();
    }
    let main = i32::from(row.ac_main_booster);
    let back = i32::from(row.ac_back_booster);
    let foot = i32::from(row.ac_foot_booster);
    let light = i32::from(row.ac_booster_light);
    let mut out = Vec::new();
    let push = |out: &mut Vec<Play>, id: i32, scale: f32, intensity: f32| {
        if id > 0 {
            out.push(Play {
                id,
                scale,
                intensity,
            });
        }
    };
    if MAIN_NOZZLES.contains(&id) {
        match mode {
            BoostMode::Glide => {
                if rear_stick(stick) {
                    push(&mut out, main, 1.0, 1.0);
                }
                // 0x828923f8 / 0x82892f08 pass the stick value as group intensity. Keep the
                // f0000131 cone geometry at 1.0; only the intensity follows the stick.
                push(&mut out, GLIDE_MAIN, 1.0, intensity);
            }
            BoostMode::Kick => push(&mut out, mode.effect_id(row), scale, 1.0),
            BoostMode::WallJump => push(&mut out, mode.effect_id(row), scale, 1.0),
            BoostMode::HighBoost => push(&mut out, mode.effect_id(row), scale, 1.0),
            BoostMode::Normal => push(&mut out, main, 1.0, 1.0),
        }
    }
    if id == 41 {
        push(&mut out, light, 1.0, 1.0);
    }
    // Slot records built by `0x82893ec0` (read at runtime in `private/xenia/P4D_GLIDE.jsonl`):
    // 21..24 -> foot 301, replaced by 120 while gliding; 31..34 -> main 300, replaced by 131;
    // 25..28 -> back 302 (front l2/r2 boosters); 41 -> light 299 in each group. The glide run
    // starts four 131s and two 120s, and the 5001 legs carry exactly the dummies 21/22 that
    // take 120. Design 5010 also carries the front dummies 25/26 for the 302 group.
    if (mode == BoostMode::Normal || mode == BoostMode::Glide) && FRONT_NOZZLES.contains(&id) {
        push(&mut out, back, 1.0, 1.0);
    }
    if mode == BoostMode::Normal || mode == BoostMode::Glide {
        if LEG_NOZZLES.contains(&id) {
            if mode == BoostMode::Glide {
                push(&mut out, GLIDE_FOOT, 1.0, intensity);
            } else {
                push(&mut out, foot, 1.0, 1.0);
            }
        }
    }
    if mode == BoostMode::Normal || mode == BoostMode::Glide {
        if stick.x > SIDE_STICK && matches!(id, 11 | 12) {
            push(&mut out, foot, stick.x, stick.x);
        }
        if stick.x > SIDE_STICK && id == 42 {
            push(&mut out, light, stick.x, stick.x);
        }
        if stick.x < -SIDE_STICK && matches!(id, 13 | 14) {
            push(&mut out, foot, -stick.x, -stick.x);
        }
        if stick.x < -SIDE_STICK && id == 43 {
            push(&mut out, light, -stick.x, -stick.x);
        }
    }
    out
}

#[derive(Default)]
struct Tally {
    nodes: u32,
    spawners: u32,
    spawned: u32,
    particles: u32,
    drawn: u32,
}

fn tally(n: &NodeRt, t: &mut Tally) {
    t.nodes += 1;
    t.particles += n.particles.len() as u32;
    if n.visual.is_some() || n.batch.is_some() {
        t.drawn += 1;
    }
    if matches!(n.def.kind, Kind::Spawner { .. }) {
        t.spawners += 1;
        t.spawned += n.children.len() as u32;
    }
    for c in &n.children {
        tally(c, t);
    }
}

fn sfx_probe(sfx: &Sfx) -> String {
    let Some(run) = &sfx.run else {
        return format!("run=none stop={}", u8::from(sfx.stopping));
    };
    let mut t = Tally::default();
    for n in &run.nodes {
        tally(n, &mut t);
    }
    format!(
        "nodes={} spawners={} spawned={} particles={} drawn={} stop={}",
        t.nodes,
        t.spawners,
        t.spawned,
        t.particles,
        t.drawn,
        u8::from(sfx.stopping)
    )
}

/// Logs booster effects on the frame [`ShotMark`] names. `take_shot` sets that path in Update;
/// this runs after [`simulate`] in PostUpdate, which is the state the screenshot renders.
fn probe_shot(
    mark: Option<ResMut<ShotMark>>,
    pilots: Query<(&Pilot, &Transform)>,
    points: Query<(&EffectPoint, &GlobalTransform)>,
    effects: Query<(&Sfx, &GlobalTransform)>,
    visuals: Query<(&SfxVisual, &Transform)>,
    cameras: Query<&GlobalTransform, (With<Camera3d>, Without<crate::env::WaterReflectionCamera>)>,
) {
    let Some(mut mark) = mark else { return };
    let Some(path) = mark.path.take() else { return };
    let Ok((pilot, at)) = pilots.single() else {
        eprintln!("SHOT {} no pilot", path.display());
        return;
    };
    let cam = cameras
        .iter()
        .next()
        .map(|c| c.rotation() * Vec3::NEG_Z)
        .unwrap_or(Vec3::Z);
    eprintln!(
        "SHOT {} pos=({:.2},{:.2},{:.2}) glide={} glide_qb={} boost={} air={} stick=({:.3},{:.3}) speed={:.3} vel=({:.2},{:.2},{:.2}) cam=({:.2},{:.2},{:.2})",
        path.display(),
        at.translation.x,
        at.translation.y,
        at.translation.z,
        u8::from(pilot.glide),
        u8::from(pilot.glide_qb),
        u8::from(pilot.boost),
        u8::from(pilot.airborne),
        pilot.command.x,
        pilot.command.y,
        pilot.velocity.with_y(0.0).length(),
        pilot.velocity.x,
        pilot.velocity.y,
        pilot.velocity.z,
        cam.x,
        cam.y,
        cam.z
    );
    let mut rows: Vec<_> = points.iter().collect();
    rows.sort_by_key(|(p, _)| (p.column, p.id));
    let mut shown = 0u32;
    for (p, xf) in rows {
        if p.playing.is_empty() {
            continue;
        }
        let at = xf.translation();
        for (id, fx, scale) in &p.playing {
            shown += 1;
            let body = effects
                .get(*fx)
                .map(|(s, _)| sfx_probe(s))
                .unwrap_or_else(|_| "missing".to_string());
            let axis = effects
                .get(*fx)
                .map(|(_, g)| g.rotation() * Vec3::Z)
                .unwrap_or(Vec3::ZERO);
            let mut n = 0u32;
            let mut lo = Vec3::splat(f32::MAX);
            let mut hi = Vec3::splat(f32::MIN);
            let mut max_z = 0.0f32;
            for (v, tf) in &visuals {
                if v.0 != *fx {
                    continue;
                }
                n += 1;
                lo = lo.min(tf.translation);
                hi = hi.max(tf.translation);
                max_z = max_z.max(tf.scale.z.abs());
            }
            let span = if n == 0 { Vec3::ZERO } else { hi - lo };
            eprintln!(
                "SHOT {} dummy {} ({}) f{id} scale={scale:.3} at=({:.1},{:.1},{:.1}) {body} vis={n} span=({:.1},{:.1},{:.1}) maxz={max_z:.2} axis=({:.2},{:.2},{:.2})",
                path.display(),
                p.id,
                p.column,
                at.x,
                at.y,
                at.z,
                span.x,
                span.y,
                span.z,
                axis.x,
                axis.y,
                axis.z
            );
        }
    }
    if shown == 0 {
        eprintln!("SHOT {} no booster effects playing", path.display());
    }
    let mut all_fx = 0u32;
    for (sfx, xf) in &effects {
        all_fx += 1;
        let at = xf.translation();
        let body = sfx_probe(sfx);
        eprintln!(
            "SHOT {} active_sfx f{} at=({:.2},{:.2},{:.2}) {body}",
            path.display(),
            sfx.id,
            at.x,
            at.y,
            at.z,
        );
        if let Some(run) = &sfx.run {
            for (i, n) in run.nodes.iter().enumerate() {
                let kind_desc = match &n.def.kind {
                    Kind::Static => "Static".to_string(),
                    Kind::Spawner {
                        count,
                        emissions,
                        interval,
                        ..
                    } => format!(
                        "Spawner(count={count} emis={}/{emissions} int={interval:.4} children={})",
                        n.emissions,
                        n.children.len()
                    ),
                    Kind::Cluster(c) => format!(
                        "Cluster(emit_for={:.4} int={:.4} max={} parts={} follow={} p_life={:.3}..{:.3})",
                        c.emit_for,
                        c.interval,
                        c.max,
                        n.particles.len(),
                        u8::from(c.look.follow),
                        c.look.life.0,
                        c.look.life.1
                    ),
                };
                eprintln!(
                    "SHOT {}   node[{i}] age={:.3} life={:.4} delay={:.4} {kind_desc}",
                    path.display(),
                    n.age,
                    n.life,
                    n.def.delay,
                );
            }
        }
    }
    eprintln!("SHOT {} total_active_sfx={all_fx}", path.display());
}

/// Lights the booster effects. The groups and which state plays them are `0x828932a0`.
pub fn boosters(
    mut commands: Commands,
    pilots: Query<&Pilot>,
    mut points: Query<(Entity, &mut EffectPoint)>,
    mut effects: Query<&mut Sfx>,
    mut xforms: Query<&mut Transform>,
) {
    let Ok(pilot) = pilots.single() else { return };
    let Some(row) = find(PARAM_MAPSFXPARAM_BIN, 0).map(|r| &r.data) else {
        return;
    };
    let stick = pilot.command;
    let glide = pilot.glide && pilot.boost;
    // f0000134 ribbon trails belong to the air glide. Stop them when it ends; each node keeps
    // its remaining second of samples while they age out.
    if !glide {
        for mut s in &mut effects {
            if s.id == GLIDE_TRAIL {
                s.stop();
            }
        }
    }
    let wj_accel = pilot.in_wall_jump_accel();
    let kicking = pilot.in_kick();
    let blade_dash = pilot.in_blade_dash();
    // 0x828932a0 r7 mode: 4 wall jump, 3 kick, 5 high boost, 1 glide, 0 normal. High Boost
    // wins over the glide during a glide quick boost (the movement substate is HighBoostState
    // while the glide top-level action stays alive), so the 766 burst plays through the burst.
    let mode = if wj_accel {
        BoostMode::WallJump
    } else if kicking {
        BoostMode::Kick
    } else if pilot.in_quick_boost()
        && !matches!(pilot.qb, Some(crate::control::QbPhase::Charge { .. }))
    {
        BoostMode::HighBoost
    } else if glide || blade_dash {
        BoostMode::Glide
    } else {
        BoostMode::Normal
    };
    // 0x82892f08 passes f1 as the group intensity. Glide takes the clamped stick length;
    // kick/wall-jump/high-boost keep the scale values from the sheets. Blade dash reuses the
    // glide effect at full stick intensity.
    let intensity = if mode == BoostMode::Glide {
        if blade_dash {
            GLIDE_SFX_SCALE
        } else {
            stick.length().clamp(0.0, GLIDE_SFX_SCALE)
        }
    } else {
        1.0
    };
    let scale = mode.transform_scale(&pilot.ctrl);
    let moving = stick.length() > SIDE_STICK || pilot.velocity.with_y(0.0).length() > BOOST_MOVING;
    let active = match mode {
        BoostMode::WallJump | BoostMode::Kick | BoostMode::HighBoost => true,
        BoostMode::Glide => (glide && intensity > 0.0) || blade_dash,
        BoostMode::Normal => pilot.boost && (pilot.airborne || moving),
    };
    for (e, mut p) in &mut points {
        let want = booster_plays(p.id, stick, mode, active, intensity, scale, row);
        p.playing.retain(|(_, fx, _)| effects.contains(*fx));
        for (id, fx, applied) in p.playing.clone() {
            if !want.iter().any(|w| w.id == id) {
                if let Ok(mut s) = effects.get_mut(fx) {
                    s.stop();
                }
            } else if let Some(w) = want.iter().find(|w| w.id == id) {
                if (applied - w.scale).abs() > 0.001 {
                    if let Ok(mut t) = xforms.get_mut(fx) {
                        t.scale = Vec3::splat(w.scale.max(0.001));
                    }
                }
                if let Ok(mut s) = effects.get_mut(fx) {
                    s.intensity = w.intensity;
                }
            }
        }
        p.playing.retain(|(_, fx, _)| {
            effects.contains(*fx) && !effects.get(*fx).is_ok_and(|s| s.stopping)
        });
        for w in &want {
            if p.playing.iter().any(|(id, _, _)| *id == w.id) {
                if let Some(slot) = p.playing.iter_mut().find(|(id, _, _)| *id == w.id) {
                    slot.2 = w.scale;
                }
                continue;
            }
            let fx = commands
                .spawn((
                    Sfx::with_intensity(w.id, w.intensity),
                    Transform::from_scale(Vec3::splat(w.scale.max(0.001))),
                    Visibility::default(),
                    ChildOf(e),
                ))
                .id();
            p.playing.push((w.id, fx, w.scale));
        }
    }
}

/// Selects the Quick Boost effect ID from `MapSfxparamSt` matching 360 `0x82891ce8`:
/// - `scale > 1.0` -> `ac_qb_large` (`305`)
/// - `scale < 1.0` -> `ac_qb_shortage` (`304`)
/// - `scale == 1.0` -> `ac_qb_normal` (`303`)
pub(crate) fn qb_sfx_id(scale: f32, row: &MapSfxparamSt) -> i32 {
    if scale > 1.0 {
        i32::from(row.ac_qb_large)
    } else if scale < 1.0 {
        i32::from(row.ac_qb_shortage)
    } else {
        i32::from(row.ac_qb_normal)
    }
}

/// Extra FFX bursts triggered by `HighBoostState` TAE events `0xC1D..=0xC22` (`0x8283c8d0` ->
/// `0x828a816c`, verified in `private/xenia/fx_polish2.jsonl` lines 95–98, 134–138, 195–198):
/// - `0xC1D`/`0xC1E` (charge enter, ground/air): wind-up only
/// - `0xC1F`/`0xC20` (normal release, ground/air): `f0000766` (`0x2FE`) at scale `1.5`
/// - `0xC21`/`0xC22` (second-stage release, ground/air): `f0000121` (`0x79`) + `f0000766` at `1.5`
pub(crate) fn qb_tae_ffx(tae_id: u32) -> &'static [(i32, f32)] {
    match tae_id {
        0x0C1F | 0x0C20 => &[(766, 1.5)],
        0x0C21 | 0x0C22 => &[(121, 1.5), (766, 1.5)],
        _ => &[],
    }
}

/// Which booster dummy sockets fire on a Quick Boost in body-relative eighth `0..=7`
/// (`0` forward, `2` right, `4` back, `6` left; 360 `0x828926b0` / `0x82893ec0`).
fn qb_nozzle_matches(eighth: u8, dummy_id: u8) -> bool {
    match eighth & 7 {
        0 => MAIN_NOZZLES.contains(&dummy_id),
        1 => MAIN_NOZZLES.contains(&dummy_id) || matches!(dummy_id, 11 | 12),
        2 => matches!(dummy_id, 11 | 12),
        3 => LEG_NOZZLES.contains(&dummy_id) || matches!(dummy_id, 11 | 12),
        4 => LEG_NOZZLES.contains(&dummy_id) || MAIN_NOZZLES.contains(&dummy_id),
        5 => LEG_NOZZLES.contains(&dummy_id) || matches!(dummy_id, 13 | 14),
        6 => matches!(dummy_id, 13 | 14),
        7 => MAIN_NOZZLES.contains(&dummy_id) || matches!(dummy_id, 13 | 14),
        _ => false,
    }
}

#[derive(Default)]
struct QbSfxState {
    quick_boosts: u32,
    qb_shortages: u32,
}

/// Fires one-shot Quick Boost effects:
/// - EN shortage (`304`, `ac_qb_shortage`, scale `< 1.0`, `0x82891ce8`)
/// - Normal QB (`303`, `ac_qb_normal`, scale `1.0`) + TAE `0xC1F`/`0xC20` (`766` @ 1.5)
/// - Second-Stage / Large QB (`305`, `ac_qb_large`, scale `> 1.0`) + TAE `0xC21`/`0xC22`
///   (`121` + `766` @ 1.5)
fn qb_sfx(
    mut commands: Commands,
    pilots: Query<(&Pilot, &Transform)>,
    points: Query<(Entity, &EffectPoint)>,
    mut state: Local<QbSfxState>,
) {
    let Ok((pilot, ac_tf)) = pilots.single() else {
        return;
    };
    let Some(row) = find(PARAM_MAPSFXPARAM_BIN, 0).map(|r| &r.data) else {
        return;
    };

    if pilot.qb_shortages != state.qb_shortages {
        state.qb_shortages = pilot.qb_shortages;
        let id = qb_sfx_id(QB_SHORTAGE_SCALE, row);
        if id > 0 {
            let mut spawned = false;
            for (e, p) in &points {
                if MAIN_NOZZLES.contains(&p.id) {
                    commands.spawn((
                        Sfx::new(id),
                        Transform::from_scale(Vec3::splat(QB_SHORTAGE_SCALE)),
                        Visibility::default(),
                        ChildOf(e),
                    ));
                    spawned = true;
                }
            }
            if !spawned {
                commands.spawn((
                    Sfx::new(id),
                    Transform::from_translation(ac_tf.translation + Vec3::Y * 4.0)
                        .with_scale(Vec3::splat(QB_SHORTAGE_SCALE)),
                ));
            }
        }
    }

    if pilot.quick_boosts != state.quick_boosts {
        state.quick_boosts = pilot.quick_boosts;
        let scale = if pilot.second_stage_qb {
            QB_LARGE_SCALE
        } else {
            1.0
        };
        let id = qb_sfx_id(scale, row);
        if id > 0 {
            let mut matched = Vec::new();
            let mut main_fallback = Vec::new();
            for (e, p) in &points {
                if qb_nozzle_matches(pilot.qb_eighth, p.id) {
                    matched.push(e);
                }
                if MAIN_NOZZLES.contains(&p.id) {
                    main_fallback.push(e);
                }
            }
            let targets = if matched.is_empty() {
                &main_fallback
            } else {
                &matched
            };
            if targets.is_empty() {
                commands.spawn((
                    Sfx::new(id),
                    Transform::from_translation(ac_tf.translation + Vec3::Y * 4.0)
                        .with_scale(Vec3::splat(scale)),
                ));
            } else {
                for &e in targets {
                    commands.spawn((
                        Sfx::new(id),
                        Transform::from_scale(Vec3::splat(scale)),
                        Visibility::default(),
                        ChildOf(e),
                    ));
                }
            }
        }
        // HighBoostState TAE 0xC1F..0xC22 bursts (`0x8283c8d0` -> `0x828a816c`, `fx_polish2.jsonl`).
        let primary_nozzle = points.iter().find(|(_, p)| p.id == 31).map(|(e, _)| e);
        for &(tae_fx, tae_scale) in qb_tae_ffx(pilot.last_qb_tae) {
            match primary_nozzle {
                Some(e) => {
                    commands.spawn((
                        Sfx::new(tae_fx),
                        Transform::from_scale(Vec3::splat(tae_scale)),
                        Visibility::default(),
                        ChildOf(e),
                    ));
                }
                None => {
                    commands.spawn((
                        Sfx::new(tae_fx),
                        Transform::from_translation(ac_tf.translation + Vec3::Y * 4.0)
                            .with_scale(Vec3::splat(tae_scale)),
                    ));
                }
            }
        }
    }
}

/// Resolves a `param/groundsfxparam.bin` effect ID for `row_id` (1 walk, 2 landing, 3 grounded
/// slide/boost, 7 kick) and HMD [`GroundSurface`] (360 `0x829ee1d0`).
pub(crate) fn ground_sfx_id(row_id: u32, surface: GroundSurface) -> i32 {
    let Some(row) = find(PARAM_GROUNDSFXPARAM_BIN, row_id) else {
        return 0;
    };
    let id = surface.sfx_id(&row.data);
    if id > 0 {
        id
    } else if surface == GroundSurface::Default {
        // `groundsfxparam.bin` leaves `default` at 0 on rows 1-3; fall back to `concrete`
        // (`1404`/`1405`/`1406`, confirmed on m4000 in `private/xenia/fx_polish.jsonl`).
        i32::from(row.data.concrete)
    } else {
        0
    }
}

#[derive(Default)]
struct GroundWaterState {
    landings: u32,
    wall_jumps: u32,
    /// Continuous looping grounded-slide dust entity (`groundsfxparam` row 3, e.g. `f0001406`,
    /// whose nodes have infinite life `-1/60` and must be stopped when sliding ends).
    slide_fx: Option<(i32, Entity)>,
    /// Continuous looping near-water spray entity (`envsfxparam` row 0 `water_spray_sfx_id = 1420`,
    /// `AcSfxCtrl + 0x690` `0x82382688`, whose nodes have infinite life `-1/60`).
    water_spray_fx: Option<(i32, Entity)>,
    submerged: bool,
}

/// Maintains a single continuous looping [`Sfx`] handle (`f0001406` / `f0001420`) at `at` when
/// `want_id > 0`, and stops it cleanly when `want_id <= 0` or the ID changes.
fn sync_loop_sfx(
    commands: &mut Commands,
    slot: &mut Option<(i32, Entity)>,
    want_id: i32,
    at: Vec3,
    effects: &mut Query<(&mut Sfx, &mut Transform), Without<Pilot>>,
) {
    if let Some((cur_id, e)) = *slot {
        match effects.get_mut(e) {
            Ok((mut sfx, mut tf)) => {
                if cur_id == want_id && want_id > 0 && !sfx.stopping {
                    tf.translation = at;
                    return;
                }
                sfx.stop();
                *slot = None;
            }
            Err(_) => {
                *slot = None;
            }
        }
    }
    if want_id > 0 {
        let e = commands
            .spawn((Sfx::new(want_id), Transform::from_translation(at)))
            .id();
        *slot = Some((want_id, e));
    }
}

/// Spawns ground walk/landing/grounded-boost/kick dust from `param/groundsfxparam.bin`
/// (`0x82835570` -> `0x82833d54`) and water entry/exit splashes + near-water spray from
/// `param/envsfxparam.bin` (`0x82382688` -> `0x82895200` / `0x82895240` / `0x82895290`).
#[allow(clippy::too_many_arguments)]
fn ground_and_water_sfx(
    mut commands: Commands,
    collision: Res<Collision>,
    water_return: Option<Res<crate::map::WaterReturnPoints>>,
    motion: Option<Res<crate::pose::Motion>>,
    mut pilots: Query<(&mut Pilot, &Transform)>,
    mut loop_fx: Query<(&mut Sfx, &mut Transform), Without<Pilot>>,
    mut state: Local<GroundWaterState>,
) {
    let Ok((mut pilot, ac_tf)) = pilots.single_mut() else {
        return;
    };
    let pos = ac_tf.translation;
    let surface = pilot.ground_surface;

    // 1. Walk dust (`groundsfxparam` row 1, `1404` on concrete) on TAE footsteps while grounded.
    if !pilot.airborne {
        if let Some(m) = motion.as_deref() {
            let walk_id = ground_sfx_id(GROUND_ROW_WALK, surface);
            if walk_id > 0 {
                for ev in &m.tae_events {
                    if let crate::pose::TaeFired::Footstep { .. } = ev {
                        commands.spawn((Sfx::new(walk_id), Transform::from_translation(pos)));
                    }
                }
            }
        }
    }

    // 2. Landing dust (`groundsfxparam` row 2, `1405` on concrete) on touchdown.
    if pilot.landings != state.landings {
        state.landings = pilot.landings;
        let land_id = ground_sfx_id(GROUND_ROW_LAND, surface);
        if land_id > 0 {
            commands.spawn((Sfx::new(land_id), Transform::from_translation(pos)));
        }
    }

    // 3. Grounded boost / slide dust (`groundsfxparam` row 3, continuous looping `1406` on concrete).
    let horiz_speed = pilot.velocity.with_y(0.0).length();
    let want_slide = if !pilot.airborne
        && (pilot.boost || pilot.in_quick_boost() || pilot.glide)
        && horiz_speed > GROUND_SLIDE_SPEED
    {
        ground_sfx_id(GROUND_ROW_SLIDE, surface)
    } else {
        0
    };
    sync_loop_sfx(
        &mut commands,
        &mut state.slide_fx,
        want_slide,
        pos,
        &mut loop_fx,
    );

    // 4. Wall-kick / surface kick-off dust (`groundsfxparam` row 7, `116`, `0x828358a0..0x82835918`:
    //    only fires on wall-jump or grounded surface kick contact, not mid-air boost-charge kick).
    if pilot.wall_jumps != state.wall_jumps {
        state.wall_jumps = pilot.wall_jumps;
        let kick_id = ground_sfx_id(GROUND_ROW_KICK, surface);
        if kick_id > 0 {
            commands.spawn((Sfx::new(kick_id), Transform::from_translation(pos)));
        }
    }

    // 5. Water splashes & continuous near-water spray (`envsfxparam.bin` row 0: 1419 / 1420).
    let Some(env_row) = find(PARAM_ENVSFXPARAM_BIN, 0).map(|r| &r.data) else {
        return;
    };
    let splash_id = i32::from(env_row.water_splash_sfx_id);
    let fly_out_id = i32::from(env_row.water_fly_out_sfx_id);
    let spray_id = i32::from(env_row.water_spray_sfx_id);

    if let Some(impact_at) = pilot.water_splash_at.take() {
        if splash_id > 0 {
            commands.spawn((Sfx::new(splash_id), Transform::from_translation(impact_at)));
        }
        state.submerged = false;
    }

    let water_y = collision
        .ray_down(pos + Vec3::Y * 54.6, pos.y - 50.0, Layer::Water)
        .or_else(|| water_return.as_deref().and_then(|w| w.water_height));
    if let Some(wy) = water_y {
        let now_submerged = pos.y <= wy;
        let at_water = Vec3::new(pos.x, wy, pos.z);
        if !state.submerged && now_submerged && splash_id > 0 {
            commands.spawn((Sfx::new(splash_id), Transform::from_translation(at_water)));
        } else if state.submerged && !now_submerged && fly_out_id > 0 {
            commands.spawn((Sfx::new(fly_out_id), Transform::from_translation(at_water)));
        }
        state.submerged = now_submerged;

        // Only emit continuous near-water spray over open water (not through a solid concrete
        // bridge or road surface that sits above `wy`).
        let ground_above_water = collision.ground_below(pos).is_some_and(|gy| gy > wy + 0.1);
        let clearance = pos.y - wy;
        let want_spray = if !ground_above_water
            && (-2.0..=WATER_SPRAY_CLEARANCE).contains(&clearance)
            && (pilot.boost || horiz_speed > BOOST_MOVING)
        {
            spray_id
        } else {
            0
        };
        sync_loop_sfx(
            &mut commands,
            &mut state.water_spray_fx,
            want_spray,
            at_water,
            &mut loop_fx,
        );
    } else {
        state.submerged = false;
        sync_loop_sfx(
            &mut commands,
            &mut state.water_spray_fx,
            0,
            pos,
            &mut loop_fx,
        );
    }
}

/// `--sfx`: keeps one copy of the effect playing 20 m ahead of and 5 m above the AC, facing up.
fn preview(
    mut commands: Commands,
    preview: Option<Res<Preview>>,
    acs: Query<&GlobalTransform, With<Pilot>>,
    effects: Query<&Sfx>,
    mut playing: Local<Option<Entity>>,
) {
    let Some(preview) = preview else { return };
    if playing.is_some_and(|e| effects.contains(e)) {
        return;
    }
    let Ok(ac) = acs.single() else { return };
    let at = ac.transform_point(Vec3::new(0.0, 5.0, -20.0));
    *playing = Some(
        commands
            .spawn((
                Sfx::new(preview.0),
                Transform::from_translation(at)
                    .with_rotation(Quat::from_rotation_arc(Vec3::Z, Vec3::Y)),
            ))
            .id(),
    );
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::f32::consts::PI;

    use acvd_data::find;
    use acvd_data::generated::sfx::{PARAM_ENVSFXPARAM_BIN, PARAM_MAPSFXPARAM_BIN};
    use bevy::color::ColorToComponents;
    use bevy::prelude::{Assets, Image, StandardMaterial, Vec2, Vec3, Vec4};

    use super::{
        additive_hdr, booster_plays, cached_material, fx_color, ground_sfx_id, qb_sfx_id,
        qb_tae_ffx, rear_stick, ribbon_batch, vertex_color, Blend, BoostMode, ColorCurve, Curve,
        RadialBlurFx, GLIDE_FOOT, GLIDE_MAIN, GLIDE_SFX_SCALE, GROUND_ROW_KICK, GROUND_ROW_LAND,
        GROUND_ROW_SLIDE, GROUND_ROW_WALK, HIGH_BOOST, KICK, QB_LARGE_SCALE, QB_SHORTAGE_SCALE,
        WALL_JUMP,
    };
    use crate::collision::GroundSurface;

    #[test]
    fn stick_sectors_match_the_360_table() {
        assert!(!rear_stick(Vec2::ZERO));
        assert!(!rear_stick(Vec2::new(0.0, 1.0)), "forward");
        assert!(!rear_stick(Vec2::new(1.0, 0.0)), "right");
        assert!(!rear_stick(Vec2::new(-1.0, 0.0)), "left");
        assert!(rear_stick(Vec2::new(0.0, -1.0)), "back");
        assert!(rear_stick(Vec2::new(0.5, -1.0)), "back-right");
        assert!(!rear_stick(Vec2::new(1.0, 0.4)), "forward-right");
    }

    #[test]
    fn booster_slots_match_the_360_record_table() {
        let row = &find(PARAM_MAPSFXPARAM_BIN, 0)
            .expect("mapsfxparam row 0")
            .data;
        let ids = |point, mode, scale| {
            booster_plays(
                point,
                Vec2::new(0.0, 1.0),
                mode,
                true,
                GLIDE_SFX_SCALE,
                scale,
                row,
            )
            .into_iter()
            .map(|p| p.id)
            .collect::<Vec<_>>()
        };
        // Slot records built by 0x82893ec0, read in private/xenia/P4D_GLIDE.jsonl:
        // 31..34 -> main 300 / glide 131, 21..24 -> foot 301 / glide 120, 25..28 -> back 302,
        // 41 -> light 299.
        assert_eq!(
            ids(31, BoostMode::Normal, 1.0),
            vec![i32::from(row.ac_main_booster)]
        );
        assert_eq!(ids(31, BoostMode::Glide, 1.0), vec![GLIDE_MAIN]);
        assert_eq!(
            ids(21, BoostMode::Normal, 1.0),
            vec![i32::from(row.ac_foot_booster)]
        );
        assert_eq!(ids(21, BoostMode::Glide, 1.0), vec![GLIDE_FOOT]);
        assert_eq!(
            ids(25, BoostMode::Normal, 1.0),
            vec![i32::from(row.ac_back_booster)]
        );
        assert_eq!(
            ids(25, BoostMode::Glide, 1.0),
            vec![i32::from(row.ac_back_booster)]
        );
        assert_eq!(
            ids(41, BoostMode::Glide, 1.0),
            vec![i32::from(row.ac_booster_light)]
        );
        assert!(
            !ids(31, BoostMode::Glide, 1.0).contains(&GLIDE_FOOT),
            "120 is not a main-nozzle effect"
        );
        assert!(
            !ids(21, BoostMode::Normal, 1.0).contains(&i32::from(row.ac_back_booster)),
            "21..24 take foot 301, not back 302"
        );
    }

    #[test]
    fn booster_mode_ids_match_360() {
        // 0x828932a0 mode values and the ids it selects: 0 normal, 1 glide, 3 kick,
        // 4 wall jump, 5 high boost. 0x82893ec0 writes +0x774/0x776/0x778 = 131/119/137 and
        // takes the normal ids from the MAP_SFXPARAM_ST row.
        let row = &find(PARAM_MAPSFXPARAM_BIN, 0)
            .expect("mapsfxparam row 0")
            .data;
        assert_eq!(BoostMode::Normal as i32, 0);
        assert_eq!(BoostMode::Glide as i32, 1);
        assert_eq!(BoostMode::Kick as i32, 3);
        assert_eq!(BoostMode::WallJump as i32, 4);
        assert_eq!(BoostMode::HighBoost as i32, 5);
        assert_eq!(
            BoostMode::Normal.effect_id(row),
            i32::from(row.ac_main_booster)
        );
        assert_eq!(BoostMode::Glide.effect_id(row), GLIDE_MAIN);
        assert_eq!(BoostMode::Kick.effect_id(row), KICK);
        assert_eq!(BoostMode::WallJump.effect_id(row), WALL_JUMP);
        assert_eq!(BoostMode::HighBoost.effect_id(row), HIGH_BOOST);

        let glide_main = booster_plays(31, Vec2::Y, BoostMode::Glide, true, 0.3, 1.0, row);
        assert_eq!(glide_main[0].id, GLIDE_MAIN);
        assert!(
            (glide_main[0].scale - 1.0).abs() < 1e-6,
            "f131 cone geometry must not shrink with low stick"
        );
        assert!((glide_main[0].intensity - 0.3).abs() < 1e-6);
        let glide_foot = booster_plays(21, Vec2::Y, BoostMode::Glide, true, 0.3, 1.0, row);
        assert_eq!(glide_foot[0].id, GLIDE_FOOT);
        assert!((glide_foot[0].scale - 1.0).abs() < 1e-6);
        assert!((glide_foot[0].intensity - 0.3).abs() < 1e-6);
    }

    #[test]
    fn wall_jump_uses_137() {
        // 0x828932a0 mode 4 -> 0x82893ec0 +0x778 = 0x89 = 137; AcMove_wallJump 0x82824560.
        let row = &find(PARAM_MAPSFXPARAM_BIN, 0)
            .expect("mapsfxparam row 0")
            .data;
        let plays = booster_plays(31, Vec2::Y, BoostMode::WallJump, true, 1.0, 0.7, row);
        assert_eq!(plays[0].id, 137);
        assert!((plays[0].scale - 0.7).abs() < 1e-6);
    }

    #[test]
    fn kick_uses_119() {
        // 0x828932a0 mode 3 -> 0x82893ec0 +0x776 = 0x77 = 119; AcMove_boostChargeKick
        // 0x82823740.
        let row = &find(PARAM_MAPSFXPARAM_BIN, 0)
            .expect("mapsfxparam row 0")
            .data;
        let plays = booster_plays(31, Vec2::Y, BoostMode::Kick, true, 1.0, 0.7, row);
        assert_eq!(plays[0].id, 119);
        assert!((plays[0].scale - 0.7).abs() < 1e-6);
    }

    #[test]
    fn qb_flash_selector_matches_360() {
        // 0x82891ce8 compares f1 with 1.0 (0x82000FC4) and selects
        // +0x10 ac_qb_large (305), +0xE ac_qb_shortage (304), +0xC ac_qb_normal (303).
        let row = &find(PARAM_MAPSFXPARAM_BIN, 0)
            .expect("mapsfxparam row 0")
            .data;
        assert_eq!((qb_sfx_id(1.0, row), 1.0), (303, 1.0));
        assert_eq!((qb_sfx_id(0.75, row), 0.75), (304, 0.75));
        assert_eq!((qb_sfx_id(1.5, row), 1.5), (305, 1.5));
    }

    #[test]
    fn qb_sfx_id_matches_360_dispatcher_and_tae_bursts() {
        let row = &find(PARAM_MAPSFXPARAM_BIN, 0)
            .expect("mapsfxparam row 0")
            .data;
        assert_eq!(
            qb_sfx_id(QB_SHORTAGE_SCALE, row),
            304,
            "scale < 1.0 -> ac_qb_shortage"
        );
        assert_eq!(qb_sfx_id(1.0, row), 303, "scale == 1.0 -> ac_qb_normal");
        assert_eq!(
            qb_sfx_id(QB_LARGE_SCALE, row),
            305,
            "scale > 1.0 -> ac_qb_large"
        );

        // HighBoostState TAE 0xC1D..0xC22 (private/xenia/fx_polish2.jsonl).
        assert!(qb_tae_ffx(0x0C1D).is_empty());
        assert!(qb_tae_ffx(0x0C1E).is_empty());
        assert_eq!(qb_tae_ffx(0x0C1F), &[(766, 1.5)]);
        assert_eq!(qb_tae_ffx(0x0C20), &[(766, 1.5)]);
        assert_eq!(qb_tae_ffx(0x0C21), &[(121, 1.5), (766, 1.5)]);
        assert_eq!(qb_tae_ffx(0x0C22), &[(121, 1.5), (766, 1.5)]);
    }

    #[test]
    fn ground_and_water_sfx_rows_resolve_from_disc_params() {
        assert_eq!(
            ground_sfx_id(GROUND_ROW_WALK, GroundSurface::Concrete),
            1404
        );
        assert_eq!(
            ground_sfx_id(GROUND_ROW_LAND, GroundSurface::Concrete),
            1405
        );
        assert_eq!(
            ground_sfx_id(GROUND_ROW_SLIDE, GroundSurface::Concrete),
            1406
        );
        assert_eq!(ground_sfx_id(GROUND_ROW_WALK, GroundSurface::Sand), 1407);
        assert_eq!(ground_sfx_id(GROUND_ROW_LAND, GroundSurface::Sand), 1408);
        assert_eq!(ground_sfx_id(GROUND_ROW_SLIDE, GroundSurface::Sand), 1409);
        assert_eq!(ground_sfx_id(GROUND_ROW_KICK, GroundSurface::Concrete), 116);
        // Default falls back to concrete on rows 1-3 where `default == 0`.
        assert_eq!(ground_sfx_id(GROUND_ROW_WALK, GroundSurface::Default), 1404);

        let env = &find(PARAM_ENVSFXPARAM_BIN, 0)
            .expect("envsfxparam row 0")
            .data;
        assert_eq!(env.water_splash_sfx_id, 1419);
        assert_eq!(env.water_fly_out_sfx_id, 1419);
        assert_eq!(env.water_spray_sfx_id, 1420);
    }

    #[test]
    fn particle_material_cache_reuses_identical_handles() {
        let mut cache = HashMap::new();
        let mut materials = Assets::<StandardMaterial>::default();
        let mut images = Assets::<Image>::default();
        let img_a = images.add(Image::default());
        let img_b = images.add(Image::default());

        let h1 = cached_material(
            &mut cache,
            Some(img_a.clone()),
            Blend::Add,
            Vec4::ONE,
            &mut materials,
        );
        let h2 = cached_material(
            &mut cache,
            Some(img_a.clone()),
            Blend::Add,
            Vec4::ONE,
            &mut materials,
        );
        assert_eq!(
            h1.id(),
            h2.id(),
            "identical (texture, blend, color) must share one material"
        );
        assert_eq!(materials.len(), 1);

        // Different blend mode -> distinct material.
        let h3 = cached_material(
            &mut cache,
            Some(img_a.clone()),
            Blend::Alpha,
            Vec4::ONE,
            &mut materials,
        );
        assert_ne!(h1.id(), h3.id());
        assert_eq!(materials.len(), 2);

        // Different texture -> distinct material.
        let h4 = cached_material(
            &mut cache,
            Some(img_b),
            Blend::Add,
            Vec4::ONE,
            &mut materials,
        );
        assert_ne!(h1.id(), h4.id());
        assert_eq!(materials.len(), 3);
    }

    #[test]
    fn hdr_color_cache_does_not_collide_at_one() {
        let mut cache = HashMap::new();
        let mut materials = Assets::<StandardMaterial>::default();
        let mut images = Assets::<Image>::default();
        let img = images.add(Image::default());

        let one = cached_material(
            &mut cache,
            Some(img.clone()),
            Blend::Add,
            Vec4::new(1.0, 1.0, 1.0, 1.0),
            &mut materials,
        );
        let overbright = cached_material(
            &mut cache,
            Some(img.clone()),
            Blend::Add,
            Vec4::new(2.0, 1.0, 1.0, 1.0),
            &mut materials,
        );
        let translucent = cached_material(
            &mut cache,
            Some(img.clone()),
            Blend::Add,
            Vec4::new(1.0, 1.0, 1.0, 0.5),
            &mut materials,
        );
        assert_ne!(
            one.id(),
            overbright.id(),
            "a >1.0 HDR colour must not alias the 1.0 cache entry"
        );
        assert_ne!(
            one.id(),
            translucent.id(),
            "alpha is part of the material key"
        );
        assert_eq!(materials.len(), 3);
        let over = materials
            .get(&overbright)
            .expect("overbright material")
            .base_color
            .to_linear()
            .to_f32_array();
        assert!(
            over[0] > 1.0,
            "the cached HDR material must keep its overbright value, got {over:?}"
        );

        // Identical float bits still share one handle.
        let again = cached_material(
            &mut cache,
            Some(img),
            Blend::Add,
            Vec4::new(2.0, 1.0, 1.0, 1.0),
            &mut materials,
        );
        assert_eq!(overbright.id(), again.id());
        assert_eq!(materials.len(), 3);
    }

    #[test]
    fn additive_fx_layers_cross_bloom_threshold() {
        let threshold = crate::env::bloom_hdr_threshold(acvd_formats::env::Bloom::default());
        assert!(
            (threshold - 1.8).abs() < 1e-5,
            "m4000 bright-pass threshold is 0.9 * 2 = 1.8 HDR"
        );

        let layer = additive_hdr(Vec4::new(0.5, 0.5, 0.5, 1.0));
        assert!(
            layer.x < threshold,
            "one authored 0.5 additive layer stays below the bright-pass cutoff"
        );
        assert!(
            layer.x * 2.0 > threshold,
            "two overlapping 0.5 additive layers must exceed {threshold}, got {}",
            layer.x * 2.0
        );

        // The same gain reaches vertex batches and shared/dynamic materials.
        let vertex = vertex_color([0.5, 0.5, 0.5, 1.0], Blend::Add);
        assert!((vertex[0] - layer.x).abs() < 1e-6);
        let material = fx_color(Vec4::new(0.5, 0.5, 0.5, 1.0), Blend::Add)
            .to_linear()
            .to_f32_array();
        assert!((material[0] - layer.x).abs() < 1e-5);

        // Alpha-blended smoke/dust keeps its authored linear value and is never boosted.
        let smoke = vertex_color([0.5, 0.5, 0.5, 1.0], Blend::Alpha);
        assert!(
            (smoke[0] - 0.214_041_14).abs() < 1e-4,
            "alpha FX must stay at srgb_to_linear(0.5), got {}",
            smoke[0]
        );
        assert!(
            smoke[0] * 2.0 < threshold,
            "overlapping alpha smoke must not cross the additive bloom cutoff"
        );
        let smoke_color = fx_color(Vec4::new(0.5, 0.5, 0.5, 1.0), Blend::Alpha)
            .to_linear()
            .to_f32_array();
        assert!((smoke_color[0] - smoke[0]).abs() < 1e-5);
    }

    #[test]
    fn circle_and_sphere_emitters_read_disc_dust_effects() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            let eff = acvd_formats::ffx::read(&bytes).expect("parse ffx");
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect::<Vec<_>>()
        };
        fn find_any(
            list: &[std::sync::Arc<super::NodeDef>],
            f: &dyn Fn(&super::NodeDef) -> bool,
        ) -> bool {
            list.iter().any(|n| {
                f(n) || find_any(&n.children, f)
                    || matches!(&n.kind, super::Kind::Spawner { child, .. } if find_any(child, f))
            })
        }

        let walk = load(1404);
        assert!(
            find_any(&walk, &|n| {
                matches!(
                    &n.kind,
                    super::Kind::Cluster(c)
                        if matches!(&c.emitter.shape, super::EmitterShape::Circle { radius }
                            if (radius.at(0.0) - 2.0).abs() < 0.01)
                )
            }),
            "f0001404 walk dust must parse action 30 Circle emitter (radius 2.0 m)"
        );

        let kick = load(116);
        assert!(
            find_any(&kick, &|n| {
                matches!(
                    &n.kind,
                    super::Kind::Cluster(c)
                        if matches!(&c.emitter.shape, super::EmitterShape::Sphere { .. })
                )
            }),
            "f0000116 kick dust must parse action 31 Sphere emitter"
        );
    }

    #[test]
    fn effect_timing_matches_360_node_lifecycle() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            let eff = acvd_formats::ffx::read(&bytes).expect("parse ffx");
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect::<Vec<_>>()
        };

        // Helper that simulates a parsed FFX tree in a headless Bevy World for `secs` at 60 Hz,
        // returning `(still_alive, active_particle_count)` per root node.
        let run_for = |id: i32, secs: f32| -> (usize, usize) {
            let roots = load(id);
            let mut world = bevy::prelude::World::new();
            world.insert_resource(Assets::<bevy::prelude::Mesh>::default());
            world.insert_resource(Assets::<StandardMaterial>::default());
            world.insert_resource(Assets::<Image>::default());
            let mut lib = super::Library {
                disc: disc.clone(),
                effects: HashMap::new(),
                textures: HashMap::new(),
                models: HashMap::new(),
                shared_materials: HashMap::new(),
                packs: acvd_render::Packs::default(),
                quad: world
                    .resource_mut::<Assets<bevy::prelude::Mesh>>()
                    .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
                haze: world
                    .resource_mut::<Assets<bevy::prelude::Mesh>>()
                    .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
                dot: world.resource_mut::<Assets<Image>>().add(Image::default()),
                seed: 0x2545_f491,
            };
            let mut rng = super::Rng(0x1234_5679);
            let mut nodes: Vec<_> = roots
                .iter()
                .map(|d| {
                    super::NodeRt::new(
                        d.clone(),
                        &mut rng,
                        bevy::prelude::Quat::IDENTITY,
                        f32::INFINITY,
                    )
                })
                .collect();
            let owner = world.spawn_empty().id();
            let steps = (secs * 60.0).round() as u32;
            let dt = 1.0 / 60.0;
            for _ in 0..steps {
                let mut meshes = world
                    .remove_resource::<Assets<bevy::prelude::Mesh>>()
                    .unwrap();
                let mut materials = world.remove_resource::<Assets<StandardMaterial>>().unwrap();
                let mut images = world.remove_resource::<Assets<Image>>().unwrap();
                let mut commands = world.commands();
                let mut cx = super::Cx {
                    commands: &mut commands,
                    lib: &mut lib,
                    meshes: &mut meshes,
                    materials: &mut materials,
                    images: &mut images,
                    intensity: 1.0,
                    camera: bevy::prelude::Vec3::ZERO,
                    camera_rot: bevy::prelude::Quat::IDENTITY,
                    wind: bevy::prelude::Vec3::ZERO,
                    owner,
                    moves: Vec::new(),
                    haze: Vec::new(),
                    blur: Vec::new(),
                    blade: None,
                    drawn: 0,
                };
                nodes.retain_mut(|n| {
                    let live = n.step(bevy::math::Affine3A::IDENTITY, dt, false, &mut rng, &mut cx);
                    if !live {
                        n.clear(&mut cx);
                    }
                    live
                });
                world.flush();
                world.insert_resource(meshes);
                world.insert_resource(materials);
                world.insert_resource(images);
            }
            fn count_particles(n: &super::NodeRt) -> usize {
                n.particles.len() + n.children.iter().map(count_particles).sum::<usize>()
            }
            let particles = nodes.iter().map(count_particles).sum();
            (nodes.len(), particles)
        };

        // 1. f0000098 (idle exhaust puff): parent 2101 life=1.0s stops child 2023 smoke;
        //    emits during [0.083s..1.0s] and finishes completely by 2.5s.
        let (alive_mid, parts_mid) = run_for(98, 0.5);
        assert!(
            alive_mid > 0 && parts_mid > 0,
            "f0000098 should emit smoke at 0.5s"
        );
        let (alive_end, parts_end) = run_for(98, 2.5);
        assert_eq!(
            (alive_end, parts_end),
            (0, 0),
            "f0000098 idle exhaust puff must stop when parent 2101 (1.0s) expires"
        );

        // 2. f0001404 (walk step dust): parent 2101 life=0.0833s stops child 2023 dust;
        //    finishes completely by 2.0s instead of leaking forever.
        let (walk_mid, walk_parts) = run_for(1404, 0.2);
        assert!(
            walk_mid > 0 && walk_parts > 0,
            "f0001404 should have active dust at 0.2s"
        );
        let (walk_end, walk_parts_end) = run_for(1404, 2.0);
        assert_eq!(
            (walk_end, walk_parts_end),
            (0, 0),
            "f0001404 walk dust must finish after parent 2101 (0.083s) + particle life"
        );

        // 3. f0001405 (landing dust): parent 2101 life=0.1667s stops child 2023 dust;
        //    finishes completely by 2.0s.
        let (land_end, land_parts_end) = run_for(1405, 2.0);
        assert_eq!(
            (land_end, land_parts_end),
            (0, 0),
            "f0001405 landing dust must finish after parent 2101 (0.167s) + particle life"
        );

        // 4. f0000116 (wall-kick dust): finite emit_for on infinite-life 2023 must despawn.
        let (kick_end, kick_parts_end) = run_for(116, 4.0);
        assert_eq!(
            (kick_end, kick_parts_end),
            (0, 0),
            "f0000116 wall-kick dust must finish instead of leaking"
        );

        // 5. f0000300 (main booster): Node(2034) smoke cluster has emit_for=0.5s, life=2.0s
        //    (`0x83190c50`), so by 2.5s only the infinite booster flame/heat-haze nodes remain
        //    and no action-71 smoke cluster is still alive.
        let roots_300 = load(300);
        assert!(
            roots_300.iter().any(
                |n| matches!(&n.kind, super::Kind::Cluster(c) if (c.emit_for - 0.5).abs() < 0.01)
            ),
            "f0000300 should contain Node(2034) smoke cluster with emit_for=0.5s"
        );
        let (b_alive, _) = run_for(300, 2.5);
        assert_eq!(
            b_alive, 2,
            "f0000300 at 2.5s should keep only its 2 infinite booster nodes (flame + haze), not the 0.5s smoke puff or 0.33s flash"
        );
    }

    #[test]
    fn glide_ribbon_reads_f0000134_action_40() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f0000134.ffx", super::EFFECTS))
            .expect("f0000134 ffx entry");
        let eff = acvd_formats::ffx::read(&bytes).expect("parse f0000134");
        let roots: Vec<_> = eff
            .states
            .first()
            .into_iter()
            .flat_map(|s| &s.actions)
            .flat_map(|a| super::nodes(&a.params))
            .collect();
        fn find_ribbon<'a>(ns: &'a [std::sync::Arc<super::NodeDef>]) -> Option<&'a super::Look> {
            for n in ns {
                if let Some(l @ super::Look::Ribbon { .. }) = &n.look {
                    return Some(l);
                }
                if let Some(l) = find_ribbon(&n.children) {
                    return Some(l);
                }
            }
            None
        }
        let Some(super::Look::Ribbon {
            texture,
            blend,
            width,
            interval,
            life,
            segments,
            fade,
            color,
        }) = find_ribbon(&roots)
        else {
            panic!("f0000134 must parse an action-40 ribbon node");
        };
        assert_eq!(*texture, 1847, "s1847 cloud texture");
        assert_eq!(*blend, super::Blend::Add);
        assert!((width.at(0.0) - 0.06).abs() < 1e-4, "0.06 m wide");
        assert!((interval - 1.0 / 60.0).abs() < 1e-5, "one tick sample");
        assert!((life - 1.0).abs() < 1e-5, "1 s trail life");
        assert_eq!(*segments, 16);
        assert!(
            (*fade - 0.5).abs() < 1e-5,
            "0.5 s segment alpha fade (slot 15)"
        );
        let c = color.at(0.0);
        assert!(
            (c.x - 1.0).abs() < 1e-3 && (c.w - 0.235).abs() < 1e-3,
            "white alpha 0.235, got {c:?}"
        );
    }

    #[test]
    fn ribbon_batch_fades_and_sizes_each_sample_by_its_age() {
        // Width 0 m at age 0 -> 1 m at age 1 s; constant white.
        let width = Curve {
            keys: vec![(0.0, 0.0), (1.0, 1.0)],
            step: false,
            cyclic: false,
        };
        let color = ColorCurve {
            keys: vec![(0.0, Vec4::new(1.0, 1.0, 1.0, 0.8))],
            step: false,
            cyclic: false,
        };
        // History at ages 1.0, 0.5 and 0.0 s behind the head (t = 1.0), straight along -Z.
        let pts = [
            (0.0, Vec3::new(0.0, 0.0, 0.0)),
            (0.5, Vec3::new(0.0, 0.0, -1.0)),
            (1.0, Vec3::new(0.0, 0.0, -2.0)),
        ];
        let b = ribbon_batch(
            &pts,
            Vec3::ZERO,
            1.0,
            1.0,
            0.5,
            2,
            &width,
            &color,
            1.0,
            Vec3::new(0.0, 10.0, 0.0),
            Blend::Add,
        );
        assert_eq!(
            b.pos.len(),
            12,
            "3 samples x 2 crossed planes x 2 side vertices"
        );
        assert_eq!(b.uv.len(), 12);
        let width_at = |i: usize| {
            (Vec3::from_array(b.pos[i * 4]) - Vec3::from_array(b.pos[i * 4 + 1])).length()
        };
        // Width from the per-sample age, not the node's current age (which would be 0 m).
        assert!((width_at(0) - 1.0).abs() < 1e-4, "age 1.0 s -> 1 m");
        assert!((width_at(1) - 0.5).abs() < 1e-4, "age 0.5 s -> 0.5 m");
        assert!((width_at(2) - 0.0).abs() < 1e-4, "age 0 s -> 0 m");
        // Alpha `1 - age / 0.5 s`, clamped: the two older samples are fully faded.
        assert!((b.color[0][3] - 0.0).abs() < 1e-4);
        assert!((b.color[4][3] - 0.0).abs() < 1e-4);
        assert!((b.color[8][3] - 0.8).abs() < 1e-4);
        // UV: U across the width, V advances with age (0 newest -> 1 oldest).
        assert_eq!(b.uv[0], [0.0, 1.0]);
        assert_eq!(b.uv[1], [1.0, 1.0]);
        assert_eq!(b.uv[8], [0.0, 0.0]);
        assert_eq!(b.uv[9], [1.0, 0.0]);
    }

    #[test]
    fn two_tangent_ribbon_emits_crossed_quads() {
        let width = Curve::constant(0.06);
        let color = ColorCurve {
            keys: vec![(0.0, Vec4::new(1.0, 1.0, 1.0, 1.0))],
            step: false,
            cyclic: false,
        };
        let pts = [
            (0.0, Vec3::ZERO),
            (0.5, Vec3::new(0.0, 0.0, -1.0)),
            (1.0, Vec3::new(0.0, 0.0, -2.0)),
        ];
        let b = ribbon_batch(
            &pts,
            Vec3::ZERO,
            1.0,
            1.0,
            0.5,
            2,
            &width,
            &color,
            1.0,
            Vec3::new(0.0, 10.0, -1.0),
            Blend::Add,
        );
        assert_eq!(b.pos.len(), 12);
        assert_eq!(b.index.len(), 24, "2 spans x 2 planes x 2 triangles");

        let tangent = Vec3::new(0.0, 0.0, -1.0);
        for i in 0..3 {
            let a = Vec3::from_array(b.pos[i * 4 + 1]) - Vec3::from_array(b.pos[i * 4]);
            let c = Vec3::from_array(b.pos[i * 4 + 3]) - Vec3::from_array(b.pos[i * 4 + 2]);
            assert!(
                (a.length() - 0.06).abs() < 1e-5,
                "plane A keeps the authored 0.06 m width"
            );
            assert!(
                (c.length() - 0.06).abs() < 1e-5,
                "plane B keeps the authored 0.06 m width"
            );
            assert!(a.dot(c).abs() < 1e-5, "the two planes are perpendicular");
            assert!(a.dot(tangent).abs() < 1e-5, "plane A is tangent to the trail");
            assert!(c.dot(tangent).abs() < 1e-5, "plane B is tangent to the trail");
            assert!(
                a.normalize().cross(c.normalize()).length() > 0.9,
                "the width axes are genuinely crossed, not parallel"
            );
        }
        // Both planes are indexed; neither is a leftover duplicate strip.
        assert!(b.index.iter().any(|&i| i % 4 < 2));
        assert!(b.index.iter().any(|&i| i % 4 >= 2));
    }

    #[test]
    fn radial_blur_action_107_emits_and_decays() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f0000766.ffx", super::EFFECTS))
            .expect("f0000766 ffx entry");
        let eff = acvd_formats::ffx::read(&bytes).expect("parse f0000766");
        let roots: Vec<_> = super::nodes(&eff.params1)
            .into_iter()
            .chain(
                eff.states
                    .first()
                    .into_iter()
                    .flat_map(|s| &s.actions)
                    .flat_map(|a| super::nodes(&a.params)),
            )
            .collect();
        fn find_radial<'a>(ns: &'a [std::sync::Arc<super::NodeDef>]) -> Option<&'a super::Look> {
            for n in ns {
                if let Some(l @ super::Look::RadialBlur { .. }) = &n.look {
                    return Some(l);
                }
                if let Some(l) = find_radial(&n.children) {
                    return Some(l);
                }
            }
            None
        }
        let Some(super::Look::RadialBlur {
            radius,
            strength,
            color,
            ..
        }) = find_radial(&roots)
        else {
            panic!("f0000766 must parse an action-107 radial blur node");
        };
        assert!((radius[0].at(0.0) - 30.0).abs() < 1e-4);
        assert!((radius[1].at(0.0) - 30.0).abs() < 1e-4);
        assert!((radius[0].at(0.083) - 60.0).abs() < 1e-3);
        assert!((radius[1].at(0.083) - 60.0).abs() < 1e-3);
        assert!((strength.at(0.0) - 1.0).abs() < 1e-4);
        assert!((strength.at(0.017) - 0.2).abs() < 1e-4);
        assert!((strength.at(0.083) - 0.0).abs() < 1e-4);
        assert!((color.at(0.0).w).abs() < 1e-4, "alpha ramps in from 0");
        assert!((color.at(0.017).w - 1.0).abs() < 1e-4);
        assert!((color.at(0.083).w).abs() < 1e-4, "alpha ramps out");

        // Step the parsed effect in a headless World: the first tick emits the marker with the
        // authored radius, and the 0.083 s node despawns it.
        let mut world = bevy::prelude::World::new();
        world.insert_resource(Assets::<bevy::prelude::Mesh>::default());
        world.insert_resource(Assets::<StandardMaterial>::default());
        world.insert_resource(Assets::<Image>::default());
        let mut lib = super::Library {
            disc: disc.clone(),
            effects: HashMap::new(),
            textures: HashMap::new(),
            models: HashMap::new(),
            shared_materials: HashMap::new(),
            packs: acvd_render::Packs::default(),
            quad: world
                .resource_mut::<Assets<bevy::prelude::Mesh>>()
                .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
            haze: world
                .resource_mut::<Assets<bevy::prelude::Mesh>>()
                .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
            dot: world.resource_mut::<Assets<Image>>().add(Image::default()),
            seed: 0x2545_f491,
        };
        let mut rng = super::Rng(0x1234_5679);
        let mut nodes: Vec<_> = roots
            .iter()
            .map(|d| {
                super::NodeRt::new(
                    d.clone(),
                    &mut rng,
                    bevy::prelude::Quat::IDENTITY,
                    f32::INFINITY,
                )
            })
            .collect();
        let owner = world.spawn_empty().id();
        let mut seen_radius = 0.0_f32;
        let mut first_markers = 0;
        let mut last_markers = 0;
        for tick in 0..8 {
            let mut meshes = world
                .remove_resource::<Assets<bevy::prelude::Mesh>>()
                .unwrap();
            let mut materials = world.remove_resource::<Assets<StandardMaterial>>().unwrap();
            let mut images = world.remove_resource::<Assets<Image>>().unwrap();
            let mut commands = world.commands();
            {
                let mut cx = super::Cx {
                    commands: &mut commands,
                    lib: &mut lib,
                    meshes: &mut meshes,
                    materials: &mut materials,
                    images: &mut images,
                    intensity: 1.0,
                    camera: bevy::prelude::Vec3::ZERO,
                    camera_rot: bevy::prelude::Quat::IDENTITY,
                    wind: bevy::prelude::Vec3::ZERO,
                    owner,
                    moves: Vec::new(),
                    haze: Vec::new(),
                    blur: Vec::new(),
                    blade: None,
                    drawn: 0,
                };
                nodes.retain_mut(|n| {
                    let live =
                        n.step(bevy::math::Affine3A::IDENTITY, 1.0 / 60.0, false, &mut rng, &mut cx);
                    if !live {
                        n.clear(&mut cx);
                    }
                    live
                });
                for (_, b) in &cx.blur {
                    seen_radius = seen_radius.max(b.radius_x);
                }
            }
            world.flush();
            let markers = world.query::<&RadialBlurFx>().iter(&world).count();
            if tick == 0 {
                first_markers = markers;
            }
            last_markers = markers;
            world.insert_resource(meshes);
            world.insert_resource(materials);
            world.insert_resource(images);
        }
        assert_eq!(first_markers, 1, "action 107 emits one shockwave marker");
        assert!(
            seen_radius >= 30.0,
            "the marker carries the authored 30 m radius, got {seen_radius}"
        );
        assert_eq!(
            last_markers, 0,
            "the 0.083 s action-107 node must despawn its marker"
        );
    }

    #[test]
    fn action_113_axial_spin_uses_the_authored_rate() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            let eff = acvd_formats::ffx::read(&bytes).expect("parse ffx");
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect::<Vec<_>>()
        };
        fn find_spin(ns: &[std::sync::Arc<super::NodeDef>]) -> Option<&super::Motion> {
            for n in ns {
                if n.motion.spin_keys[2].0.at(0.2).abs() > 1.0 {
                    return Some(&n.motion);
                }
                if let Some(m) = find_spin(&n.children) {
                    return Some(m);
                }
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    if let Some(m) = find_spin(child) {
                        return Some(m);
                    }
                }
            }
            None
        }

        // f0000303 (ac_qb_normal) ramps 0 -> 104.72 rad/s between 0.133 s and 0.2 s.
        let flash = load(303);
        let m = find_spin(&flash).expect("f0000303 action-113 spin motion");
        assert!(
            (m.spin_keys[2].0.at(0.2) - 104.72).abs() < 1e-3,
            "axial spin rate {0}",
            m.spin_keys[2].0.at(0.2)
        );
        assert!(
            (m.spin_keys[2].0.at(0.0)).abs() < 1e-4,
            "the spin key starts at zero"
        );
        assert!((m.spin_keys[2].1.0 - 1.0).abs() < 1e-4);
        assert!(
            m.spin[2].0.at(0.2).abs() < 1e-4,
            "action 34 spin must stay untouched by action 113"
        );

        // f0000119 (kick) carries the same 104.72 rad/s axial rate.
        let kick = load(119);
        let m = find_spin(&kick).expect("f0000119 action-113 spin motion");
        assert!((m.spin_keys[2].0.at(0.0) - 104.72).abs() < 1e-3);
    }

    /// Every action-113 param slot consumed by the 360 handler, checked against the real boost
    /// effects. `0x8312c1e8` reads slots 0..11 and 13; slot 12 (+0x30) has no accessor.
    /// `0x83122c70` builds the base mover from slots 0..5 and `0x83169fa0` the spin state from
    /// slots 6..11/13; `0x8316a128` ticks it.
    #[test]
    fn action_113_movement_reads_every_authored_slot() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        let read = |id: i32| {
            let eff = load(id);
            let mut out = Vec::new();
            fn walk<'a>(pl: &'a super::ParamList, out: &mut Vec<&'a super::ParamList>) {
                for p in &pl.params {
                    if let super::Value::Node(aid, sub) = &p.value {
                        if p.kind == 38 && *aid == 113 {
                            out.push(sub);
                        }
                        walk(sub, out);
                    }
                }
            }
            walk(&eff.params1, &mut out);
            for a in eff.states.first().into_iter().flat_map(|s| &s.actions) {
                walk(&a.params, &mut out);
            }
            let l = *out.first().unwrap_or_else(|| panic!("f{id:07} action 113"));
            (super::Motion::read(Some((113, l))), super::int(l, 12))
        };

        // f0000119 kick: slots 0/2/10/13 authored, 1/3/4/5 zero.
        let (m, slot12) = read(119);
        assert_eq!(m.speed, (1.0, 3.0), "f0000119 [0] speed range");
        assert_eq!(m.accel.at(0.2), 0.0, "f0000119 [1] acceleration");
        assert_eq!(m.accel_scale, (1.0, 1.0), "f0000119 [2] scale");
        assert_eq!(m.accel_alt.at(0.0), 0.0, "f0000119 [3] type-A curve");
        assert_eq!(m.path, 0, "f0000119 [4] path");
        assert_eq!(m.accel_class, 0.0, "f0000119 [5] class");
        assert_eq!(m.spin_keys[0].0.at(0.2), 0.0, "f0000119 [6]");
        assert_eq!(m.spin_keys[1].0.at(0.2), 0.0, "f0000119 [8]");
        assert_eq!(m.spin_keys[2].1, (1.0, 1.0), "f0000119 [11] range");
        assert_eq!(slot12, 0, "f0000119 [12]");
        assert!(!m.spin_parent, "f0000119 [13] = 1 selects the node-side branch");
        assert!((m.spin_keys[2].0.at(0.0) - 104.72).abs() < 1e-3);

        // f0000137 (wall jump) keeps slot0=1..3 and slot2=1 and spins at 104.72.
        let (m, slot12) = read(137);
        assert_eq!(m.speed, (1.0, 3.0));
        assert_eq!(m.accel_scale, (1.0, 1.0));
        assert!(!m.spin_parent);
        assert_eq!(slot12, 0);
        assert!((m.spin_keys[2].0.at(0.0) - 104.72).abs() < 1e-3);

        // f0000303 ramps the Z rate 0 -> 104.72 over 0.133 s; 304/305 use 94.25.
        let (m, _) = read(303);
        assert_eq!(m.spin_keys[2].0.at(0.0), 0.0);
        assert!((m.spin_keys[2].0.at(0.2) - 104.72).abs() < 1e-3);
        assert!(!m.spin_parent);
        let (m, _) = read(304);
        assert!((m.spin_keys[2].0.at(0.2) - 94.25).abs() < 1e-3);
        let (m, _) = read(305);
        assert!((m.spin_keys[2].0.at(0.2) - 94.25).abs() < 1e-3);

        // f0001406 authors only slot12 = 2 / slot13 = 0: no motion, no spin.
        let (m, slot12) = read(1406);
        assert_eq!(m.speed, (0.0, 0.0));
        assert_eq!(m.spin_keys[2].0.at(0.2), 0.0);
        assert_eq!(slot12, 2);
        assert!(m.spin_parent);

        // f0004108 authors a non-zero [3] type-A curve and X/Z spin pairs, slot12 = 2.
        let (m, slot12) = read(4108);
        assert_eq!(m.speed, (7.6, 8.4));
        assert_eq!(m.accel_alt.at(0.0), -5.0);
        assert_eq!(m.accel_alt.at(0.25), 15.0);
        assert_eq!(m.class(), super::MotionClass::Alt);
        assert!((m.spin_keys[0].0.at(0.0) + 0.21).abs() < 1e-3);
        assert!((m.spin_keys[2].0.at(0.0) - 0.21).abs() < 1e-3);
        assert_eq!(slot12, 2);
        assert!(!m.spin_parent);
    }

    /// `0x8316a128` rewrites the node orientation at +0x10 only; `[13]` bit 0 chooses the
    /// `0x8316a418` (node-side) vs `0x8316a44c` (parent-side) quaternion product.
    #[test]
    fn action_113_spin_parent_flag_switches_composition_order() {
        use bevy::math::Affine3A;
        use bevy::prelude::Quat;
        let base = Affine3A::from_rotation_translation(
            Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
            Vec3::new(1.0, 2.0, 3.0),
        );
        let spin = Quat::from_rotation_z(0.5);
        let node = super::spin_pose(base, spin, 2.0, false);
        let parent = super::spin_pose(base, spin, 2.0, true);
        let (_, base_rot, _) = base.to_scale_rotation_translation();
        let (_, node_rot, node_pos) = node.to_scale_rotation_translation();
        let (_, parent_rot, parent_pos) = parent.to_scale_rotation_translation();
        assert!(node_rot.abs_diff_eq(base_rot * spin, 1e-5));
        assert!(parent_rot.abs_diff_eq(spin * base_rot, 1e-5));
        assert!(!node_rot.abs_diff_eq(parent_rot, 1e-4));
        assert!(node_pos.abs_diff_eq(parent_pos, 1e-5));
        assert!(node_pos.abs_diff_eq(
            Vec3::new(1.0, 2.0, 3.0) + base_rot * (Vec3::Z * 2.0),
            1e-5
        ));
    }

    #[test]
    fn action_1_movement_reads_every_authored_slot() {
        // 0x8312bb70 reads action-1 params at 0x00/0x04/0x08/0x0c/0x10/0x14/0x18 and never
        // 0x1c; 0x83122c70 selects 0x8316ad00 (normal), 0x8316ac38 ([3] non-zero at t=0) or
        // 0x8316c180 (path/[6]); 0x8316bd20 integrates [1] with the [2] value at member +4.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        let read = |id: i32, pick: &dyn Fn(&super::Motion) -> bool| {
            let eff = load(id);
            let mut lists = Vec::new();
            fn collect<'a>(pl: &'a super::ParamList, id: i32, out: &mut Vec<&'a super::ParamList>) {
                for p in &pl.params {
                    if let super::Value::Node(k, sub) = &p.value {
                        if p.kind != 37 && *k == id {
                            out.push(sub);
                        }
                        collect(sub, id, out);
                    }
                }
            }
            collect(&eff.params1, 1, &mut lists);
            for a in eff.states.first().into_iter().flat_map(|s| &s.actions) {
                collect(&a.params, 1, &mut lists);
            }
            lists
                .into_iter()
                .map(|l| super::Motion::read(Some((1, l))))
                .find(|m| pick(m))
                .unwrap_or_default()
        };

        // The four boost effects named by the audit: [2] is the only non-zero ignored slot.
        for id in [119, 131, 300, 766] {
            let m = read(id, &|_| true);
            assert_eq!(m.speed, (0.0, 0.0), "f{id:07} [0]");
            assert_eq!(m.accel.at(0.0), 0.0, "f{id:07} [1]");
            assert_eq!(m.accel_scale, (1.0, 1.0), "f{id:07} [2]");
            assert_eq!(m.accel_alt.at(0.0), 0.0, "f{id:07} [3]");
            assert_eq!(m.path, 0, "f{id:07} [4]");
            assert!(!m.local_space, "f{id:07} [5]");
            assert_eq!(m.accel_class, 0.0, "f{id:07} [6]");
            assert_eq!(m.class(), super::MotionClass::Linear);
        }

        // f0000304 carries speed 20 and [4] = -1, clamped to no path element.
        let m = read(304, &|_| true);
        assert_eq!(m.speed, (20.0, 20.0));
        assert_eq!(m.path, 0, "0x8312bc84 clamps [4] with max(v, 0)");
        assert!(!m.local_space);
        // f0000121 sets [5] = 2 (not the == 1 that takes 0x8316bfcc's matrix branch).
        assert!(!read(121, &|_| true).local_space);
        // f0004024 is one of the rare [5] = 1 nodes.
        assert!(read(4024, &|m| m.local_space).local_space);
        // f0000010 has [1] = 0 and [3] = 100, so 0x83122d94 picks the type-A class.
        let alt = read(10, &|m| m.accel_alt.at(0.0) != 0.0);
        assert_eq!(alt.accel.at(0.0), 0.0);
        assert_eq!(alt.accel_alt.at(0.0), 100.0);
        assert_eq!(alt.speed, (55.0, 55.0));
        assert_eq!(alt.class(), super::MotionClass::Alt);
        // f0000037 sets [6] = 1, which selects 0x8316c180's path class.
        let path = read(37, &|m| m.accel_class != 0.0);
        assert_eq!(path.accel_class, 1.0);
        assert_eq!(path.class(), super::MotionClass::Path);

        // 0x8316bd9c multiplies the [1] curve by [2] and dt; doubling the scale doubles the
        // speed loss. f0000037's other action 1 carries speed 150 and [1] = -73.5.
        let decel = read(37, &|m| m.accel.at(0.0).abs() > 1.0);
        assert_eq!(decel.speed, (150.0, 150.0));
        assert_eq!(decel.path, 0, "0x8312bc84 clamps [4] = -1");
        let mut a = (decel.speed.0, 0.0);
        let mut b = a;
        super::advance_motion(&decel, 1.0, &mut a.0, &mut a.1, 0.0, 0.1);
        super::advance_motion(&decel, 2.0, &mut b.0, &mut b.1, 0.0, 0.1);
        assert!((a.0 - 142.65).abs() < 1e-3, "scale 1 speed {}", a.0);
        assert!((b.0 - 135.3).abs() < 1e-3, "scale 2 speed {}", b.0);
        assert!(b.1 < a.1, "the doubled deceleration must advance less");

        // f0000304's zero [1] keeps its authored 20 m/s displacement.
        let roll = read(304, &|_| true);
        let mut s = (roll.speed.0, 0.0);
        super::advance_motion(&roll, 1.0, &mut s.0, &mut s.1, 0.0, 1.0 / 60.0);
        assert!((s.1 - 20.0 / 60.0).abs() < 1e-6, "travel {}", s.1);
    }

    #[test]
    fn action_28_cone_reads_every_authored_slot() {
        // 0x831501b0 registers action id 0x1c (28) -> 0x8314fdc0
        // (FXClusterEmitter_Cone) and factory 0x83150150; vtable 0x82172a78 +8 is the evaluator
        // 0x831501c8. The def reader reads params 1/2/3 as tracks (def+0x18/+0x20/+0x28), slot 6
        // through the +0x28 getter into def+0x30, and caches 4/5/8/9/7 on the action; its first
        // getter is index 1 (0x8314fde8 `lwz r3, 4(r11)`), so slot 0 is never evaluated.
        // 0x831501c8 passes slot 6 as r7 to 0x83148828, whose assertion string is
        // "invalid emission type." (0x82172834).
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        fn roots(eff: &acvd_formats::ffx::Effect) -> Vec<std::sync::Arc<super::NodeDef>> {
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect()
        }
        fn collect<'a>(
            ns: &'a [std::sync::Arc<super::NodeDef>],
            out: &mut Vec<&'a super::ClusterDef>,
        ) {
            for n in ns {
                if let super::Kind::Cluster(c) = &n.kind {
                    out.push(c);
                }
                collect(&n.children, out);
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    collect(child, out);
                }
            }
        }
        // Action 28 is the only emitter that carries the bank-5 spawner Arg.
        let cones = |id: i32| {
            let eff = load(id);
            let ns = roots(&eff);
            let mut out = Vec::new();
            collect(&ns, &mut out);
            out.into_iter()
                .cloned()
                .filter(|c| c.emitter.spawner == (5, 0))
                .collect::<Vec<_>>()
        };
        let size_x = |c: &super::ClusterDef| match &c.emitter.size[0] {
            super::Spread::Curve(curve, _) => curve.at(0.0),
            super::Spread::Range(a, _) => *a,
        };

        let f119 = cones(119);
        assert_eq!(f119.len(), 1, "f0000119 action 28");
        let e = &f119[0].emitter;
        assert_eq!(e.spawner, (5, 0), "slot 0 Arg(5,0)");
        assert!((e.angle - 0.5).abs() < 1e-6, "slot 1 apex 0.5°");
        assert_eq!(e.lean, 0.0, "slot 2");
        assert_eq!(e.emission, super::EmissionBasis::Emitter, "slot 6 = 0");
        assert_eq!(e.serialized, 1, "slot 7 = 1");
        assert!((size_x(&f119[0]) - 1.1).abs() < 1e-5, "slot 4 = 1.1");

        let f131 = cones(131);
        assert_eq!(f131.len(), 3, "f0000131 action 28 count");
        let mut angles = f131.iter().map(|c| c.emitter.angle).collect::<Vec<_>>();
        angles.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(angles, vec![0.5, 80.0, 80.0], "slot 1");
        assert!(f131.iter().all(|c| c.emitter.serialized == 1), "slot 7");

        let f300 = cones(300);
        assert_eq!(f300.len(), 2, "f0000300 action 28 count");
        assert!(f300.iter().all(|c| c.emitter.serialized == 0), "slot 7 = 0");
        let mut sizes = f300.iter().map(size_x).collect::<Vec<_>>();
        sizes.sort_by(|a, b| a.total_cmp(b));
        assert!((sizes[0] - 0.65).abs() < 1e-5, "slot 4 curve start");
        assert!((sizes[1] - 1.1).abs() < 1e-5, "slot 4");

        let f766 = cones(766);
        assert_eq!(f766.len(), 4, "f0000766 action 28 count");
        let mut flags = f766.iter().map(|c| c.emitter.serialized).collect::<Vec<_>>();
        flags.sort_unstable();
        assert_eq!(flags, vec![0, 1, 1, 1], "slot 7");
    }

    #[test]
    fn action_28_cone_lean_and_emission_basis_follow_360_math() {
        // 0x831501c8 samples def+0x20 (slot 2) and converts it at 0x831502c8..0x83150304 into
        // the offset/spread passed to the direction generator 0x83148368. Slot 6 reaches the
        // basis builder 0x83148828, which rotates by the ±90° global frames 0x83b687f0 /
        // 0x83b68830 (set up by 0x836e0ca8 / 0x836e0e80) or returns the raw basis.
        let mut a = super::Rng(0x9abc_def0);
        let mut b = super::Rng(0x9abc_def0);
        for _ in 0..32 {
            assert_eq!(a.cone_biased(80.0, 0.0), b.cone(80.0), "lean 0 keeps the sampler");
        }
        let mut rng = super::Rng(9);
        let axis = bevy::prelude::Quat::from_rotation_x(80f32.to_radians())
            * bevy::prelude::Vec3::Z;
        let d = rng.cone_biased(80.0, 1.0);
        assert!(d.distance(axis) < 1e-5, "lean 1 collapses to the tilted axis");
        let d = rng.cone_biased(80.0, -1.0);
        assert!(d.distance(bevy::prelude::Vec3::Z) < 1e-5, "lean -1 collapses to +Z");
        let d = rng.cone_biased(80.0, 0.5);
        assert!(
            d.angle_between(axis) <= 20f32.to_radians() + 1e-4,
            "lean 0.5 keeps spread within the reduced apex"
        );
        assert_eq!(super::EmissionBasis::from_int(0), super::EmissionBasis::Emitter);
        assert_eq!(super::EmissionBasis::from_int(1), super::EmissionBasis::RotateX90);
        assert_eq!(super::EmissionBasis::from_int(2), super::EmissionBasis::RotateX270);
        assert_eq!(super::EmissionBasis::from_int(3), super::EmissionBasis::Raw);
        assert_eq!(
            super::EmissionBasis::from_int(4),
            super::EmissionBasis::Emitter,
            "the 360 asserts above 3; clamp to the default"
        );
        let z = bevy::prelude::Vec3::Z;
        let r90 = bevy::prelude::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2) * z;
        assert!(super::EmissionBasis::RotateX90.apply(z).distance(r90) < 1e-6);
    }

    #[test]
    fn action_4_spawner_reads_every_authored_slot() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let roots = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            let eff = acvd_formats::ffx::read(&bytes).expect("parse ffx");
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect::<Vec<_>>()
        };
        fn collect(
            list: &[std::sync::Arc<super::NodeDef>],
            out: &mut Vec<(u32, f32, Option<super::SpawnScatter>)>,
        ) {
            for n in list {
                if let super::Kind::Spawner {
                    count,
                    angle,
                    scatter,
                    child,
                    ..
                } = &n.kind
                {
                    out.push((*count, *angle, *scatter));
                    collect(child, out);
                }
                collect(&n.children, out);
            }
        }
        let spawners = |id: i32| {
            let mut out = Vec::new();
            collect(&roots(id), &mut out);
            out
        };

        // 0x83123748: slot [0] Arg(5,0) is never indexed, [1] is the degrees cone, [2] the
        // atan2 bias, [3] the spawn count, [4] the orientation mode, [5]/[6] are never read.
        let f119 = spawners(119);
        assert_eq!(f119.len(), 2, "f0000119 has two action-4 2020 nodes");
        for (count, angle, scatter) in &f119 {
            let s = scatter.expect("f0000119 action 4");
            assert_eq!(s.spawner, (5, 0), "slot 0 is the null bank-5 Arg");
            assert_eq!(*count, 1, "slot 3 = 1");
            assert_eq!(s.count, 1, "action-4 count is the Spawner count");
            assert!((angle - 0.5).abs() < 1e-6, "slot 1 = 0.5 deg");
            assert_eq!(s.yaw, 0.0, "slot 2 = 0");
            assert_eq!(s.mode, 0, "slot 4 = 0");
            assert_eq!(s.tail.0, 0, "slot 5 = 0");
        }
        let mut tails = f119
            .iter()
            .map(|(_, _, s)| s.unwrap().tail.1)
            .collect::<Vec<_>>();
        tails.sort_unstable();
        assert_eq!(tails, vec![0, 1], "slot 6 authored 0/1, never indexed");

        let f300 = spawners(120);
        assert_eq!(f300.len(), 2, "f0000120 action-4 2020/2024");
        assert!(f300
            .iter()
            .all(|(c, a, s)| *c == 1 && (a - 0.5).abs() < 1e-6 && s.unwrap().mode == 0));

        let f304 = spawners(304);
        assert!(
            f304.iter()
                .all(|(_, a, s)| (a - 22.5).abs() < 1e-6 && s.unwrap().count == 1),
            "f0000304 slot 1 = 22.5 deg"
        );

        // f0000009's 2024 authors slot 3 = 10 while node [7] is 1: the action-4 loop count is
        // the real copy count. Its nested 2020 keeps 45/75 degree cones.
        let f9 = spawners(9);
        let mut counts = f9.iter().map(|(c, _, _)| *c).collect::<Vec<_>>();
        counts.sort_unstable();
        assert_eq!(counts, vec![1, 10], "f0000009 action-4 counts");
        let mut angles = f9.iter().map(|(_, a, _)| *a).collect::<Vec<_>>();
        angles.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(angles, vec![45.0, 75.0], "f0000009 action-4 angles");
        assert!(f9
            .iter()
            .any(|(c, a, s)| *c == 10 && *a == 45.0 && s.unwrap().count == 10));

        // f0000010 mode 1 with the authored -0.25 yaw bias; f0004037 mode 3 (identity).
        let f10 = spawners(10);
        assert!(f10.iter().any(|(c, a, s)| {
            let s = s.unwrap();
            *c == 1 && *a == 75.0 && s.yaw == 0.0 && s.mode == 0
        }));
        assert!(f10.iter().any(|(c, a, s)| {
            let s = s.unwrap();
            *c == 1 && *a == 75.0 && (s.yaw + 0.25).abs() < 1e-6 && s.mode == 1
        }));
        let f4037 = spawners(4037);
        assert!(f4037
            .iter()
            .any(|(c, a, s)| *c == 1 && *a == 7.5 && s.unwrap().mode == 3));

        // f0000131/f0000766 have action-28 cones but no action-4 spawner: the fallback path.
        assert!(spawners(131).iter().all(|(_, _, s)| s.is_none()));
        assert!(spawners(766).iter().all(|(_, _, s)| s.is_none()));
    }

    #[test]
    fn action_4_spawn_count_and_orientation_reach_terminal_state() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f0000009.ffx", super::EFFECTS))
            .expect("f0000009 ffx entry");
        let eff = acvd_formats::ffx::read(&bytes).expect("parse f0000009");
        let roots: Vec<_> = eff
            .states
            .first()
            .into_iter()
            .flat_map(|s| &s.actions)
            .flat_map(|a| super::nodes(&a.params))
            .collect();
        fn find_spawner<'a>(
            list: &'a [std::sync::Arc<super::NodeDef>],
            want: u32,
        ) -> Option<&'a std::sync::Arc<super::NodeDef>> {
            for n in list {
                if matches!(&n.kind, super::Kind::Spawner { scatter: Some(s), .. } if s.count == want)
                {
                    return Some(n);
                }
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    if let Some(found) = find_spawner(child, want) {
                        return Some(found);
                    }
                }
                if let Some(found) = find_spawner(&n.children, want) {
                    return Some(found);
                }
            }
            None
        }
        let def = find_spawner(&roots, 10)
            .expect("f0000009 2024 action-4 count 10")
            .clone();
        let child_count = match &def.kind {
            super::Kind::Spawner { child, .. } => child.len(),
            _ => 0,
        };
        assert!(child_count > 0);

        let mut world = bevy::prelude::World::new();
        world.insert_resource(Assets::<bevy::prelude::Mesh>::default());
        world.insert_resource(Assets::<StandardMaterial>::default());
        world.insert_resource(Assets::<Image>::default());
        let mut lib = super::Library {
            disc: disc.clone(),
            effects: HashMap::new(),
            textures: HashMap::new(),
            models: HashMap::new(),
            shared_materials: HashMap::new(),
            packs: acvd_render::Packs::default(),
            quad: world
                .resource_mut::<Assets<bevy::prelude::Mesh>>()
                .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
            haze: world
                .resource_mut::<Assets<bevy::prelude::Mesh>>()
                .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
            dot: world.resource_mut::<Assets<Image>>().add(Image::default()),
            seed: 0x2545_f491,
        };
        let mut meshes = world
            .remove_resource::<Assets<bevy::prelude::Mesh>>()
            .unwrap();
        let mut materials = world.remove_resource::<Assets<StandardMaterial>>().unwrap();
        let mut images = world.remove_resource::<Assets<Image>>().unwrap();
        let owner = world.spawn_empty().id();
        let mut commands = world.commands();
        let mut cx = super::Cx {
            commands: &mut commands,
            lib: &mut lib,
            meshes: &mut meshes,
            materials: &mut materials,
            images: &mut images,
            intensity: 1.0,
            camera: bevy::prelude::Vec3::ZERO,
            camera_rot: bevy::prelude::Quat::IDENTITY,
            wind: bevy::prelude::Vec3::ZERO,
            owner,
            moves: Vec::new(),
            haze: Vec::new(),
            blur: Vec::new(),
            blade: None,
            drawn: 0,
        };
        let mut rng = super::Rng(0x1234_5679);
        let mut rt = super::NodeRt::new(def, &mut rng, bevy::prelude::Quat::IDENTITY, f32::INFINITY);
        // f0000009 2024 emits immediately (delay 0); one tick spawns slot [3] copies.
        for _ in 0..1 {
            assert!(rt.step(
                bevy::math::Affine3A::IDENTITY,
                1.0 / 60.0,
                false,
                &mut rng,
                &mut cx
            ));
        }
        assert_eq!(
            rt.children.len(),
            10,
            "0x83123844 loop spawns action-4 slot-3 copies of the surviving 2020 child"
        );

        // 0x83123988..0x831239ac: yaw 0 -> tilt in [-pi/4, 0] * angle degrees; mode 1/2
        // compose the fixed +-pi/4 X rotations built at 0x83123b84/0x83123cf4.
        let s = super::SpawnScatter {
            spawner: (5, 0),
            yaw: 0.0,
            count: 1,
            mode: 0,
            tail: (0, 0),
        };
        let mut a = super::Rng(0x51ed);
        let mut b = super::Rng(0x51ed);
        let base = a.spawn_turn(80.0, s);
        let m1 = b.spawn_turn(
            80.0,
            super::SpawnScatter {
                mode: 1,
                ..s
            },
        );
        assert!(
            m1.dot(base * bevy::prelude::Quat::from_rotation_x(PI / 4.0)).abs() > 1.0 - 1e-5,
            "mode 1 composes the +45 degree X matrix"
        );
        let mut b = super::Rng(0x51ed);
        let m2 = b.spawn_turn(
            80.0,
            super::SpawnScatter {
                mode: 2,
                ..s
            },
        );
        assert!(
            m2.dot(base * bevy::prelude::Quat::from_rotation_x(-PI / 4.0)).abs() > 1.0 - 1e-5,
            "mode 2 composes the -45 degree X matrix"
        );
        let mut rng = super::Rng(7);
        let mut max = 0.0f32;
        for _ in 0..64 {
            let dir = rng.spawn_turn(80.0, s) * bevy::prelude::Vec3::Z;
            max = max.max(dir.angle_between(bevy::prelude::Vec3::Z));
        }
        assert!(
            max <= 80.0 * (PI / 180.0) * (PI / 4.0) + 1e-4 && max > 1e-3,
            "slot-1 degrees scale the atan2 tilt, got {max}"
        );
        let ident = rng.spawn_turn(
            80.0,
            super::SpawnScatter {
                mode: 3,
                ..s
            },
        );
        assert!(ident.angle_between(bevy::prelude::Quat::IDENTITY) < 1e-6);
    }

    #[test]
    fn action_55_cluster_motion_reads_every_authored_slot() {
        // 0x83147ed0 registers FXClusterMovement_Acceleration as type 0x37; 0x83147910
        // reads its five serialized params into three curves (+0x18/+0x20/+0x28), an int
        // (+0x30) and a float (+0x34). Vtable 0x82172710 +0xc = 0x83147dc8 samples +0x18
        // at the node age and +0x20/+0x28 per particle, forwards +0x30 to the scene
        // resolver (0x8316d114) and passes +0x34 as f3 to 0x8316cd20, which multiplies the
        // 0x83b687d4 scene vector by it at 0x8316ceec. So: [0] gravity keys, [1] speed
        // change per second, [2] per-particle gravity range, [3] zero scene-resolver int,
        // [4] scene wind scale.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        let motion = |id: i32, pick: &dyn Fn(&super::ClusterMotion) -> bool| {
            let eff = load(id);
            let mut lists = Vec::new();
            fn collect<'a>(pl: &'a super::ParamList, out: &mut Vec<&'a super::ParamList>) {
                for p in &pl.params {
                    if let super::Value::Node(k, sub) = &p.value {
                        if p.kind == 38 && *k == 55 {
                            out.push(sub);
                        }
                        collect(sub, out);
                    }
                }
            }
            collect(&eff.params1, &mut lists);
            for a in eff.states.first().into_iter().flat_map(|s| &s.actions) {
                collect(&a.params, &mut lists);
            }
            lists
                .into_iter()
                .map(|l| super::gravity(Some((55, l))))
                .find(|m| pick(m))
                .expect("action 55 params")
        };

        // f0000119 normal kick: every slot is zero/neutral.
        let idle = motion(119, &|_| true);
        assert_eq!(idle.gravity.at(0.0), 0.0, "[0]");
        assert_eq!(idle.drag.at(0.0), 0.0, "[1]");
        assert_eq!(idle.gravity_range, (1.0, 1.0), "[2]");
        assert_eq!(idle.wind_scale, 0.0, "[4]");

        // f0000300 smoke: [0] -3 -> -2 and the rare non-zero [4] = 0.2.
        let smoke = motion(300, &|m| m.wind_scale != 0.0);
        assert!((smoke.gravity.at(0.0) + 3.0).abs() < 1e-4, "[0] at 0");
        assert!((smoke.gravity.at(0.4) + 2.0).abs() < 1e-4, "[0] at 0.4");
        assert_eq!(smoke.drag.at(0.4), 0.0, "[1]");
        assert!((smoke.wind_scale - 0.2).abs() < 1e-5, "[4]");

        // f0000766 parent burst: [0] -5 -> -3.5 over 0.417 s.
        let burst = motion(766, &|m| m.gravity.at(0.0) < -1.0);
        assert!((burst.gravity.at(0.0) + 5.0).abs() < 1e-4, "[0] at 0");
        assert!((burst.gravity.at(0.5) + 3.5).abs() < 1e-4, "[0] at 0.5");

        // f0001406 ground dust: [0] 0 -> 50 over 0.25 s.
        let dust = motion(1406, &|m| m.gravity.at(0.25) > 10.0);
        assert!((dust.gravity.at(0.25) - 50.0).abs() < 1e-3, "[0] at 0.25");

        // f0004104: non-default [2] range (0.7..1.3) and [4] = 1.
        let range = motion(4104, &|m| m.gravity_range != (1.0, 1.0));
        assert!((range.gravity_range.0 - 0.7).abs() < 1e-5, "[2] min");
        assert!((range.gravity_range.1 - 1.3).abs() < 1e-5, "[2] max");
        assert_eq!(range.wind_scale, 1.0, "[4]");

        // f0001404 walk dust: [1] reaches -5 by 0.083 s.
        let walk = motion(1404, &|m| m.drag.at(0.083) < -1.0);
        assert!((walk.drag.at(0.083) + 5.0).abs() < 0.05, "[1] at 0.083");

        // f0001218 sparks: [0] 0 -> 30 and [1] 0 -> -5 at 0.2 s.
        let spark = motion(1218, &|m| m.gravity.at(0.2) > 10.0);
        assert!((spark.gravity.at(0.2) - 30.0).abs() < 1e-3, "[0] at 0.2");
        assert!((spark.drag.at(0.2) + 5.0).abs() < 1e-3, "[1] at 0.2");

        // 0x8316cd20: [4] scales the scene vector and adds it, then [0]/[1] integrate.
        let dt = 1.0 / 60.0;
        let mut p = super::Particle {
            pos: Vec3::ZERO,
            vel: Vec3::ZERO,
            dir: bevy::prelude::Quat::IDENTITY,
            age: -dt,
            life: 1.0,
            size: Vec3::ONE,
            tint: Vec4::ONE,
            angle: 0.0,
            spin: 0.0,
            frame: 0.0,
            streak: 0.0,
            gravity: 1.0,
            world: true,
        };
        super::step_particle(&mut p, &smoke, dt, Vec3::NEG_Y, Vec3::X * 10.0);
        assert!(
            (p.vel.y - 3.0 * dt).abs() < 1e-4,
            "[0] gravity {}",
            p.vel.y
        );
        assert!(
            (p.vel.x - 2.0 * dt).abs() < 1e-4,
            "[4] wind scale {}",
            p.vel.x
        );

        let mut q = super::Particle {
            age: 0.2 - dt,
            vel: Vec3::NEG_Y * 100.0,
            ..p
        };
        super::step_particle(&mut q, &spark, dt, Vec3::NEG_Y, Vec3::ZERO);
        let want = 100.0 + (30.0 - 5.0) * dt;
        assert!(
            (-q.vel.y - want).abs() < 2e-3,
            "[1] drag: speed {} want {}",
            -q.vel.y,
            want
        );

        // [2] is the multiplier handed to each spawned particle.
        let mut rng = super::Rng(0x51f5_1a5d);
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for _ in 0..32 {
            let g = rng.range(range.gravity_range);
            lo = lo.min(g);
            hi = hi.max(g);
        }
        assert!(
            lo >= 0.7 - 1e-6 && hi <= 1.3 + 1e-6 && hi - lo > 0.1,
            "[2] range must be sampled per particle: {lo}..{hi}"
        );
    }

    #[test]
    fn action_71_cluster_billboard_reads_every_authored_slot() {
        // 0x83197178 registers action 71 -> factory 0x83196770 -> def reader 0x835b1548.
        // The reader's first param getter is slot 3 (0x835b15f4), so slot 0 is never
        // evaluated; the remaining slots sit at 4*slot and are stored into the appearance
        // (+0x2c texture, +0x18/+0x1c/+0x20 life, +0x28, +0x2c, +0x30, +0x34, +0x38,
        // +0x3c, +0x90 columns, +0x94 frames, +0xfc/+0x100/+0x104 track ages and
        // +0x108/+0x10c/+0x110/+0x114). The update 0x831969e0 reads those fields and calls
        // the render 0x835b2940 at 0x83196d90; 0x835b25a4 selects the +0xe8 technique from
        // slots 2/29/30 and 0x835b2b34 switches on slot 4 (orientationType 1..5).
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        fn roots(eff: &acvd_formats::ffx::Effect) -> Vec<std::sync::Arc<super::NodeDef>> {
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect()
        }
        fn find<'a>(
            ns: &'a [std::sync::Arc<super::NodeDef>],
            texture: i32,
        ) -> Option<&'a super::ParticleLook> {
            for n in ns {
                if let super::Kind::Cluster(c) = &n.kind {
                    if matches!(
                        &c.look.shape,
                        super::Shape::Quad {
                            texture: Some(t),
                            ..
                        } if *t == texture
                    ) {
                        return Some(&c.look);
                    }
                }
                if let Some(l) = find(&n.children, texture) {
                    return Some(l);
                }
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    if let Some(l) = find(child, texture) {
                        return Some(l);
                    }
                }
            }
            None
        }
        let cluster = |id: i32, texture: i32| {
            let eff = load(id);
            let ns = roots(&eff);
            find(&ns, texture)
                .cloned()
                .unwrap_or_else(|| panic!("f{id:07} must parse an action-71 cluster {texture}"))
        };
        let blend_of = |l: &super::ParticleLook| match l.shape {
            super::Shape::Quad { blend, .. } => blend,
            super::Shape::Model(_) => super::Blend::Add,
        };

        // f0000119 booster glow: texture 1037, additive [5]=4, life 2/15 s, 1->1.5->1 m.
        let f119 = cluster(119, 1037);
        assert_eq!(blend_of(&f119), super::Blend::Add, "slot 5 = 4 additive");
        assert!((f119.life.0 - 2.0 / 15.0).abs() < 1e-5, "slot 3");
        assert!((f119.size[0].at(0.067) - 1.5).abs() < 1e-3, "slot 10");
        assert!((f119.size[1].at(0.067) - 1.5).abs() < 1e-3, "slot 11");
        assert_eq!(f119.rotation, (0.0, 0.0), "slot 16 Z roll");
        assert_eq!(f119.spin_range, (1.0, 1.0), "slot 22");
        assert_eq!((f119.frames.cols, f119.frames.total), (1, 1));
        assert_eq!(f119.start_frame, (0.0, 0.0), "slot 8");
        let c = f119.cluster.as_ref().expect("action-71 extras");
        assert_eq!(c.spawner, (5, 0), "slot 0 Arg(5,0) is parsed but 0x835b1548 never reads it");
        assert_eq!(c.second_texture, 0, "slot 2");
        assert_eq!(c.orientation, 1, "slot 4 camera-facing");
        assert_eq!(c.roll_x, (0.0, 0.0), "slot 14");
        assert_eq!(c.roll_y, (0.0, 0.0), "slot 15");
        assert!(c.spin_x.0.at(0.0).abs() < 1e-6, "slot 17");
        assert_eq!(c.spin_x.1, (1.0, 1.0), "slot 18");
        assert!(c.spin_y.0.at(0.0).abs() < 1e-6, "slot 19");
        assert_eq!(c.spin_y.1, (1.0, 1.0), "slot 20");
        assert_eq!(c.track, 1, "slot 23");
        assert_eq!(c.track_ages, [-1, 0, -1], "slots 24/25/26");
        assert_eq!(c.track_time, 0, "slot 27");
        assert_eq!(c.flag28, 0, "slot 28");
        assert_eq!((c.flag29, c.technique), (1, 8), "slots 29/30 -> 0xe8");
        assert_eq!(c.fade_threshold, -1.0, "slot 30");
        assert_eq!(c.flag31, 0, "slot 31");
        assert_eq!(c.field32, 0.0, "slot 32");
        assert_eq!(c.zero, [0, 0], "slots 33/34");
        assert_eq!(c.scale35, 0.0, "slot 35");
        assert!((c.tail_tick + 1.0 / 60.0).abs() < 1e-6, "slot 36");
        assert_eq!(c.tail, [0, 0, 1, 1, 0], "slots 37/38/39/42/43");
        assert!((c.tail_40.at(0.0) - 1.0).abs() < 1e-6, "slot 40");
        assert!(c.tail_41.at(0.0).abs() < 1e-6, "slot 41");

        // f0000131 smoke: texture 1203, alpha [5]=2, life 3 s, 7.5/5 m at 1/3 s,
        // slot 16 (0, 2pi) roll, slot 21 (0, 0) spin keys, slot 22 (-1, 1) range.
        let f131 = cluster(131, 1203);
        assert_eq!(blend_of(&f131), super::Blend::Alpha, "slot 5 = 2 alpha");
        assert!((f131.life.0 - 3.0).abs() < 1e-6, "slot 3");
        assert!((f131.size[0].at(0.333) - 7.5).abs() < 1e-3, "slot 10");
        assert!((f131.size[1].at(0.333) - 5.0).abs() < 1e-3, "slot 11");
        assert!((f131.rotation.1 - 6.28).abs() < 1e-3, "slot 16");
        assert!(f131.spin.at(0.333).abs() < 1e-6, "slot 21");
        assert_eq!(f131.spin_range, (-1.0, 1.0), "slot 22");
        let c = f131.cluster.as_ref().expect("action-71 extras");
        assert_eq!(c.track, 0, "slot 23");
        assert_eq!(c.track_ages, [15, 15, -1], "slots 24/25/26");
        assert_eq!(c.track_time, 0, "slot 27");
        assert_eq!(c.flag28, 1, "slot 28");
        assert_eq!(c.technique, 8, "slot 29 = 1, slot 30 = 0.4");
        assert!((c.fade_threshold - 0.4).abs() < 1e-6, "slot 30");

        // f0000300 smoke (the load-bundle entry the game opens) keeps the 15/15 track ages,
        // 1->2->1->0 m over its 1 s life, and selects technique 8 from slot 30 = 0.4.
        let f300 = cluster(300, 1203);
        assert!((f300.life.0 - 1.0).abs() < 1e-6, "slot 3");
        assert!((f300.size[0].at(0.333) - 2.0).abs() < 1e-3, "slot 10");
        let c = f300.cluster.as_ref().expect("action-71 extras");
        assert_eq!(c.track_ages, [15, 15, -1], "slots 24/25/26");
        assert_eq!(c.track_time, 0, "slot 27");
        assert_eq!(c.flag28, 1, "slot 28");
        assert_eq!(c.technique, 8, "slot 29 = 1, slot 30 = 0.4");
        assert!((c.fade_threshold - 0.4).abs() < 1e-6, "slot 30");

        // f0000766 high-boost shockwave: texture 1037 reaches 125 m at 1/6 s.
        let f766 = cluster(766, 1037);
        assert_eq!(blend_of(&f766), super::Blend::Add);
        assert!((f766.life.0 - 2.0 / 15.0).abs() < 1e-5, "slot 3");
        assert!((f766.size[0].at(0.167) - 125.0).abs() < 0.1, "slot 10");
        assert!((f766.size[1].at(0.167) - 125.0).abs() < 0.1, "slot 11");
        assert_eq!(f766.cluster.as_ref().unwrap().technique, 8);
    }

    #[test]
    fn action_61_model_reads_every_authored_slot() {
        // 0x82c70750 registers action 61 -> factory/reader 0x8311a928 through 0x8311c650.
        // The reader indexes the action param array at 4*slot: [0]->+0x20 model, [1]/[2]/[3]
        // ->+0x34/+0x3c/+0x44 scale curves, [4]/[5]/[6] clamp ranges via 0x83104390,
        // [7]->+0xcc uniform, [8]->+0x28 blend, [9]->+0xa0..+0xb8 colours,
        // [10]->+0x4c, [11]->+0x50, [12]->+0x54, [13]->+0x60, [14]->+0x58,
        // [15]->+0x78, [16]->+0x68 columns, [17]->+0x6c frames, [18]->+0x70,
        // [19]->+0xc0, [20]->+0xc4, [21]->+0x24 draw mode, [22]/[24]->+0x90,
        // [23]/[25]->+0x98, [26]->+0x30, [27]->+0x5c, [28]->+0x18,
        // [31]->+0x80, [32]->+0x88, [33]->+0x2c, [34]->+0xc8. The draw 0x82c707d8
        // switches on slot 21 at 0x82c70860 and evaluates scale at 0x82c7126c (multiplied by
        // the instance scale at 0x82c712b8), colour at 0x82c71378..0x82c71410, and the
        // slot-15/18 frame track at 0x82c715a4/0x82c715d0.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        fn roots(eff: &acvd_formats::ffx::Effect) -> Vec<std::sync::Arc<super::NodeDef>> {
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect()
        }
        fn find_models(ns: &[std::sync::Arc<super::NodeDef>], out: &mut Vec<super::Look>) {
            for n in ns {
                if let Some(l @ super::Look::Model { .. }) = &n.look {
                    out.push(l.clone());
                }
                find_models(&n.children, out);
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    find_models(child, out);
                }
            }
        }
        let models = |id: i32| {
            let eff = load(id);
            let mut out = Vec::new();
            find_models(&roots(&eff), &mut out);
            out
        };
        let model_of = |l: &super::Look| match l {
            super::Look::Model {
                model,
                blend,
                scale,
                scale_clamp,
                uniform,
                color,
                frames,
                frame_start,
                draw_mode,
                extra,
            } => (
                *model,
                *blend,
                scale.clone(),
                *scale_clamp,
                *uniform,
                color.clone(),
                frames.clone(),
                *frame_start,
                *draw_mode,
                extra.clone(),
            ),
            _ => panic!("expected action-61 model"),
        };

        // f0000119 booster: two s1020 plumes and two s1011 body scales. The s1011 with
        // [4]/[5] = 1.2 and [6] = 2.0 is the clamped body-track copy.
        let f119 = models(119);
        assert_eq!(f119.len(), 4, "f119 must parse four action-61 models");
        let (m, blend, scale, clamp, uniform, color, frames, start, mode, extra) = model_of(
            f119.iter()
                .find(|l| model_of(l).0 == 1011 && model_of(l).3 == [1.2, 1.2, 2.0])
                .expect("f119 s1011 clamped body model"),
        );
        assert_eq!(m, 1011);
        assert_eq!(blend, super::Blend::Add, "slot 8 = 4 additive");
        let x = scale[0].at(0.667);
        assert!((x - 2.0).abs() < 1e-5, "slot 1 authored X at 0.667");
        assert!(
            (super::clamp_scale(x, clamp[0]) - 1.2).abs() < 1e-5,
            "slots 4/0x83104390 clamp X to [1.0, 1.2]"
        );
        assert!(
            (super::clamp_scale(scale[0].at(1.0), clamp[0]) - 1.0).abs() < 1e-5,
            "clamp keeps X at or above 1.0"
        );
        assert!(
            (super::clamp_scale(scale[2].at(0.667), clamp[2]) - 2.0).abs() < 1e-5,
            "slot 6 clamps Z to 2.0"
        );
        assert!(uniform, "slot 7 = 1 uniform");
        assert_eq!(mode, 2, "slot 21 mode 2");
        assert_eq!((frames.cols, frames.total), (8, 8), "slots 16/17");
        assert_eq!(start, (0.0, 0.0), "slot 18 on this copy");
        let c = color.at(0.0);
        assert!(
            (c.x - 0.501_960_8).abs() < 1e-5 && (c.y - 0.705_882_4).abs() < 1e-5,
            "slot 9 colour keys"
        );
        assert_eq!(extra.second_model, 0, "slot 10");
        assert_eq!(extra.part, 0, "slot 11");
        assert_eq!(extra.part_flag, 1, "slot 12");
        assert_eq!(extra.part_span, (0.0, 0.0), "slot 13");
        assert!((extra.part_anim - 1.0).abs() < 1e-6, "slot 14");
        assert_eq!(extra.render_flag, -1, "slot 19");
        assert_eq!(extra.render_state, 0, "slot 20");
        assert!(extra.uv_curve.at(0.0).abs() < 1e-6, "slot 22");
        assert_eq!(extra.uv_range, (1.0, 1.0), "slot 24");
        assert!(extra.uv_curve2.at(0.0).abs() < 1e-6, "slot 23");
        assert_eq!(extra.uv_range2, (1.0, 1.0), "slot 25");
        assert_eq!(extra.flag26, 0, "slot 26");
        assert!(extra.tick27.abs() < 1e-6, "slot 27");
        assert!(extra.time28.abs() < 1e-6, "slot 28");
        assert!(extra.curve31.at(0.0).abs() < 1e-6, "slot 31");
        assert!(extra.curve32.at(0.0).abs() < 1e-6, "slot 32");
        assert_eq!(extra.flag33, 1, "slot 33");
        assert!(extra.float34.abs() < 1e-6, "slot 34");
        assert!((extra.tail_tick + 1.0 / 60.0).abs() < 1e-6, "slot 35");
        assert_eq!(
            extra.tail_ints,
            [0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "slots 29/30/36/37/38..42/45/49/51/54"
        );
        let tails: Vec<f32> = extra.tail_curves.iter().map(|c| c.at(0.0)).collect();
        assert_eq!(
            tails,
            [0.0, 5.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
            "slots 43/44/46..48/50/52/53"
        );

        // The other f119 s1020 plume carries the slot-18 (0,8) start-frame range.
        let (m, _, _, _, _, color, frames, start, _, _) = model_of(
            f119.iter()
                .find(|l| model_of(l).0 == 1020 && model_of(l).7 == (0.0, 8.0))
                .expect("f119 s1020 start-frame model"),
        );
        assert_eq!(m, 1020);
        assert_eq!((frames.cols, frames.total), (8, 8));
        assert_eq!(start, (0.0, 8.0), "slot 18 range");
        assert!((color.at(0.0).w - 1.0).abs() < 1e-6, "slot 9 alpha");

        // f0000300 state-0 action 14 -> node 2101 [4] action 61: s1020, curves end at
        // 0.25 s, slot 18 = (0,0), slot 20 = 0, tail tick -1/60.
        let f300 = models(300);
        assert_eq!(f300.len(), 1, "f300 must parse one action-61 model");
        let (m, blend, scale, clamp, uniform, color, frames, start, mode, extra) =
            model_of(&f300[0]);
        assert_eq!((m, blend, mode), (1020, super::Blend::Add, 2));
        assert_eq!(clamp, [1.0, 1.0, 1.0], "slots 4/5/6 = 1.0 unclamped");
        assert!(uniform && (frames.cols, frames.total) == (8, 8));
        assert_eq!(start, (0.0, 0.0), "slot 18");
        assert!((scale[2].at(0.25) - 6.0).abs() < 1e-4, "slot 3");
        assert!(color.at(0.25).w.abs() < 1e-5, "slot 9 alpha 0 at 0.25 s");
        assert_eq!(extra.render_state, 0, "slot 20");
        assert!((extra.tail_tick + 1.0 / 60.0).abs() < 1e-6, "slot 35");
        assert_eq!(extra.tail_ints[2..4], [1, 1], "slots 36/37");

        // f0000131 and f0000766 are billboard/model-cluster boost effects with no action 61.
        assert!(models(131).is_empty(), "f131 uses action 71, not 61");
        assert!(models(766).is_empty(), "f766 uses action 71, not 61");
    }

    #[test]
    fn action_59_particle_billboard_reads_every_authored_slot() {
        // 0x8319a51c registers action 59 -> ctor 0x83199b40 -> def reader 0x835b8840, which
        // indexes the param array at 4*slot; 0x835b91c0 stamps id 59 into the produced def.
        // The clone 0x8319a200 maps [0]->+0x20, [12]->+0x24, [6]->+0x28, [7]->+0x2c,
        // [15]->technique 4/5 (non-zero) vs 2/3 (zero) at 0x8319a320/0x8319a38c, and the
        // draw 0x835b9768 reads +0x28 as orientationType, +0x30/+0x38 as width/height scales
        // (0x835b9950/0x835b9970), +0xb4 bit 0 to copy width into height, +0x20 as texture
        // and +0x58/+0x5c as columns/frames.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        fn roots(eff: &acvd_formats::ffx::Effect) -> Vec<std::sync::Arc<super::NodeDef>> {
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect()
        }
        fn find<'a>(
            ns: &'a [std::sync::Arc<super::NodeDef>],
            pick: &dyn Fn(&super::Look) -> bool,
        ) -> Option<&'a super::Look> {
            for n in ns {
                if let Some(l @ super::Look::Billboard { .. }) = &n.look {
                    if pick(l) {
                        return Some(l);
                    }
                }
                if let Some(l) = find(&n.children, pick) {
                    return Some(l);
                }
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    if let Some(l) = find(child, pick) {
                        return Some(l);
                    }
                }
            }
            None
        }
        let billboard = |id: i32, pick: &dyn Fn(&super::Look) -> bool| {
            let eff = load(id);
            let ns = roots(&eff);
            find(&ns, pick)
                .cloned()
                .unwrap_or_else(|| panic!("f{id:07} must parse an action-59 billboard"))
        };

        // f0000119 keeps its booster glow at texture 1037: 5 m at 0.083 s, then 4 m wide and
        // (uniform, [5]=1) 4 m high at 0.2 s. [15]=0 selects the alpha technique.
        let f119 = billboard(119, &|l| {
            matches!(l, super::Look::Billboard { texture: 1037, .. })
        });
        let super::Look::Billboard {
            texture,
            blend,
            width,
            height,
            width_scale,
            height_scale,
            uniform,
            orientation,
            draw_mode,
            frames,
            extra,
            ..
        } = &f119
        else {
            unreachable!()
        };
        assert_eq!(*texture, 1037);
        assert_eq!(*blend, super::Blend::Alpha, "slot 15 = 0 -> technique 2/3");
        assert!((width.at(0.083) - 5.0).abs() < 1e-3);
        assert!((height.at(0.083) - 5.0).abs() < 1e-3);
        assert_eq!((*width_scale, *height_scale), (1.0, 1.0));
        assert!(*uniform, "slot 5 = 1 copies width into height");
        assert_eq!(*orientation, 1, "slot 6 = camera-facing orientationType");
        assert_eq!(*draw_mode, 4, "slot 7");
        assert_eq!((frames.cols, frames.total), (1, 1));
        assert_eq!(extra.second_texture, 0, "slot 12");
        assert_eq!(
            (extra.material_arg0, extra.material_arg1),
            (-1, 0),
            "[13]/[14]"
        );
        assert_eq!(extra.uv_scale, (1.0, 1.0), "slot 23");
        assert_eq!(extra.fade, -1.0, "slot 24 takes the simple draw path");
        assert!((extra.tick + 1.0 / 60.0).abs() < 1e-6, "slot 28");
        assert_eq!(extra.flag31, 1, "slot 31");
        assert!((extra.curve32.at(0.0) - 1.0).abs() < 1e-6, "slot 32");
        assert_eq!(extra.flag34, 1, "slot 34");
        // Slot 20 is a kind-79 pair here; 0x835b8a5c rejects anything but kind 3 and
        // 0x835b8b5c substitutes the empty default, so the def has no authored frame range.
        assert_eq!(extra.frame_range, (0, 0), "slot 20 kind gate");

        // f0000300 authors [15]=1 -> additive technique 4/5.
        let f300 = billboard(300, &|l| {
            matches!(l, super::Look::Billboard { texture: 1037, .. })
        });
        let super::Look::Billboard { blend, .. } = &f300 else {
            unreachable!()
        };
        assert_eq!(*blend, super::Blend::Add);

        // f0000303 scales 4 m to 6 m and 14 m to 21 m: [3]/[4]=1.5, and [5]=1 discards
        // the authored 13 m height in favour of the scaled width (0x835b9954).
        let f303 = billboard(303, &|l| {
            matches!(l, super::Look::Billboard { texture: 1038, .. })
        });
        let super::Look::Billboard {
            width,
            height,
            width_scale,
            height_scale,
            uniform,
            ..
        } = &f303
        else {
            unreachable!()
        };
        assert_eq!((*width_scale, *height_scale), (1.5, 1.5));
        assert!((width.at(0.0) - 4.0).abs() < 1e-3);
        assert!((height.at(0.0) - 6.0).abs() < 1e-3);
        assert!(*uniform);
        let w = width.at(0.167) * width_scale;
        let h = if *uniform {
            w
        } else {
            height.at(0.167) * height_scale
        };
        assert!((w - 21.0).abs() < 1e-2, "scaled width {w}");
        assert!((h - 21.0).abs() < 1e-2, "uniform height {h}");

        // f0000121 carries three glows; texture 901 has [15]=0 (alpha) and [5]=0 (free
        // height), while 1038 has [15]=1 (additive).
        let f121 = load(121);
        let ns = roots(&f121);
        let alpha = find(&ns, &|l| {
            matches!(l, super::Look::Billboard { texture: 901, .. })
        })
        .expect("f0000121 texture 901 billboard");
        let add = find(&ns, &|l| {
            matches!(l, super::Look::Billboard { texture: 1038, .. })
        })
        .expect("f0000121 texture 1038 billboard");
        assert!(matches!(
            alpha,
            super::Look::Billboard {
                blend: super::Blend::Alpha,
                uniform: false,
                ..
            }
        ));
        assert!(matches!(
            add,
            super::Look::Billboard {
                blend: super::Blend::Add,
                uniform: true,
                ..
            }
        ));
    }

    #[test]
    fn action_43_distortion_reads_every_authored_slot() {
        // Registration `0x83199ab8` -> parser `0x831992d0` (slot 0 technique family at
        // `0x831994c4`, slot 1 source-track group at `0x8319960c`, slot 18 colour sampler at
        // `0x831995e0`) and builder `0x835b7330` (slots 0..21 at 4*slot). The draw
        // `0x83198900` switches the billboard orientation on slot 2 at `0x83198cb0` and
        // evaluates the slot-8/20 tracks at `0x83198b0c`/`0x83198f2c`.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        fn roots(eff: &acvd_formats::ffx::Effect) -> Vec<std::sync::Arc<super::NodeDef>> {
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect()
        }
        fn find_haze<'a>(ns: &'a [std::sync::Arc<super::NodeDef>]) -> Option<&'a super::Look> {
            for n in ns {
                if let Some(l @ super::Look::Haze { .. }) = &n.look {
                    return Some(l);
                }
                if let Some(l) = find_haze(&n.children) {
                    return Some(l);
                }
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    if let Some(l) = find_haze(child) {
                        return Some(l);
                    }
                }
            }
            None
        }
        let haze = |id: i32| {
            let eff = load(id);
            let ns = roots(&eff);
            find_haze(&ns)
                .cloned()
                .unwrap_or_else(|| panic!("f{id:07} must parse an action-43 haze"))
        };

        // f0000300 (ac_boost 300/301 family): Type1, 1.2 m, 1/1/1.6/0.5 shader constants.
        let f300 = haze(300);
        let super::Look::Haze {
            variant,
            track_mode,
            orientation,
            width,
            height,
            falloff,
            curve6,
            curve7,
            curve8,
            curve9,
            curve10,
            curve11,
            curve12,
            spin,
            texture,
            slot15,
            color,
            slot17,
            color_sampler,
            slot19,
            curve20,
            slot21,
            flag22,
            slot23,
        } = &f300
        else {
            unreachable!()
        };
        assert_eq!(*variant, 1, "slot 0 -> technique 0xd (Type1)");
        assert_eq!(*track_mode, 1, "slot 1 -> parser group 10/11/12");
        assert_eq!(*orientation, 1, "slot 2 -> camera-facing draw branch");
        assert!((width.at(0.0) - 1.2).abs() < 1e-3);
        assert!((height.at(0.0) - 1.2).abs() < 1e-3);
        assert!((falloff.at(0.0) - 1.2).abs() < 1e-3, "slot 5 pairs with slot 8");
        assert!((curve6.at(0.0) - 1.0).abs() < 1e-4);
        assert!((curve7.at(0.0) - 1.0).abs() < 1e-4);
        assert!(curve8.at(0.0).abs() < 1e-4, "slot 8 is authored zero here");
        assert!((curve9.at(0.0) - 1.6).abs() < 1e-4);
        assert!((curve10.at(0.0) - 0.5).abs() < 1e-4);
        assert!((curve11.at(0.0) - 1.0).abs() < 1e-4);
        assert!((curve12.at(0.0) - 0.5).abs() < 1e-4);
        assert!((spin.at(0.0) + 5.0).abs() < 1e-4);
        assert_eq!(*texture, 1206);
        assert_eq!(*slot15, 0, "slot 15");
        assert!((color.at(0.0) - Vec4::ONE).length() < 1e-6);
        assert_eq!(*slot17, 0);
        assert_eq!(color_sampler.at(0.0), 0.0, "slot 18 = 0 keeps Type1");
        assert_eq!(slot19.at(0.0), 0.0);
        assert!((curve20.at(0.0) - 1.0).abs() < 1e-6);
        assert_eq!(*slot21, 0.0);
        assert_eq!(*flag22, 1, "slot 22 is authored but has no class accessor");
        assert_eq!(slot23.at(0.0), 0.0);
        assert_eq!(
            super::haze_technique(*variant, color_sampler.at(0.0) != 0.0),
            0xd
        );

        // f0000121: slot 1 = 2 selects the parser's 18/19/20 source group; the slot-12
        // track decays 5 -> 0.5 -> 0.2 while slot 13 spins -3 -> -1.5 -> -0.5.
        let f121 = haze(121);
        let super::Look::Haze {
            variant,
            track_mode,
            width,
            falloff,
            curve6,
            curve7,
            curve9,
            curve12,
            spin,
            color_sampler,
            flag22,
            ..
        } = &f121
        else {
            unreachable!()
        };
        assert_eq!(*variant, 1);
        assert_eq!(*track_mode, 2, "slot 1 = 2 -> frame/UV group 18/19/20");
        assert!((width.at(0.0) - 1.0).abs() < 1e-3);
        assert!((falloff.at(0.0) - 1.0).abs() < 1e-3);
        assert!((curve6.at(0.167) - 25.0).abs() < 1e-3);
        assert!((curve7.at(0.167) - 15.0).abs() < 1e-3);
        assert!((curve9.at(0.0) - 50.0).abs() < 1e-3);
        assert!(curve9.at(0.25).abs() < 1e-3);
        assert!((curve12.at(0.167) - 0.5).abs() < 1e-3);
        assert!((curve12.at(0.333) - 0.2).abs() < 1e-3);
        assert!((spin.at(0.167) + 1.5).abs() < 1e-3);
        assert!((spin.at(0.333) + 0.5).abs() < 1e-3);
        assert_eq!(color_sampler.at(0.0), 0.0);
        assert_eq!(*flag22, 1);

        // f0000303/304/305: the same mode-2 group with the 1.0/1.0/1.0 width.
        let f303 = haze(303);
        let super::Look::Haze {
            track_mode,
            width,
            height,
            curve6,
            curve7,
            curve9,
            curve12,
            spin,
            ..
        } = &f303
        else {
            unreachable!()
        };
        assert_eq!(*track_mode, 2);
        assert!((width.at(0.0) - 1.0).abs() < 1e-3);
        assert!((height.at(0.0) - 1.0).abs() < 1e-3);
        assert!((curve6.at(0.333) - 25.0).abs() < 1e-3);
        assert!((curve7.at(0.333) - 15.0).abs() < 1e-3);
        assert!((curve9.at(0.167) - 2.0).abs() < 1e-3);
        assert!((curve12.at(0.333) - 0.5).abs() < 1e-3);
        assert!((spin.at(0.333) + 1.5).abs() < 1e-3);

        // f0000131: mode 1, 1.5 m, 7/5 shader constants (glide).
        let f131 = haze(131);
        let super::Look::Haze {
            track_mode,
            width,
            falloff,
            curve6,
            curve7,
            ..
        } = &f131
        else {
            unreachable!()
        };
        assert_eq!(*track_mode, 1);
        assert!((width.at(0.0) - 1.5).abs() < 1e-3);
        assert!((falloff.at(0.0) - 1.5).abs() < 1e-3);
        assert!((curve6.at(0.0) - 7.0).abs() < 1e-4);
        assert!((curve7.at(0.0) - 5.0).abs() < 1e-4);
    }

    #[test]
    fn action_43_technique_selector_matches_the_360_parser() {
        // `0x831992d0`: slot 0 compared to 1/2/3 at `0x831994c4` and the slot-18 flag
        // (`target+4`) at `0x831995e0` select `shader/ffx_shader.bnd` entries
        // Sfx_DistortionType0..5 (techniques 0xc..0x11). Shipped effects author only
        // slot 0 = 0/1 with slot 18 = 0, i.e. Type0/Type1.
        assert_eq!(super::haze_technique(1, false), 0xd); // Sfx_DistortionType1
        assert_eq!(super::haze_technique(1, true), 0x11); // Sfx_DistortionType5
        assert_eq!(super::haze_technique(2, false), 0xf); // Sfx_DistortionType3
        assert_eq!(super::haze_technique(3, false), 0xe); // Sfx_DistortionType2
        assert_eq!(super::haze_technique(0, false), 0xc); // Sfx_DistortionType0
        assert_eq!(super::haze_technique(0, true), 0x10); // Sfx_DistortionType4
    }

    #[test]
    fn action_87_container_and_transform_slot_motion_are_wired() {
        // 0x8311d4e8 maps action 0x57 to a 16-slot node list; 2020/2024 and 2031/2035 keep
        // action 1 beside action 35/36 in their two transform slots (f0000101, f0000111).
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            acvd_formats::ffx::read(&bytes).expect("parse ffx")
        };
        fn roots(eff: &acvd_formats::ffx::Effect) -> Vec<std::sync::Arc<super::NodeDef>> {
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect()
        }
        fn find(
            ns: &[std::sync::Arc<super::NodeDef>],
            f: &dyn Fn(&super::NodeDef) -> bool,
        ) -> Option<std::sync::Arc<super::NodeDef>> {
            for n in ns {
                if f(n) {
                    return Some(n.clone());
                }
                if let Some(r) = find(&n.children, f) {
                    return Some(r);
                }
                if let super::Kind::Spawner { child, .. } = &n.kind {
                    if let Some(r) = find(child, f) {
                        return Some(r);
                    }
                }
            }
            None
        }
        fn find_action_87(pl: &super::ParamList) -> Option<&super::ParamList> {
            for p in &pl.params {
                if let super::Value::Node(k, sub) = &p.value {
                    if p.kind != 37 && *k == 87 {
                        return Some(sub);
                    }
                    if let Some(r) = find_action_87(sub) {
                        return Some(r);
                    }
                }
            }
            None
        }

        let eff = load(10);
        let a87 = eff
            .states
            .first()
            .into_iter()
            .flat_map(|s| &s.actions)
            .find_map(|a| find_action_87(&a.params))
            .expect("f0000010 action 87");
        assert_eq!(
            a87.params.len(),
            16,
            "0x8311d4e8 reads 16 slots for action 0x57"
        );
        let rs = roots(&eff);
        let n2101 = find(&rs, &|n| n.children.len() >= 10)
            .expect("f0000010 action-87 list exposes the non-empty child nodes");
        assert!(
            find(&n2101.children, &|c| {
                c.motion.speed == (55.0, 55.0) && c.motion.accel_alt.at(0.0) == 100.0
            })
            .is_some(),
            "the action-1 node inside the action-87 container must be parsed"
        );

        // f0000097 node 2020 keeps action 1 in slot 10 and action 35 (offset y 2.6) in [11].
        let eff = load(97);
        let n2020 = find(&roots(&eff), &|n| n.xf.offset.y == 2.6).expect("f0000097 node 2020");
        assert_eq!(n2020.motion.speed, (0.0, 0.0));
        assert!(
            (n2020.xf.offset.y - 2.6).abs() < 1e-6,
            "slot 11 action 35 is the xf"
        );

        // f0000198 node 2031 keeps action 1 in [2] and action 36 (offset y 6) in [3].
        let eff = load(198);
        let n2031 = find(&roots(&eff), &|n| n.xf.offset.y == 6.0).expect("f0000198 node 2031");
        assert_eq!(n2031.motion.speed, (0.0, 0.0));
        assert!(
            (n2031.xf.offset.y - 6.0).abs() < 1e-6,
            "slot 3 action 36 is the xf"
        );
    }

    #[test]
    fn laser_blade_beam_and_ribbon_draw_from_a_live_hilt_tip_segment() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let Ok(disc) = acvd_formats::vfs::Disc::default_for(root) else {
            return;
        };
        let load = |id: i32| {
            let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f{id:07}.ffx", super::EFFECTS))
                .expect("ffx entry");
            let eff = acvd_formats::ffx::read(&bytes).expect("parse ffx");
            super::nodes(&eff.params1)
                .into_iter()
                .chain(
                    eff.states
                        .first()
                        .into_iter()
                        .flat_map(|s| &s.actions)
                        .flat_map(|a| super::nodes(&a.params)),
                )
                .collect::<Vec<_>>()
        };
        let run = |id: i32| -> usize {
            let roots = load(id);
            let mut world = bevy::prelude::World::new();
            world.insert_resource(Assets::<bevy::prelude::Mesh>::default());
            world.insert_resource(Assets::<StandardMaterial>::default());
            world.insert_resource(Assets::<Image>::default());
            let mut lib = super::Library {
                disc: disc.clone(),
                effects: HashMap::new(),
                textures: HashMap::new(),
                models: HashMap::new(),
                shared_materials: HashMap::new(),
                packs: acvd_render::Packs::default(),
                quad: world
                    .resource_mut::<Assets<bevy::prelude::Mesh>>()
                    .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
                haze: world
                    .resource_mut::<Assets<bevy::prelude::Mesh>>()
                    .add(bevy::prelude::Rectangle::new(1.0, 1.0)),
                dot: world.resource_mut::<Assets<Image>>().add(Image::default()),
                seed: 0x2545_f491,
            };
            let mut rng = super::Rng(0x1234_5679);
            let mut nodes: Vec<_> = roots
                .iter()
                .map(|d| {
                    super::NodeRt::new(
                        d.clone(),
                        &mut rng,
                        bevy::prelude::Quat::IDENTITY,
                        f32::INFINITY,
                    )
                })
                .collect();
            let owner = world.spawn_empty().id();
            let segment = super::BladeSegment {
                hilt: bevy::prelude::Vec3::ZERO,
                tip: bevy::prelude::Vec3::new(0.0, 0.0, -22.0),
            };
            let mut drawn = 0;
            for _ in 0..8 {
                let mut meshes = world
                    .remove_resource::<Assets<bevy::prelude::Mesh>>()
                    .unwrap();
                let mut materials = world.remove_resource::<Assets<StandardMaterial>>().unwrap();
                let mut images = world.remove_resource::<Assets<Image>>().unwrap();
                let mut commands = world.commands();
                let mut cx = super::Cx {
                    commands: &mut commands,
                    lib: &mut lib,
                    meshes: &mut meshes,
                    materials: &mut materials,
                    images: &mut images,
                    intensity: 1.0,
                    camera: bevy::prelude::Vec3::ZERO,
                    camera_rot: bevy::prelude::Quat::IDENTITY,
                    wind: bevy::prelude::Vec3::ZERO,
                    owner,
                    moves: Vec::new(),
                    haze: Vec::new(),
                    blur: Vec::new(),
                    blade: Some(segment),
                    drawn: 0,
                };
                nodes.retain_mut(|n| {
                    let live = n.step(
                        bevy::math::Affine3A::from_translation(segment.hilt),
                        1.0 / 60.0,
                        false,
                        &mut rng,
                        &mut cx,
                    );
                    if !live {
                        n.clear(&mut cx);
                    }
                    live
                });
                drawn += cx.drawn;
                world.flush();
                world.insert_resource(meshes);
                world.insert_resource(materials);
                world.insert_resource(images);
            }
            drawn
        };
        for id in [4104, 4211, 4216] {
            assert!(
                run(id) > 0,
                "f{id:07} must submit the energy-core model and/or swept ribbon geometry"
            );
        }
        fn find_ribbon(ns: &[std::sync::Arc<super::NodeDef>]) -> bool {
            ns.iter().any(|n| {
                matches!(&n.look, Some(super::Look::Ribbon { .. }))
                    || find_ribbon(&n.children)
                    || matches!(&n.kind, super::Kind::Spawner { child, .. } if find_ribbon(child))
            })
        }
        for id in [4211, 4216] {
            assert!(
                find_ribbon(&load(id)),
                "f{id:07} must parse the action-40 ribbon"
            );
        }
    }

    #[test]
    fn action_95_muzzle_uses_params1_and_selects_lod() {
        let disc = acvd_formats::vfs::Disc::open(
            &acvd_formats::vfs::repo_root().join(acvd_formats::vfs::X360_ISO),
        )
        .expect("disc");
        let bytes = acvd_formats::vfs::open(&disc, &format!("{}|f0000722.ffx", super::EFFECTS))
            .expect("f0000722");
        let effect = acvd_formats::ffx::read(&bytes).expect("parse f0000722");
        let roots = super::nodes(&effect.params1);
        assert_eq!(roots.len(), 1, "f722 visual root lives in params1");
        assert_eq!(roots[0].lod_distances, vec![3.0, 100.0, 1000.0, 10000.0]);

        let mut rng = super::Rng(1);
        let near = super::NodeRt::new(
            roots[0].clone(),
            &mut rng,
            bevy::prelude::Quat::IDENTITY,
            1.0,
        );
        let far = super::NodeRt::new(
            roots[0].clone(),
            &mut rng,
            bevy::prelude::Quat::IDENTITY,
            20.0,
        );
        assert!((near.life - 0.5).abs() < 1e-6, "near LOD child life");
        assert!((far.life - 3.0).abs() < 1e-6, "far LOD child life");
    }
}
