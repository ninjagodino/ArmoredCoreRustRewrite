//! AC TEST targets from `{map}_{layout}.msb` (`model/map/m4000/m4000_actest.msb`).
//!
//! `mission/ch6000.xml` and the 360 garage AC TEST menu (`0x82361b08`, `0x82361ce0`,
//! `0x825dbb70` returning `6000`) select one `LAYER_PARAM_ST` layer of `m4000_actest.msb`:
//! - `0` / `actest1` (`none`): no enemies
//! - `1` / `actest2` (`light`): 7 `e1020` tanks + 5 `e2030` CHheli
//! - `2` / `actest3` (`mt`): 2 `e0010` atk-mt + 2 `e0110` snp-mt + 2 `e0210` def-mt
//! - `3` / `actest4` (`atk`, CBT): `a0000` (`AcAssemblyDesignSt` 5011)
//! - `4` / `actest5` (`def`): `a0001` (`AcAssemblyDesignSt` 5012)
//! - `5` / `actest6` (`snp`): `a0002` (`AcAssemblyDesignSt` 5013)
//! - `6` / `actest7` (`unac`): vs-UNAC (no MSB parts)
//! - `7` / `actest8` (`eirik`, retail): `a0003` (`AcAssemblyDesignSt` 5014)
//!
//! Each `PARTS_PARAM_ST` kind-2 record carries its layer index at `+0x64` (`0x82b912b0` →
//! `0x82b916b8`). Enemy parts (`e####`) draw `model/ene/{m}/{m}_m.bnd.dcx|{m}.flv`; AC parts
//! (`a####`) carry their `AcAssemblyDesignSt` ID in `MODEL_PARAM_ST` `+0x18` (`0x82b91348` →
//! `0x82b91470`) and assemble with `assemble`, `pose::spawn_static` and `paint`.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use acvd_data::generated::ac_unit::{AcAssemblyDesignSt, AC_ASSEMBLY_DESIGN_ST_FILES};
use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;
use acvd_data::generated::ctrl::AcCtrlParam;
use acvd_data::generated::enemy::{
    EnemyAnimeIntpolationDataSt, EnemyGraphicsSt, PARAM_ENEMYANIMEINTERPOLATIONDATA_BIN,
    ENEMY_ENEMYBASICPARAM_BIN, ENEMY_ENEMYCOMMON_BIN, ENEMY_ENEMYGRAPHICSPARAM_BIN,
};
use acvd_data::generated::sfx::PARAM_SFXSESETPARAM_BIN;
use acvd_data::generated::sound::PARAM_ACSOUNDPARAM_BIN;
use acvd_data::{find, part_field};
use acvd_formats::vfs::{self, Disc};
use acvd_formats::{ani, bnd3, flver, msb};
use acvd_render::Packs;
use anyhow::Result;
use bevy::audio::AudioSource;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::math::Affine3A;
use bevy::mesh::skinning::{SkinnedMesh, SkinnedMeshInverseBindposes};
use bevy::prelude::*;

use crate::{ai, assemble, boost, damage, map, paint, pose, sfx, sound, weapons};

/// `PARTS_PARAM_ST` kind for enemies and test ACs.
const KIND_TARGET: u32 = 2;

/// Which `m4000_actest.msb` target layer `--test` activates.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub enum TestMode {
    /// No targets (`actest1` / `0` / `none`).
    None,
    /// One named `LAYER_PARAM_ST` layer (e.g. `actest2`..`actest8`).
    Layer(String),
    /// Every kind-2 part in the layout MSB.
    All,
    /// Test-only flying-wing showcase: the `e6010` online bomber with its authored TAE
    /// engine plumes. Not placed in any map.
    Bomber,
    /// Test-only map-object bomber (`o9341`) showcase, spawned through the map aircraft
    /// material path so `Ene_Diffuse_Glow` engine cards can be inspected up close.
    MapBomber,
}

impl Default for TestMode {
    fn default() -> Self {
        Self::Layer("actest2".to_string())
    }
}

impl TestMode {
    /// Parses `--test <arg>` into a target layer selection.
    /// Accepts `0..=7` (`0x82361b08` indices for `actest1..actest8`), short aliases
    /// (`none`, `light`, `mt`, `atk`, `def`, `snp`, `unac`, `eirik`, `all`), or any literal
    /// `LAYER_PARAM_ST` name.
    pub fn parse(arg: &str) -> Self {
        match arg.trim().to_ascii_lowercase().as_str() {
            "0" | "none" | "actest1" => Self::None,
            "1" | "light" | "tank" | "actest2" => Self::Layer("actest2".into()),
            "2" | "mt" | "actest3" => Self::Layer("actest3".into()),
            "3" | "atk" | "actest4" => Self::Layer("actest4".into()),
            "4" | "def" | "actest5" => Self::Layer("actest5".into()),
            "5" | "snp" | "actest6" => Self::Layer("actest6".into()),
            "6" | "unac" | "actest7" => Self::Layer("actest7".into()),
            "7" | "eirik" | "erik" | "actest8" => Self::Layer("actest8".into()),
            "bomber" | "e6010" | "flying_wing" | "flying-wing" => Self::Bomber,
            "o9341" | "map_bomber" | "map-bomber" => Self::MapBomber,
            "all" => Self::All,
            other => Self::Layer(other.to_string()),
        }
    }
}

/// Marker on every spawned AC TEST target entity.
#[derive(Component, Debug, Clone)]
#[allow(dead_code)]
pub struct Target {
    pub name: String,
    pub model: String,
    pub layer: String,
    pub ac_design_id: Option<u16>,
}

/// Live AP, KE/CE/TE defense profile, stagger state, hit spheres, and destruction config
/// on a target entity.
#[derive(Component, Debug, Clone)]
pub struct TargetHealth {
    pub ap: f32,
    pub ap_max: f32,
    pub defense: damage::DefenseProfile,
    /// Impact recoil threshold that triggers stagger (`small_stagger_threshold` on enemies,
    /// `stagger_penalty_threshold` = `clashThreshold * 0.8` on ACs per `AcCtrlParamCalc.lua` line 337).
    pub stagger_threshold: f32,
    /// Stagger duration in seconds (`EnemyBasicSt.stagger_penalty_time` or 2.0 s on ACs per
    /// `AcCtrlParamCalc.lua` line 338).
    pub stagger_penalty_time: f32,
    /// Remaining stagger seconds (`> 0.0` lowers defense thresholds to `stagger_threshold`).
    pub stagger_timer: f32,
    /// Local-space vertical hit spheres (`EnemyGraphicsSt` or AC `0x82863b60`).
    pub spheres: Vec<damage::HitSphere>,
    /// Enemy crossfade lengths from `EnemyGraphicsSt.anim_interpolate_info_id`
    /// (`0x829414c8` -> `0x8293fb20`).
    pub anim_interp: EnemyAnimInterp,
    /// True once AP has reached 0.
    pub destroyed: bool,
    /// Set on the lethal hit; consumed by `targets::tick` to play explosion + swap `_b.flv`.
    pub just_destroyed: bool,
    /// Broken FLVER asset path (`model/ene/{m}/{m}_m.bnd.dcx|{m}_b.flv`) for enemy targets.
    pub broken_asset: Option<String>,
    /// Destruction explosion FFX id (`param/sfxsesetparam.bin` rows 501/502: 4019 / 4041).
    pub destroy_sfx: i32,
    /// Destruction sound cue name (`w00009600` / `w00009601` / `c00000089`).
    pub destroy_se: String,
    /// World position of the last incoming hit (`IsLastHitRemember` / `GetLastHitAngle`).
    pub last_hit_from: Option<Vec3>,
    /// Seconds remaining before the last-hit alert expires.
    pub last_hit_timer: f32,
}

impl TargetHealth {
    pub fn is_staggered(&self) -> bool {
        self.stagger_timer > 0.0
    }

    /// Remembers the source of an incoming hit for 5 seconds (`IsLastHitRemember`).
    pub fn record_hit_from(&mut self, origin: Vec3) {
        self.last_hit_from = Some(origin);
        self.last_hit_timer = 5.0;
    }

    /// Applies one projectile hit (`0x827d0b50` + `0x82984438` + `0x82837f30`).
    /// Returns the `HitResult` and whether this hit destroyed the target.
    pub fn apply_hit(
        &mut self,
        attr: damage::DamageType,
        power: f32,
        recoil: f32,
    ) -> (damage::HitResult, bool) {
        let res = damage::calculate_damage(attr, power, recoil, &self.defense, self.is_staggered());
        if self.destroyed {
            return (res, false);
        }
        self.ap = (self.ap - res.damage).max(0.0);
        if self.stagger_threshold > 0.0 && res.recoil >= self.stagger_threshold {
            self.stagger_timer = self.stagger_penalty_time;
        }
        let lethal = self.ap <= 0.0;
        if lethal {
            self.destroyed = true;
            self.just_destroyed = true;
        }
        (res, lethal)
    }

    /// Builds `TargetHealth` for an enemy model (`e0010`, `e1020`, `e2030`, ...) from
    /// `enemy/enemycommon.bin` → `enemybasicparam.bin` + `enemygraphicsparam.bin`.
    pub fn from_enemy(model: &str) -> Self {
        let param_id = enemy_param_id(model).unwrap_or(0);
        let common = find(ENEMY_ENEMYCOMMON_BIN, param_id).map(|r| &r.data);
        let basic_id = common.map_or(param_id, |c| c.basic_param_id);
        let gfx_id = common.map_or(param_id, |c| c.graphics_param_id);
        let basic = find(ENEMY_ENEMYBASICPARAM_BIN, basic_id)
            .or_else(|| find(ENEMY_ENEMYBASICPARAM_BIN, 0))
            .map(|r| &r.data)
            .expect("enemybasicparam row 0");
        let gfx = find(ENEMY_ENEMYGRAPHICSPARAM_BIN, gfx_id)
            .or_else(|| find(ENEMY_ENEMYGRAPHICSPARAM_BIN, 0))
            .map(|r| &r.data)
            .expect("enemygraphicsparam row 0");

        // `param/sfxsesetparam.bin` row 501 (中爆発, FFX 4019, w00009600) for light enemies
        // (tanks/helis, AP < 2500), row 502 (大爆発, FFX 4041, w00009601) for heavier MTs.
        let sfx_set_id = if basic.ap >= 2500.0 { 502 } else { 501 };
        let (destroy_sfx, destroy_se) = find(PARAM_SFXSESETPARAM_BIN, sfx_set_id)
            .map(|r| {
                (
                    i32::from(r.data.sfx_id),
                    sound::sfx_se_cue(r.data.sound_category, u32::from(r.data.sound_id)),
                )
            })
            .unwrap_or_else(|| (4019, "w00009600".to_string()));

        Self {
            ap: basic.ap.max(1.0),
            ap_max: basic.ap.max(1.0),
            defense: damage::DefenseProfile::from_enemy(basic),
            stagger_threshold: f32::from(basic.small_stagger_threshold),
            stagger_penalty_time: basic.stagger_penalty_time,
            stagger_timer: 0.0,
            spheres: damage::enemy_hit_spheres(gfx),
            anim_interp: EnemyAnimInterp::from_graphics(gfx),
            destroyed: false,
            just_destroyed: false,
            broken_asset: Some(enemy_broken_asset(model)),
            destroy_sfx,
            destroy_se,
            last_hit_from: None,
            last_hit_timer: 0.0,
        }
    }

    /// Builds `TargetHealth` for a test AC (`a0000`–`a0003`, `AcAssemblyDesignSt` 5011–5014).
    pub fn from_ac(design: &AcAssemblyDesignSt) -> Self {
        // Frame AP sum (`0x8286a600`, `sheets/ac_part_fields.csv` +0x138).
        let ap_max = [
            (design.head, 0u8),
            (design.core, 1),
            (design.arms, 2),
            (design.legs, 3),
        ]
        .into_iter()
        .map(|(id, cat)| part_field(id as i64, cat, "ap").max(0.0))
        .sum::<f32>()
        .max(1.0);
        let ctrl = AcCtrlParam::calculate(design);
        let destroy_sfx =
            find(PARAM_SFXSESETPARAM_BIN, 502).map_or(4041, |r| i32::from(r.data.sfx_id));
        let destroy_se = find(PARAM_ACSOUNDPARAM_BIN, 0)
            .filter(|r| r.data.se_destroy > 0)
            .map(|r| format!("c{:08}", r.data.se_destroy))
            .unwrap_or_else(|| "c00000089".to_string());
        Self {
            ap: ap_max,
            ap_max,
            defense: damage::DefenseProfile::from_ac(design),
            stagger_threshold: ctrl.stagger_penalty_threshold,
            // `AcCtrlParamCalc.lua` line 338: `staggerPenaltyTime = 2`.
            stagger_penalty_time: 2.0,
            stagger_timer: 0.0,
            spheres: damage::ac_hit_spheres(),
            anim_interp: EnemyAnimInterp::default(),
            destroyed: false,
            just_destroyed: false,
            broken_asset: None,
            destroy_sfx,
            destroy_se,
            last_hit_from: None,
            last_hit_timer: 0.0,
        }
    }

    /// World-space center of the target's primary hit sphere (for explosion VFX placement).
    pub fn center_offset_y(&self) -> f32 {
        self.spheres.first().map_or(3.0, |s| s.offset_y)
    }
}

/// Parses the `EnemyCommonSt` row ID from an enemy model name (`e0010` → `10`, `e1020` → `1020`).
pub fn enemy_param_id(model: &str) -> Option<u32> {
    model
        .strip_prefix('e')
        .or_else(|| model.strip_prefix('E'))
        .and_then(|s| s.parse::<u32>().ok())
}

/// Broken FLVER asset path of an enemy (`model/ene/{m}/{m}_m.bnd.dcx|{m}_b.flv`).
pub fn enemy_broken_asset(model: &str) -> String {
    format!("model/ene/{model}/{model}_m.bnd.dcx|{model}_b.flv")
}

/// Filters `parts` down to the kind-2 targets active under `mode`.
pub fn select<'a>(parts: &'a [msb::Part], mode: &TestMode) -> Vec<&'a msb::Part> {
    parts
        .iter()
        .filter(|p| p.kind == KIND_TARGET)
        .filter(|p| match mode {
            TestMode::None => false,
            TestMode::All => true,
            TestMode::Bomber | TestMode::MapBomber => false,
            TestMode::Layer(wanted) => p
                .layer
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(wanted)),
        })
        .collect()
}

/// Test-only `e6010` placement: the online flying-wing bomber, placed along the player's
/// facing and above the sortie start so the default follow camera frames its eight engine
/// effect points. Nose-up pitch exposes the trailing-edge underside to the camera below.
/// This is a showcase target, not map traffic; no map MSB contains `e6010`.
fn showcase_bomber_part(start: &map::Start) -> msb::Part {
    let forward = Quat::from_rotation_y(start.yaw) * Vec3::NEG_Z;
    let at = start.position + forward * 360.0 + Vec3::Y * 65.0;
    msb::Part {
        name: "e6010_showcase".to_string(),
        model: crate::engine_trail::BOMBER_MODEL.to_string(),
        kind: KIND_TARGET,
        param_index: 0,
        behavior: None,
        translation: [-at.x, at.y, at.z],
        rotation_deg: [10.0, -start.yaw.to_degrees(), 0.0],
        scale: [1.0, 1.0, 1.0],
        light_set: 0,
        follow_camera_xz: false,
        is_sky: false,
        layer_index: None,
        layer: Some("showcase".to_string()),
        ac_design_id: None,
    }
}

/// Test-only `o9341` map bomber placement, hovering at a fixed point above the arena origin so
/// `--cam`/`--look` can frame its underside engine cards. Not map traffic.
fn showcase_map_bomber_part() -> msb::Part {
    msb::Part {
        name: "o9341_showcase".to_string(),
        model: "o9341".to_string(),
        kind: map::KIND_OBJECT,
        param_index: 0,
        behavior: None,
        translation: [0.0, 300.0, 0.0],
        rotation_deg: [0.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0],
        light_set: 0,
        follow_camera_xz: false,
        is_sky: false,
        layer_index: None,
        layer: Some("showcase".to_string()),
        ac_design_id: None,
    }
}

/// Asset path of an enemy's main FLVER (`model/ene/{m}/{m}_m.bnd.dcx|{m}.flv`).
pub fn enemy_asset(model: &str) -> String {
    format!("model/ene/{model}/{model}_m.bnd.dcx|{model}.flv")
}

/// Asset path of an enemy's animation binder (`model/ene/{m}/{m}_a.bnd.dcx`).
pub fn enemy_anim_binder(model: &str) -> String {
    format!("model/ene/{model}/{model}_a.bnd.dcx")
}

/// Procedural joint-control spec for one enemy bone (from `param/enemyjcondata.xml`).
#[derive(Clone, Copy, Debug)]
pub struct EnemyJcon {
    pub bone_idx: usize,
    pub min_yaw: f32,
    pub max_yaw: f32,
    pub min_pitch: f32,
    pub max_pitch: f32,
    pub max_vel: f32,
}

/// Shared per-enemy-model animation clips and skeleton mapping loaded from
/// `model/ene/{m}/{m}_a.bnd.dcx` + `model/ene/{m}/{m}_m.bnd.dcx|{m}.flv`.
#[derive(Debug)]
pub struct EnemyAnimBank {
    pub clips: HashMap<u16, ani::Anim>,
    /// Local bind transform (in Bevy axes) for each FLVER rig bone.
    pub rest_locals: Vec<Transform>,
    /// Parent index in `rig.bones`.
    pub parents: Vec<Option<usize>>,
    /// Mapping from FLVER rig bone index → `.ani` clip bone index (matched by bone name).
    pub ani_bone_map: Vec<Option<usize>>,
    /// Whether this rig bone is a root/master bone (held in place when animating).
    pub is_root: Vec<bool>,
    /// Map-object clips author their route/pose in the ANI rest translation (`o9330` body
    /// rest z ≈ -2296), while enemy clips are offsets from the FLVER bind pose.
    pub absolute_translation: bool,
    /// When the visible mesh is skinned to the root bone (`o9341`), this body bone carries
    /// the route in the clip; the root joint copies its animated transform to move the mesh.
    pub root_route: Option<usize>,
    /// Optional turret/upper-body yaw tracking bone (`y` on `e1020`, `body_01` on `e0110`,
    /// `l_arm_03` on `e0210`; `param/enemyjcondata.xml`).
    pub aim_yaw: Option<EnemyJcon>,
    /// Optional gun barrel pitch tracking bone (`x` on `e1020`, `body_01` on `e0110`,
    /// `l_arm_03` on `e0210`; `param/enemyjcondata.xml`).
    pub aim_pitch: Option<EnemyJcon>,
}

pub(crate) fn xform_to_affine(xf: &flver::Xform) -> Affine3A {
    Affine3A::from_cols(
        Vec3::new(xf.m[0][0], xf.m[1][0], xf.m[2][0]).into(),
        Vec3::new(xf.m[0][1], xf.m[1][1], xf.m[2][1]).into(),
        Vec3::new(xf.m[0][2], xf.m[1][2], xf.m[2][2]).into(),
        Vec3::from(xf.t).into(),
    )
}

impl EnemyAnimBank {
    /// Loads every `a00_NNN.ani` clip from `model/ene/{model}/{model}_a.bnd.dcx` and maps its
    /// bone tracks onto `rig`.
    pub fn load(disc: &Disc, model: &str, rig: &acvd_render::Rig) -> Arc<Self> {
        Self::load_from_binder(disc, &enemy_anim_binder(model), rig, true)
    }

    /// Loads every `a00_NNN.ani` clip from a map object's `model/obj/{model}/{model}_a.bnd.dcx`
    /// and maps its bone tracks onto `rig`. Map-object animations carry no `enemyjcondata`
    /// turret/aim bones (`o9310`/`o9330` are formations, not turrets).
    pub fn load_object(disc: &Disc, model: &str, rig: &acvd_render::Rig) -> Arc<Self> {
        Self::load_from_binder(
            disc,
            &format!("model/obj/{model}/{model}_a.bnd.dcx"),
            rig,
            false,
        )
    }

    fn load_from_binder(
        disc: &Disc,
        binder_path: &str,
        rig: &acvd_render::Rig,
        with_jcon: bool,
    ) -> Arc<Self> {
        let mut clips = HashMap::new();
        if let Ok(binder_bytes) = vfs::open(disc, binder_path) {
            if let Ok(bnd) = bnd3::read(&binder_bytes) {
                for (i, entry) in bnd.entries.iter().enumerate() {
                    let Some(name) = entry.name.as_deref() else {
                        continue;
                    };
                    let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
                    let lower = base.to_ascii_lowercase();
                    let Some(num_str) = lower
                        .strip_prefix("a00_")
                        .and_then(|s| s.strip_suffix(".ani"))
                    else {
                        continue;
                    };
                    let Ok(id) = num_str.parse::<u16>() else {
                        continue;
                    };
                    if let Ok(raw) = vfs::entry(&binder_bytes, &format!("#{i}")) {
                        if let Ok(clip) = ani::read(&raw) {
                            clips.insert(id, clip);
                        }
                    }
                }
            }
        }

        // Reference skeleton from clip 0 (or any loaded clip) to map bone names -> clip indices.
        let ref_clip = clips.get(&0).or_else(|| clips.values().next());
        let mut name_to_ani: HashMap<String, usize> = HashMap::new();
        if let Some(c) = ref_clip {
            for (idx, b) in c.bones.iter().enumerate() {
                if let Some(r) = &b.rest {
                    name_to_ani.insert(r.name.to_ascii_lowercase(), idx);
                }
            }
        }

        let mut rest_locals = Vec::with_capacity(rig.bones.len());
        let mut parents = Vec::with_capacity(rig.bones.len());
        let mut ani_bone_map = Vec::with_capacity(rig.bones.len());
        let mut is_root = Vec::with_capacity(rig.bones.len());
        let mut bone_by_name: HashMap<String, usize> = HashMap::new();

        for (i, b) in rig.bones.iter().enumerate() {
            let parent = b.parent;
            let parent_bind =
                parent.map_or(Affine3A::IDENTITY, |p| xform_to_affine(&rig.bones[p].bind));
            let local = parent_bind.inverse() * xform_to_affine(&b.bind);
            let (s, r, t) = local.to_scale_rotation_translation();
            rest_locals.push(pose::to_transform(t, r, s));
            parents.push(parent);
            let lower = b.name.to_ascii_lowercase();
            bone_by_name.insert(lower.clone(), i);
            ani_bone_map.push(name_to_ani.get(&lower).copied());
            is_root.push(parent.is_none() || lower == "master");
        }

        // Joint-control specs from `param/enemyjcondata.xml`:
        // - `e1020` (`[03] Cannon`): `y` (±180° yaw, 0.5 rad/s? -> 60 deg/s), `x` (-30..70° pitch).
        // - `e0110` (`[08] e0110`): `body_01` (±60° yaw, -30..40° pitch).
        // - `e0210` (`[07] e0210`): `l_arm_03` (-75..65° yaw, -15..60° pitch).
        let (aim_yaw, aim_pitch) = if !with_jcon {
            (None, None)
        } else if let (Some(&by), Some(&bx)) = (bone_by_name.get("y"), bone_by_name.get("x")) {
            (
                Some(EnemyJcon {
                    bone_idx: by,
                    min_yaw: -180.0_f32.to_radians(),
                    max_yaw: 180.0_f32.to_radians(),
                    min_pitch: 0.0,
                    max_pitch: 0.0,
                    max_vel: 60.0_f32.to_radians(),
                }),
                Some(EnemyJcon {
                    bone_idx: bx,
                    min_yaw: 0.0,
                    max_yaw: 0.0,
                    min_pitch: -30.0_f32.to_radians(),
                    max_pitch: 70.0_f32.to_radians(),
                    max_vel: 45.0_f32.to_radians(),
                }),
            )
        } else if let Some(&b) = bone_by_name.get("body_01") {
            let jc = EnemyJcon {
                bone_idx: b,
                min_yaw: -60.0_f32.to_radians(),
                max_yaw: 60.0_f32.to_radians(),
                min_pitch: -30.0_f32.to_radians(),
                max_pitch: 40.0_f32.to_radians(),
                max_vel: 90.0_f32.to_radians(),
            };
            (Some(jc), Some(jc))
        } else if let Some(&b) = bone_by_name.get("l_arm_03") {
            let jc = EnemyJcon {
                bone_idx: b,
                min_yaw: -75.0_f32.to_radians(),
                max_yaw: 65.0_f32.to_radians(),
                min_pitch: -15.0_f32.to_radians(),
                max_pitch: 60.0_f32.to_radians(),
                max_vel: 90.0_f32.to_radians(),
            };
            (Some(jc), Some(jc))
        } else {
            (None, None)
        };

        Arc::new(Self {
            clips,
            rest_locals,
            parents,
            ani_bone_map,
            is_root,
            absolute_translation: !with_jcon,
            root_route: None,
            aim_yaw,
            aim_pitch,
        })
    }

    /// Picks the first clip ID in `candidates` that exists in this enemy's `_a.bnd.dcx`.
    pub fn pick_clip(&self, candidates: &[u16]) -> Option<u16> {
        candidates
            .iter()
            .copied()
            .find(|id| self.clips.contains_key(id))
    }
}

/// Enemy clip crossfade lengths in seconds, from the `EnemyAnimeIntpolationDataSt` row named by
/// `EnemyGraphicsSt +0x18` `anim_interpolate_info_id` (ParamFile `0x2d`, `0x829414c8`). The row's
/// `u16` frames become floats in `0x8293fb20`; the engine advances 60 frames per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnemyAnimInterp {
    pub to_walk: f32,
    pub to_stop: f32,
    pub to_turn: f32,
    pub to_dash: f32,
    pub fly: f32,
    pub damage: f32,
}

impl Default for EnemyAnimInterp {
    fn default() -> Self {
        Self {
            to_walk: 0.2,
            to_stop: 0.2,
            to_turn: 0.15,
            to_dash: 0.15,
            fly: 0.2,
            damage: 0.1,
        }
    }
}

impl EnemyAnimInterp {
    /// Converts one row's frames to seconds (`/ 60`) for the states this controller plays.
    pub fn from_row(row: &EnemyAnimeIntpolationDataSt) -> Self {
        let secs = |frames: u16| f32::from(frames) / pose::FRAME_RATE;
        Self {
            to_walk: secs(row.intp_to_walk),
            to_stop: secs(row.intp_to_stop),
            to_turn: secs(row.intp_to_turn),
            to_dash: secs(row.intp_to_dash),
            fly: secs(row.intp_fly),
            damage: secs(row.intp_damage),
        }
    }

    /// Looks up the `anim_interpolate_info_id` row of an enemy's graphics record.
    pub fn from_graphics(gfx: &EnemyGraphicsSt) -> Self {
        find(
            PARAM_ENEMYANIMEINTERPOLATIONDATA_BIN,
            u32::from(gfx.anim_interpolate_info_id),
        )
        .map(|r| Self::from_row(&r.data))
        .unwrap_or_default()
    }
}

/// Per-entity skeletal animation controller for non-AC enemies (`e1020`, `e2030`, `e0010`,
/// `e0110`, `e0210`).
#[derive(Component, Debug)]
pub struct EnemyAnim {
    pub bank: Arc<EnemyAnimBank>,
    pub joints: Vec<Entity>,
    pub clip_id: u16,
    pub frame: f32,
    pub looping: bool,
    pub speed: f32,
    pub blend_t: f32,
    pub blend_secs: f32,
    pub blend_from: Vec<Transform>,
    pub turret_yaw: f32,
    pub turret_pitch: f32,
    pub fire_anim_timer: f32,
    pub prev_yaw: f32,
    pub interp: EnemyAnimInterp,
}

impl EnemyAnim {
    pub fn new(bank: Arc<EnemyAnimBank>, joints: Vec<Entity>, init_yaw: f32) -> Self {
        let blend_from = bank.rest_locals.clone();
        let clip_id = bank.pick_clip(&[0]).unwrap_or(0);
        Self {
            bank,
            joints,
            clip_id,
            frame: 0.0,
            looping: true,
            speed: 1.0,
            blend_t: 1.0,
            blend_secs: 0.0,
            blend_from,
            turret_yaw: 0.0,
            turret_pitch: 0.0,
            fire_anim_timer: 0.0,
            prev_yaw: init_yaw,
            interp: EnemyAnimInterp::default(),
        }
    }

    /// Transitions to `clip_id` with a crossfade over `fade_secs` if not already playing it.
    pub fn play(&mut self, clip_id: u16, looping: bool, speed: f32, fade_secs: f32) {
        if !self.bank.clips.contains_key(&clip_id) {
            return;
        }
        if self.clip_id != clip_id {
            self.clip_id = clip_id;
            self.frame = 0.0;
            self.blend_t = 0.0;
            self.blend_secs = fade_secs;
        }
        self.looping = looping;
        self.speed = speed;
    }

    /// Selects the enemy's animation clip from its AI movement/combat state.
    #[allow(clippy::too_many_arguments)]
    pub fn select_state(
        &mut self,
        archetype: ai::Archetype,
        local_vel: Vec3,
        walk_speed: f32,
        yaw_rate: f32,
        sub_state: u8,
        staggered: bool,
        fired: bool,
        dt: f32,
    ) {
        if fired {
            self.fire_anim_timer = 0.45;
        } else if self.fire_anim_timer > 0.0 {
            self.fire_anim_timer = (self.fire_anim_timer - dt).max(0.0);
        }

        if staggered {
            if let Some(id) = self.bank.pick_clip(&[48, 49, 0]) {
                self.play(id, false, 1.0, self.interp.damage);
                return;
            }
        }

        let speed = Vec2::new(local_vel.x, local_vel.z).length();
        // Local forward is -Z in Bevy axes.
        let fwd = -local_vel.z;
        let right = local_vel.x;

        match archetype {
            ai::Archetype::Heli => {
                // `e2030`: all clips include full `pro_l`/`pro_r` rotor spin + body tilt.
                let candidates: &[u16] = if speed < 2.0 {
                    &[0]
                } else if fwd.abs() >= right.abs() {
                    if fwd >= 0.0 {
                        if speed > walk_speed * 0.8 {
                            &[17, 2, 0]
                        } else {
                            &[2, 0]
                        }
                    } else if speed > walk_speed * 0.8 {
                        &[18, 8, 0]
                    } else {
                        &[8, 0]
                    }
                } else if right >= 0.0 {
                    &[12, 22, 2, 0]
                } else {
                    &[10, 21, 2, 0]
                };
                if let Some(id) = self.bank.pick_clip(candidates) {
                    self.play(id, true, 1.0, self.interp.fly);
                }
            }
            ai::Archetype::Tank => {
                // `e1020`: hull clip `0` (idle) or `2`/`8` (drive); turret `y`/`x` tracked procedurally.
                let candidates: &[u16] = if speed > 1.5 {
                    if fwd >= 0.0 {
                        &[2, 0]
                    } else {
                        &[8, 2, 0]
                    }
                } else {
                    &[0]
                };
                if let Some(id) = self.bank.pick_clip(candidates) {
                    let fade = if speed > 1.5 {
                        self.interp.to_walk
                    } else {
                        self.interp.to_stop
                    };
                    self.play(id, true, 1.0, fade);
                }
            }
            ai::Archetype::AtkMt | ai::Archetype::SnpMt | ai::Archetype::DefMt => {
                if self.fire_anim_timer > 0.0 && speed < 2.5 {
                    if let Some(id) = self.bank.pick_clip(&[220, 210, 75, 0]) {
                        self.play(id, true, 1.0, 0.12);
                        return;
                    }
                }
                if archetype == ai::Archetype::SnpMt && sub_state == 0 && speed < 1.5 {
                    if let Some(id) = self.bank.pick_clip(&[75, 76, 0]) {
                        self.play(id, true, 1.0, self.interp.to_stop);
                        return;
                    }
                }
                if speed >= 1.2 {
                    let dashing = speed > walk_speed.max(6.0) * 1.1;
                    let candidates: &[u16] = if dashing {
                        if fwd.abs() >= right.abs() {
                            if fwd >= 0.0 {
                                &[17, 55, 2, 0]
                            } else {
                                &[18, 56, 8, 2, 0]
                            }
                        } else if right >= 0.0 {
                            &[22, 12, 2, 0]
                        } else {
                            &[21, 10, 2, 0]
                        }
                    } else if fwd.abs() >= right.abs() {
                        if fwd >= 0.0 {
                            &[2, 1, 0]
                        } else {
                            &[8, 7, 2, 0]
                        }
                    } else if right >= 0.0 {
                        &[12, 11, 2, 0]
                    } else {
                        &[10, 9, 2, 0]
                    };
                    if let Some(id) = self.bank.pick_clip(candidates) {
                        let rate = (speed / walk_speed.max(6.0)).clamp(0.75, 1.45);
                        let fade = if dashing {
                            self.interp.to_dash
                        } else {
                            self.interp.to_walk
                        };
                        self.play(id, true, rate, fade);
                    }
                } else if yaw_rate.abs() > 0.2 {
                    let candidates: &[u16] = if yaw_rate > 0.0 {
                        &[33, 34, 0]
                    } else {
                        &[34, 33, 0]
                    };
                    if let Some(id) = self.bank.pick_clip(candidates) {
                        self.play(id, true, 1.0, self.interp.to_turn);
                    }
                } else if let Some(id) = self.bank.pick_clip(&[0]) {
                    self.play(id, true, 1.0, self.interp.to_stop);
                }
            }
            _ => {}
        }
    }

    /// Advances the active clip clock and updates turret tracking angles by `dt` seconds.
    pub fn step(&mut self, dt: f32, aim_yaw_pitch: Option<(f32, f32)>) {
        if let Some(clip) = self.bank.clips.get(&self.clip_id) {
            let frames = clip.frames.max(1) as f32;
            let next = self.frame + dt * pose::FRAME_RATE * self.speed;
            self.frame = if self.looping {
                next % frames
            } else {
                next.min(frames - 1.0)
            };
        }
        self.blend_t += dt;

        // Slew procedural turret / upper-body aim angles within `enemyjcondata.xml` limits.
        if let Some(jc) = self.bank.aim_yaw {
            let goal = aim_yaw_pitch
                .map(|(y, _)| y.clamp(jc.min_yaw, jc.max_yaw))
                .unwrap_or(0.0);
            let step = jc.max_vel * dt;
            self.turret_yaw += (goal - self.turret_yaw).clamp(-step, step);
        }
        if let Some(jc) = self.bank.aim_pitch {
            let goal = aim_yaw_pitch
                .map(|(_, p)| p.clamp(jc.min_pitch, jc.max_pitch))
                .unwrap_or(0.0);
            let step = jc.max_vel * dt;
            self.turret_pitch += (goal - self.turret_pitch).clamp(-step, step);
        }
    }

    /// Computes the posed local [`Transform`] for rig bone `i` at the current frame.
    pub fn sample_bone(&self, i: usize) -> Transform {
        if i == 0 {
            if let Some(route) = self.bank.root_route.filter(|&r| r > 0) {
                return self.sample_bone(route);
            }
        }
        let mut out = self.bank.rest_locals[i];
        if let Some(clip) = self.bank.clips.get(&self.clip_id) {
            if let Some(ani_idx) = self.bank.ani_bone_map[i] {
                if !self.bank.is_root[i] {
                    if let Some(cbone) = clip.bones.get(ani_idx) {
                        let rest = cbone.rest.as_ref();
                        let rot = Quat::from_array(
                            cbone
                                .track
                                .rotation(self.frame)
                                .or_else(|| rest.map(|r| ani::euler_quat(r.euler)))
                                .unwrap_or([0.0, 0.0, 0.0, 1.0]),
                        );
                        let rest_t = rest.map_or(Vec3::ZERO, |r| Vec3::from(r.translation));
                        let ct = cbone
                            .track
                            .translation(self.frame)
                            .map(Vec3::from)
                            .unwrap_or(rest_t);
                        let cs = cbone
                            .track
                            .scale(self.frame)
                            .map(Vec3::from)
                            .unwrap_or(Vec3::ONE);
                        // Map-object clips author their route/pose in the ANI rest translation
                        // (`o9330` body rest z ≈ -2296), not in the FLVER bind layout; enemy
                        // clips store bind-relative motion.
                        let translation = if self.bank.absolute_translation {
                            ct
                        } else {
                            self.bank.rest_locals[i].translation + (ct - rest_t)
                        };
                        out = pose::to_transform(translation, rot, cs);
                    }
                }
            }
        }
        if self.blend_secs > 0.0 && self.blend_t < self.blend_secs {
            let w = (self.blend_t / self.blend_secs).clamp(0.0, 1.0);
            let from = self.blend_from[i];
            out = Transform {
                translation: from.translation.lerp(out.translation, w),
                rotation: from.rotation.slerp(out.rotation, w),
                scale: from.scale.lerp(out.scale, w),
            };
        }
        // Apply procedural turret / weapon aim tracking (`enemyjcondata.xml`).
        if let Some(jc) = self.bank.aim_yaw {
            if jc.bone_idx == i && self.turret_yaw.abs() > 1e-4 {
                out.rotation = Quat::from_rotation_y(self.turret_yaw) * out.rotation;
            }
        }
        if let Some(jc) = self.bank.aim_pitch {
            if jc.bone_idx == i && self.turret_pitch.abs() > 1e-4 {
                out.rotation = out.rotation * Quat::from_rotation_x(self.turret_pitch);
            }
        }
        out
    }
}

/// Steps all living [`EnemyAnim`] skeletons and writes their posed joint transforms.
pub fn animate_enemies(
    time: Res<Time>,
    mut enemies: Query<(&mut EnemyAnim, Option<&TargetHealth>)>,
    mut transforms: Query<&mut Transform>,
) {
    let dt = time.delta_secs();
    if dt <= 0.0 {
        return;
    }
    for (mut anim, health) in &mut enemies {
        if health.is_some_and(|h| h.destroyed) {
            continue;
        }
        let was_blending = anim.blend_secs > 0.0 && anim.blend_t == 0.0;
        if was_blending {
            let EnemyAnim {
                joints, blend_from, ..
            } = &mut *anim;
            for (i, &ent) in joints.iter().enumerate() {
                if let Ok(tf) = transforms.get(ent) {
                    blend_from[i] = *tf;
                }
            }
        }
        let n = anim.joints.len();
        for i in 0..n {
            let ent = anim.joints[i];
            if let Ok(mut tf) = transforms.get_mut(ent) {
                *tf = anim.sample_bone(i);
            }
        }
    }
}

fn find_design(id: u16) -> Option<&'static AcAssemblyDesignSt> {
    let id = u32::from(id);
    AC_ASSEMBLY_DESIGN_ST_FILES
        .iter()
        .flat_map(|(_, rows)| rows.iter())
        .find(|r| r.id == id)
        .map(|r| &r.data)
}

/// Spawns the active AC TEST targets from `model/map/{map}/{map}_{layout}.msb`.
/// Returns the number of target entities spawned.
#[allow(clippy::too_many_arguments)]
pub fn spawn(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    paint_materials: &mut Assets<paint::AcPaintMaterial>,
    images: &mut Assets<Image>,
    bindposes: &mut Assets<SkinnedMeshInverseBindposes>,
    disc: &Disc,
    enemy_parts: &weapons::EnemyParts,
    cache: &mut AcRigCache,
    map_id: &str,
    layout: &str,
    player_start: &map::Start,
    mode: &TestMode,
    flat: bool,
) -> Result<usize> {
    if matches!(mode, TestMode::None) {
        return Ok(0);
    }
    if matches!(mode, TestMode::MapBomber) {
        let part = showcase_map_bomber_part();
        let xf = map::bevy_transform(&map::xform(&part));
        info!(
            "o9341 showcase at Bevy ({:.1},{:.1},{:.1})",
            xf.translation.x, xf.translation.y, xf.translation.z
        );
        let spawned = map::spawn_aircraft_showcase(
            commands,
            meshes,
            materials,
            images,
            bindposes,
            disc,
            &part.model,
            &part.name,
            xf,
        )
        .is_some();
        info!(
            "targets (o9341 showcase): {} spawned",
            if spawned { 1 } else { 0 }
        );
        return Ok(if spawned { 1 } else { 0 });
    }
    let showcase = matches!(mode, TestMode::Bomber);
    let path = if showcase {
        "showcase:e6010".to_string()
    } else {
        format!("{}/{map_id}_{layout}.msb", map::folder(map_id))
    };
    let parts = if showcase {
        vec![showcase_bomber_part(player_start)]
    } else {
        if !disc.exists(&path) {
            return Ok(0);
        }
        msb::parts(&vfs::open(disc, &path)?)?
    };
    let chosen: Vec<&msb::Part> = if showcase {
        parts.iter().collect()
    } else {
        select(&parts, mode)
    };
    if chosen.is_empty() {
        info!("targets ({path}, {mode:?}): 0 parts");
        return Ok(0);
    }

    struct CachedEnemy {
        meshes: Vec<(Handle<Mesh>, Handle<StandardMaterial>)>,
        inv_bindposes: Handle<SkinnedMeshInverseBindposes>,
        bank: Arc<EnemyAnimBank>,
        /// Authored engine TAE (`e6010` only among enemies).
        fx: Option<crate::engine_trail::EnginePlumeFx>,
    }

    let mut packs = Packs::default();
    let mut missing = 0usize;
    let mut enemy_cache: HashMap<String, Option<CachedEnemy>> = HashMap::new();
    let mut spawned = 0usize;

    for part in chosen {
        let xf = map::bevy_transform(&map::xform(part));
        let layer = part.layer.clone().unwrap_or_default();
        if let Some(design_id) = part.ac_design_id {
            if spawn_ac_target(
                commands,
                meshes,
                materials,
                paint_materials,
                images,
                bindposes,
                disc,
                &mut packs,
                &mut missing,
                cache,
                part,
                &layer,
                design_id,
                xf,
                flat,
            ) {
                spawned += 1;
            }
            continue;
        }
        let asset = enemy_asset(&part.model);
        let entry =
            enemy_cache.entry(part.model.clone()).or_insert_with(
                || match acvd_render::rigged_model(disc, &asset, &|_| {
                    acvd_render::RootPlace::IDENTITY
                }) {
                    Ok((list, rig)) if !list.is_empty() => {
                        let bank = EnemyAnimBank::load(disc, &part.model, &rig);
                        let unboned = Affine3A::from_translation(Vec3::from(rig.unboned));
                        let binds: Vec<Mat4> = rig
                            .bones
                            .iter()
                            .map(|b| xform_to_affine(&b.bind))
                            .chain([unboned])
                            .map(|b| Mat4::from(pose::mirror(b).inverse()))
                            .collect();
                        let inv_bindposes = bindposes.add(SkinnedMeshInverseBindposes::from(binds));
                        let meshes_mats = list
                            .into_iter()
                            .map(|m| {
                                let mat = acvd_render::material(
                                    disc,
                                    &m,
                                    &mut packs,
                                    images,
                                    flat,
                                    &mut missing,
                                );
                                (meshes.add(m.mesh), materials.add(mat))
                            })
                            .collect();
                        let fx = (part.model == crate::engine_trail::BOMBER_MODEL)
                            .then(|| {
                                crate::engine_trail::EnginePlumeFx::load(
                                    disc,
                                    &part.model,
                                    &rig,
                                    crate::engine_trail::BOMBER_TIMELINE,
                                    crate::engine_trail::BOMBER_CLIP_FRAMES,
                                )
                            })
                            .flatten();
                        Some(CachedEnemy {
                            meshes: meshes_mats,
                            inv_bindposes,
                            bank,
                            fx,
                        })
                    }
                    Ok(_) => None,
                    Err(e) => {
                        warn!("target {} ({asset}): {e:#}", part.name);
                        None
                    }
                },
            );
        let Some(cached) = entry.as_ref() else {
            continue;
        };
        let health = TargetHealth::from_enemy(&part.model);
        let anim_interp = health.anim_interp;
        let init_yaw = ai::yaw_from_quat(xf.rotation);
        let enemy_ai = ai::EnemyAi::for_enemy(&part.model, xf.translation, init_yaw, enemy_parts);
        let root = commands
            .spawn((
                Target {
                    name: part.name.clone(),
                    model: part.model.clone(),
                    layer,
                    ac_design_id: None,
                },
                health,
                Name::new(part.name.clone()),
                xf,
                Visibility::default(),
            ))
            .id();
        if !showcase {
            commands.entity(root).insert(enemy_ai);
        }

        // Spawn skeletal joint hierarchy for this enemy instance.
        let mut joint_entities: Vec<Entity> = Vec::with_capacity(cached.bank.rest_locals.len());
        for _ in 0..cached.bank.rest_locals.len() {
            joint_entities.push(
                commands
                    .spawn((Transform::default(), Visibility::default()))
                    .id(),
            );
        }
        for (i, &ent) in joint_entities.iter().enumerate() {
            let parent_ent = cached.bank.parents[i].map_or(root, |p| joint_entities[p]);
            commands
                .entity(ent)
                .insert((cached.bank.rest_locals[i], ChildOf(parent_ent)));
        }
        let extra_unboned = commands
            .spawn((Transform::default(), Visibility::default(), ChildOf(root)))
            .id();
        let mut skin_joints = joint_entities.clone();
        skin_joints.push(extra_unboned);

        for (mesh, mat) in &cached.meshes {
            commands.spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(mat.clone()),
                SkinnedMesh {
                    inverse_bindposes: cached.inv_bindposes.clone(),
                    joints: skin_joints.clone(),
                },
                NoFrustumCulling,
                Transform::default(),
                ChildOf(root),
            ));
        }

        let mut anim = EnemyAnim::new(cached.bank.clone(), joint_entities, init_yaw);
        anim.interp = anim_interp;
        if showcase {
            anim.play(crate::engine_trail::BOMBER_CLIP, true, 1.0, 0.0);
        }
        commands.entity(root).insert(anim);
        if let Some(fx) = cached.fx.clone() {
            commands.entity(root).insert(fx);
        } else if part.model == crate::engine_trail::BOMBER_MODEL {
            warn!("{}: e6010 TAE plumes did not load", part.model);
        }
        spawned += 1;
    }

    if missing > 0 {
        warn!("targets ({path}): {missing} textures missing");
    }
    info!("targets ({path}, {mode:?}): {spawned} spawned");
    Ok(spawned)
}

/// One assembled AC rig spawned from a full design: root entity plus its locomotion driver.
pub struct SpawnedAcRig {
    pub root: Entity,
    pub npc: Option<pose::NpcMotion>,
    /// Every spawned part-mesh entity with its assembly column (`armwep_r`, `hanger_l`, ...).
    pub parts: Vec<(&'static str, Entity)>,
}

/// Shared AC render assets. 64-player matches share the same part models, so decoding and
/// uploading one mesh/material set per player would duplicate the whole AC catalogue 63 times.
#[derive(Resource, Default)]
pub struct AcRigCache {
    /// Decompressed + parsed FLVER headers keyed by model path.
    pub flver: acvd_render::FlverCache,
    pub meshes: HashMap<(&'static str, u64, usize), Handle<Mesh>>,
    pub base_materials: HashMap<(&'static str, u64, usize, bool), Handle<StandardMaterial>>,
    pub painted_materials:
        HashMap<(&'static str, u64, usize, &'static str, u16), Handle<paint::AcPaintMaterial>>,
    pub inverse_bindposes: HashMap<u64, Handle<SkinnedMeshInverseBindposes>>,
}

fn root_places_hash(places: &[(&'static str, acvd_render::RootPlace)]) -> u64 {
    let mut h = DefaultHasher::new();
    for (name, p) in places {
        name.hash(&mut h);
        for v in p.x.iter().chain(&p.y).chain(&p.z).chain(&p.t) {
            v.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

fn binds_hash(binds: &[bevy::math::Mat4]) -> u64 {
    let mut h = DefaultHasher::new();
    for m in binds {
        for v in m.to_cols_array() {
            v.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

enum CachedMaterial {
    Base(Handle<StandardMaterial>),
    Painted(Handle<paint::AcPaintMaterial>),
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_ac_rig(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    paint_materials: &mut Assets<paint::AcPaintMaterial>,
    images: &mut Assets<Image>,
    bindposes: &mut Assets<SkinnedMeshInverseBindposes>,
    disc: &Disc,
    packs: &mut Packs,
    missing: &mut usize,
    cache: &mut AcRigCache,
    design: &AcAssemblyDesignSt,
    label: &str,
    xf: Transform,
    flat: bool,
) -> Option<SpawnedAcRig> {
    let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
    let accolor = (!flat)
        .then(|| paint::load_accolor(disc, design.coloring_id))
        .flatten();
    let mut loaded = Vec::new();
    let mut place_hashes = Vec::new();
    let mut known = vec![None; built.placements.len()];
    for (index, p) in built.placements.iter().enumerate() {
        let places = assemble::root_places(p, &built.placements, &known);
        let place_hash = root_places_hash(&places);
        match cache.flver.rigged_model(disc, p.model.path, &|root| {
            assemble::place_of(&places, root)
        }) {
            Ok((part_meshes, rig)) => {
                known[index] = Some(assemble::Stored {
                    places,
                    frames: rig.frames.clone(),
                });
                loaded.push(pose::Loaded {
                    index,
                    placement: p,
                    meshes: part_meshes,
                    rig,
                });
                place_hashes.push(place_hash);
            }
            Err(e) => warn!("{label} part {}: {e:#}", p.model.path),
        }
    }
    let rig = match pose::build(disc, &loaded) {
        Ok(r) => r,
        Err(e) => {
            warn!("{label} rig: {e:#}");
            return None;
        }
    };
    let root = commands
        .spawn((Name::new(label.to_string()), xf, Visibility::default()))
        .id();
    let (npc_motion, _, skins) = pose::spawn_npc(commands, root, rig, &loaded);
    let mut parts = Vec::new();
    for ((part_loaded, (joints, binds)), place_hash) in
        loaded.into_iter().zip(skins).zip(place_hashes)
    {
        boost::fold(commands, part_loaded.placement, &part_loaded.rig, &joints);
        let bind_key = binds_hash(&binds);
        let inverse_bindposes = cache
            .inverse_bindposes
            .entry(bind_key)
            .or_insert_with(|| bindposes.add(SkinnedMeshInverseBindposes::from(binds)))
            .clone();
        let model = part_loaded.placement.model.path;
        for (mesh_index, mesh) in part_loaded.meshes.into_iter().enumerate() {
            let painted_key = (
                model,
                place_hash,
                mesh_index,
                part_loaded.placement.column,
                design.coloring_id,
            );
            let base_key = (model, place_hash, mesh_index, flat);
            let material = match accolor.as_ref() {
                Some(col) => match cache.painted_materials.get(&painted_key).cloned() {
                    Some(h) => CachedMaterial::Painted(h),
                    None => {
                        let base = acvd_render::material(disc, &mesh, packs, images, flat, missing);
                        let painted = paint::material(
                            disc,
                            &base,
                            &mesh,
                            part_loaded.placement.column,
                            col,
                            None,
                            packs,
                            images,
                        );
                        match painted {
                            Some(painted) => {
                                let h = paint_materials.add(painted);
                                cache.painted_materials.insert(painted_key, h.clone());
                                CachedMaterial::Painted(h)
                            }
                            None => {
                                let h = materials.add(base);
                                cache.base_materials.insert(base_key, h.clone());
                                CachedMaterial::Base(h)
                            }
                        }
                    }
                },
                None => match cache.base_materials.get(&base_key).cloned() {
                    Some(h) => CachedMaterial::Base(h),
                    None => {
                        let base = acvd_render::material(disc, &mesh, packs, images, flat, missing);
                        let h = materials.add(base);
                        cache.base_materials.insert(base_key, h.clone());
                        CachedMaterial::Base(h)
                    }
                },
            };
            let mesh_key = (model, place_hash, mesh_index);
            let mesh_handle = match cache.meshes.get(&mesh_key).cloned() {
                Some(h) => h,
                None => {
                    let h = meshes.add(mesh.mesh);
                    cache.meshes.insert(mesh_key, h.clone());
                    h
                }
            };
            let mut e = commands.spawn((
                Mesh3d(mesh_handle),
                SkinnedMesh {
                    inverse_bindposes: inverse_bindposes.clone(),
                    joints: joints.clone(),
                },
                NoFrustumCulling,
                Transform::default(),
                ChildOf(root),
            ));
            parts.push((part_loaded.placement.column, e.id()));
            match material {
                CachedMaterial::Painted(h) => {
                    e.insert(MeshMaterial3d(h));
                }
                CachedMaterial::Base(h) => {
                    e.insert(MeshMaterial3d(h));
                }
            }
        }
    }
    Some(SpawnedAcRig {
        root,
        npc: npc_motion,
        parts,
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_ac_target(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    paint_materials: &mut Assets<paint::AcPaintMaterial>,
    images: &mut Assets<Image>,
    bindposes: &mut Assets<SkinnedMeshInverseBindposes>,
    disc: &Disc,
    packs: &mut Packs,
    missing: &mut usize,
    cache: &mut AcRigCache,
    part: &msb::Part,
    layer: &str,
    design_id: u16,
    xf: Transform,
    flat: bool,
) -> bool {
    let Some(design) = find_design(design_id) else {
        warn!(
            "target {} ({}): design {design_id} not found",
            part.name, part.model
        );
        return false;
    };
    let Some(rig) = spawn_ac_rig(
        commands,
        meshes,
        materials,
        paint_materials,
        images,
        bindposes,
        disc,
        packs,
        missing,
        cache,
        design,
        &part.name,
        xf,
        flat,
    ) else {
        return false;
    };
    let health = TargetHealth::from_ac(design);
    let enemy_ai = ai::EnemyAi::for_ac(
        design_id,
        design,
        xf.translation,
        ai::yaw_from_quat(xf.rotation),
    );
    commands.entity(rig.root).insert((
        Target {
            name: part.name.clone(),
            model: part.model.clone(),
            layer: layer.to_string(),
            ac_design_id: Some(design_id),
        },
        health,
        enemy_ai,
    ));
    if let Some(npc) = rig.npc {
        commands.entity(rig.root).insert(npc);
    }
    true
}

/// Steps target stagger timers and handles destruction (explosion FFX/SFX + shattered skinned
/// `_b.flv` gib physics via [`crate::debris::spawn`], or despawn for destroyed AC targets).
#[allow(clippy::too_many_arguments)]
pub fn tick(
    time: Res<Time>,
    garage: Res<crate::Garage>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut bindposes: ResMut<Assets<SkinnedMeshInverseBindposes>>,
    mut cues: ResMut<sound::Cues>,
    mut audio_sources: ResMut<Assets<AudioSource>>,
    mut targets: Query<(
        Entity,
        &Target,
        &mut TargetHealth,
        &Transform,
        Option<&ai::EnemyAi>,
    )>,
) {
    let dt = time.delta_secs();
    let mut packs = Packs::default();
    for (entity, target, mut health, xf, enemy_ai) in &mut targets {
        if health.stagger_timer > 0.0 {
            health.stagger_timer = (health.stagger_timer - dt).max(0.0);
        }
        if health.last_hit_timer > 0.0 {
            health.last_hit_timer = (health.last_hit_timer - dt).max(0.0);
        }
        if !health.just_destroyed {
            continue;
        }
        health.just_destroyed = false;
        let center = xf.translation + Vec3::Y * health.center_offset_y();
        if health.destroy_sfx > 0 {
            commands.spawn((
                sfx::Sfx::new(health.destroy_sfx),
                Transform::from_translation(center),
            ));
        }
        if !health.destroy_se.is_empty() {
            sound::cue_at(
                &mut commands,
                &mut cues,
                &mut audio_sources,
                &health.destroy_se,
                center,
            );
        }
        info!(
            "target {} ({}) destroyed at ({:.1}, {:.1}, {:.1})",
            target.name, target.model, center.x, center.y, center.z
        );

        let init_vel = enemy_ai.map_or(Vec3::ZERO, |a| a.velocity);
        // `b_apply_bullet_force` (destroy-record bit 29) pushes gibs along the killing shot.
        let impact_dir = health
            .last_hit_from
            .map(|from| (center - from).normalize_or_zero())
            .unwrap_or(Vec3::ZERO);
        if let Some(asset) = health.broken_asset.as_deref() {
            crate::debris::spawn(
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
                &mut bindposes,
                &garage.disc,
                &mut packs,
                garage.flat,
                asset,
                &target.name,
                crate::debris::DebrisKind::Enemy,
                *xf,
                init_vel,
                impact_dir,
            );
        }
        commands.entity(entity).try_despawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acvd_data::generated::ctrl::AcCtrlParam;

    #[test]
    fn parse_mode_maps_ch6000_layers_and_aliases() {
        assert_eq!(TestMode::parse("0"), TestMode::None);
        assert_eq!(TestMode::parse("none"), TestMode::None);
        assert_eq!(TestMode::parse("actest1"), TestMode::None);
        assert_eq!(TestMode::parse("1"), TestMode::Layer("actest2".into()));
        assert_eq!(TestMode::parse("light"), TestMode::Layer("actest2".into()));
        assert_eq!(TestMode::parse("2"), TestMode::Layer("actest3".into()));
        assert_eq!(TestMode::parse("mt"), TestMode::Layer("actest3".into()));
        assert_eq!(TestMode::parse("3"), TestMode::Layer("actest4".into()));
        assert_eq!(TestMode::parse("4"), TestMode::Layer("actest5".into()));
        assert_eq!(TestMode::parse("5"), TestMode::Layer("actest6".into()));
        assert_eq!(TestMode::parse("6"), TestMode::Layer("actest7".into()));
        assert_eq!(TestMode::parse("7"), TestMode::Layer("actest8".into()));
        assert_eq!(TestMode::parse("eirik"), TestMode::Layer("actest8".into()));
        assert_eq!(TestMode::parse("all"), TestMode::All);
    }

    #[test]
    fn enemy_anim_interpolation_rows_come_from_graphics_param() {
        // `enemygraphicsparam.bin +0x18` `AnimInterpolateInfoID` (0x829414c8) selects the
        // `enemyanimeinterpolationdata.bin` row; 0x8293fb20 converts its u16 frames to floats.
        let row0 = find(PARAM_ENEMYANIMEINTERPOLATIONDATA_BIN, 0)
            .expect("enemyanimeinterpolationdata row 0");
        let interp = EnemyAnimInterp::from_row(&row0.data);
        assert!((interp.to_walk - 90.0 / 60.0).abs() < 1e-6);
        assert!((interp.to_stop - 120.0 / 60.0).abs() < 1e-6);
        assert!((interp.to_turn - 120.0 / 60.0).abs() < 1e-6);
        assert!((interp.to_dash - 120.0 / 60.0).abs() < 1e-6);
        assert!((interp.fly - 120.0 / 60.0).abs() < 1e-6);
        assert!((interp.damage - 180.0 / 60.0).abs() < 1e-6);

        let atk = TargetHealth::from_enemy("e0010").anim_interp;
        assert_eq!(atk, interp, "ATK-MT uses AnimInterpolateInfoID 0");

        let snp = TargetHealth::from_enemy("e0110").anim_interp;
        assert!((snp.to_walk - 500.0 / 60.0).abs() < 1e-6);
        assert!((snp.to_stop - 650.0 / 60.0).abs() < 1e-6);
        assert!((snp.damage - 600.0 / 60.0).abs() < 1e-6);

        let ac = find_design(5011).expect("design 5011");
        assert_eq!(
            TargetHealth::from_ac(ac).anim_interp,
            EnemyAnimInterp::default()
        );
    }

    #[test]
    fn sfx_se_set_sound_category_selects_the_cue_prefix() {
        // `Sound_formatCue` 0x82b47758 / table 0x8371c688: 4 -> w%08d, 6 -> d%08d.
        let small = find(PARAM_SFXSESETPARAM_BIN, 501).expect("sfxseset row 501");
        assert_eq!(small.data.sound_category, 4);
        assert_eq!(
            sound::sfx_se_cue(small.data.sound_category, u32::from(small.data.sound_id)),
            "w00009600"
        );
        let gas = find(PARAM_SFXSESETPARAM_BIN, 510).expect("sfxseset row 510");
        assert_eq!(gas.data.sound_category, 6);
        assert_eq!(
            sound::sfx_se_cue(gas.data.sound_category, u32::from(gas.data.sound_id)),
            "d00000026"
        );
    }

    #[test]
    fn m4000_actest_targets_resolve_on_disc() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let parts =
            msb::parts(&vfs::open(&disc, "model/map/m4000/m4000_actest.msb").unwrap()).unwrap();
        assert_eq!(select(&parts, &TestMode::parse("0")).len(), 0);
        assert_eq!(select(&parts, &TestMode::parse("1")).len(), 12);
        assert_eq!(select(&parts, &TestMode::parse("2")).len(), 6);
        assert_eq!(select(&parts, &TestMode::parse("3")).len(), 1);
        assert_eq!(select(&parts, &TestMode::parse("4")).len(), 1);
        assert_eq!(select(&parts, &TestMode::parse("5")).len(), 1);
        assert_eq!(select(&parts, &TestMode::parse("6")).len(), 0);
        assert_eq!(select(&parts, &TestMode::parse("7")).len(), 1);
        assert_eq!(select(&parts, &TestMode::parse("all")).len(), 22);

        for part in select(&parts, &TestMode::All) {
            if let Some(id) = part.ac_design_id {
                let d = find_design(id).unwrap_or_else(|| panic!("missing design {id}"));
                assert!(AcCtrlParam::buildable(d), "design {id} not buildable");
                let hp = TargetHealth::from_ac(d);
                assert!(hp.ap_max > 10000.0, "AC design {id} AP {}", hp.ap_max);
                assert_eq!(hp.spheres.len(), 2);
            } else {
                let asset = enemy_asset(&part.model);
                assert!(
                    acvd_render::model(&disc, &asset).is_ok_and(|list| !list.is_empty()),
                    "enemy FLVER failed to load: {asset}"
                );
                let broken = enemy_broken_asset(&part.model);
                assert!(
                    acvd_render::model(&disc, &broken).is_ok_and(|list| !list.is_empty()),
                    "broken enemy FLVER failed to load: {broken}"
                );
                let mut hp = TargetHealth::from_enemy(&part.model);
                assert!(hp.ap_max >= 500.0, "{} AP {}", part.model, hp.ap_max);
                let (res, lethal) = hp.apply_hit(damage::DamageType::Ke, 50000.0, 2000.0);
                assert!(res.effective && lethal && hp.destroyed && hp.just_destroyed);
            }
        }
    }

    #[test]
    fn enemy_anim_banks_and_playback_work_for_all_actest_enemies() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        for (model, arch) in [
            ("e1020", ai::Archetype::Tank),
            ("e2030", ai::Archetype::Heli),
            ("e0010", ai::Archetype::AtkMt),
            ("e0110", ai::Archetype::SnpMt),
            ("e0210", ai::Archetype::DefMt),
        ] {
            let asset = enemy_asset(model);
            let (meshes, rig) =
                acvd_render::rigged_model(&disc, &asset, &|_| acvd_render::RootPlace::IDENTITY)
                    .unwrap_or_else(|e| panic!("{model} rigged_model: {e:#}"));
            assert!(!meshes.is_empty());
            let bank = EnemyAnimBank::load(&disc, model, &rig);
            assert!(
                !bank.clips.is_empty(),
                "{model} should load at least one .ani clip"
            );
            assert!(bank.clips.contains_key(&0), "{model} missing idle clip 0");

            let mut anim = EnemyAnim::new(bank.clone(), Vec::new(), 0.0);
            // Drive forward movement and verify clip advances + bone poses stay finite.
            anim.select_state(
                arch,
                Vec3::new(0.0, 0.0, -12.0),
                10.0,
                0.0,
                0,
                false,
                false,
                0.016,
            );
            for _ in 0..30 {
                anim.step(1.0 / 60.0, Some((0.5, 0.2)));
            }
            for i in 0..bank.rest_locals.len() {
                let tf = anim.sample_bone(i);
                assert!(
                    tf.translation.is_finite(),
                    "{model} bone {i} non-finite translation"
                );
                assert!(
                    tf.rotation.is_finite(),
                    "{model} bone {i} non-finite rotation"
                );
            }

            if model == "e1020" {
                assert!(bank.aim_yaw.is_some() && bank.aim_pitch.is_some());
                assert!(
                    anim.turret_yaw > 0.1,
                    "e1020 turret yaw should track player"
                );
                assert!(
                    anim.turret_pitch > 0.05,
                    "e1020 barrel pitch should track player"
                );
            }
            if model == "e2030" {
                // Verify rotor bone `pro_l` actually rotates across frames.
                let pro_l = rig
                    .bones
                    .iter()
                    .position(|b| b.name.eq_ignore_ascii_case("pro_l"))
                    .expect("e2030 pro_l rotor bone");
                let r0 = anim.sample_bone(pro_l).rotation;
                anim.step(0.1, None);
                let r1 = anim.sample_bone(pro_l).rotation;
                assert!(
                    r0.angle_between(r1) > 0.05,
                    "e2030 pro_l rotor should spin across frames"
                );
            }
        }
    }

    #[test]
    fn test_ac_npc_motion_locomotion_clips_and_core_ctrl() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = find_design(5011).expect("design 5011");
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let mut loaded = Vec::new();
        let mut known = vec![None; built.placements.len()];
        for (index, p) in built.placements.iter().enumerate() {
            let places = assemble::root_places(p, &built.placements, &known);
            let (part_meshes, rig) = acvd_render::rigged_model(&disc, p.model.path, &|root| {
                assemble::place_of(&places, root)
            })
            .unwrap();
            known[index] = Some(assemble::Stored {
                places,
                frames: rig.frames.clone(),
            });
            loaded.push(pose::Loaded {
                index,
                placement: p,
                meshes: part_meshes,
                rig,
            });
        }
        let rig = pose::build(&disc, &loaded).unwrap();
        let mut world = World::new();
        let root_ent = world.spawn_empty().id();
        let (npc_opt, _, _) = {
            let mut cmds = world.commands();
            let res = pose::spawn_npc(&mut cmds, root_ent, rig, &loaded);
            world.flush();
            res
        };
        let mut npc = npc_opt.expect("design 5011 should build NpcMotion");
        // Idle -> Walk -> Dash wheel transitions.
        npc.set_locomotion(&disc, Vec3::ZERO, 12.0, Some((0.4, 0.1)));
        assert_eq!(npc.motion.current_anim_id, 0);
        npc.set_locomotion(&disc, Vec3::new(0.0, 0.0, -8.0), 12.0, Some((0.4, 0.1)));
        assert_ne!(
            npc.motion.current_anim_id, 0,
            "walk should switch off idle clip"
        );
        npc.set_locomotion(&disc, Vec3::new(15.0, 0.0, -15.0), 12.0, Some((0.4, 0.1)));
        assert!(
            npc.motion.wheel.is_some(),
            "dash speed should engage 360 wheel"
        );
        let f_before = npc.motion.frame;
        npc.step_clock(0.2);
        assert_ne!(npc.motion.frame, f_before);
        assert!(npc.motion.core_ctrl.yaw > 0.05);
    }
}
