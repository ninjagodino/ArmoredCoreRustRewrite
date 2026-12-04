//! Deterministic fixed-step weapon, projectile, missile, blade, and bay-swap simulation.
//!
//! This module is the multiplayer-authoritative combat subset moved out of `acvd-game`:
//! - every step is exactly one 60 Hz tick (no wall clock, no `dt`),
//! - guns are resolved from the same `acvparts.bin` / `bullet/*.bin` rows the single-player code
//!   uses (`sheets/ac_part_fields.csv`, `sheets/bullet.csv`),
//! - spread is a PCG32 roll seeded by `(match_seed, tick, net_id, shot_seq)`,
//! - state references `NetId`/`ProjectileId`/`PropId`, never a Bevy `Entity`.
//!
//! `acvd-game` keeps its richer single-player presentation path; the server, the client
//! predictor, and the network visual projectiles all step the pieces here.

use acvd_data::generated::ac_unit::{AcAssemblyDesignSt, PARAM_ARMAIMCOLLATE_BIN};
use acvd_data::generated::ai::AiacWeaponChipParameter;
use acvd_data::generated::bullet::{
    BulletGlueSt, BulletLaunchEnemySt, BULLET_BULLETARISE_BIN, BULLET_BULLETBLADE_BIN,
    BULLET_BULLETENERGY_BIN, BULLET_BULLETEXPLOSION_BIN, BULLET_BULLETGLUE_BIN,
    BULLET_BULLETMISSILE_BIN, BULLET_BULLETRIGID_BIN, BULLET_BULLETSTATUSERROR_BIN,
    PARAM_BULLETHITSEPARAM_BIN, PARAM_BULLETHITSFXPARAM_BIN,
    PARAM_ENEMY_BULLET_BULLETLAUNCHENEMY_BIN,
};
use acvd_data::generated::ctrl::AcCtrlParam;
use acvd_data::generated::enemy::EnemyWeaponSt;
use acvd_data::generated::sfx::PARAM_ACWEAPONSFXPARAM_BIN;
use acvd_data::generated::sound::{WeaponsoundParamSt, PARAM_ACWEAPONSOUNDPARAM_BIN};
use acvd_data::{find, part_field};
use glam::{Quat, Vec2, Vec3};

use crate::damage::DamageType;
use crate::ids::{NetId, ProjectileId};
use crate::input::InputFrame;
use crate::motion::{BladeLaunch, BladePhase};
use crate::rng::Pcg32;
use crate::tick::{TICK_DT, TICK_HZ};
use crate::world::{pose_state, SimAc};

/// Ticks from bay-shift start (input) to the rack grab that flips the active weapon
/// (`own000100.tae` `kind=101` at frame 150; `bay.rs` `GRAB_FRAME`).
pub const BAY_SWAP_TICKS: u16 = 150;
/// Fixed simulation frames per second as `f32` (360 `DAT_82004408`).
pub const TICK_RATE: f32 = TICK_HZ as f32;
/// Speed at or above which a round is validated by hitbox-history rewind instead of forward
/// simulation (sniper rifles, rail/laser cannons; design config, not game data).
pub const FAST_PROJECTILE_MPS: f32 = 180.0;
/// Maximum hitscan reach (design config).
pub const HITSCAN_MAX_RANGE: f32 = 1000.0;
/// Range beyond `damp_range` where damage decay reaches `min_power_rate` (`0x820466cc`).
pub const MAX_DECAY_RANGE: f32 = 2000.0;
/// Tracer lifetime in seconds (design config; matches the single-player tracer).
pub const MAX_LIFE: f32 = 5.0;
/// Shoot id written when a weapon has no `acweaponsoundparam` row (`0x82891e18`).
pub const DEFAULT_SHOOT: i16 = 0x12B;
const KMH_PER_MS: f32 = 3.6;

/// `WEAPONSOUND_PARAM_ST` row for a category-10 `hit_id` (`0x82892790` loads it through
/// `ParamFile` id 0x15; `0x82891e68` copies the cue halfwords). The non-shoot cues are the
/// 16-bit `w%08d` ids: `reload`/`magazine_reload` at +0x2/+0x4, `reload_frame` at +0x6,
/// `charged` at +0xA, `fly_loop` at +0xC, `after_accel_follow` at +0x10 and `se_range_type`
/// (the CCM audible-range class) at +0x12.
pub fn weapon_sound_row(hit_id: u32) -> Option<&'static WeaponsoundParamSt> {
    find(PARAM_ACWEAPONSOUNDPARAM_BIN, hit_id).map(|row| &row.data)
}

/// Hand order used by the wire `weapon_slot` byte and the rack arrays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hand {
    #[default]
    Right = 0,
    Left = 1,
}

impl Hand {
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Broadcast weapon slot; matches the `weapons::Hand` order plus shoulder/overed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WeaponSlot {
    #[default]
    RightHand = 0,
    LeftHand = 1,
    Shoulder = 2,
    Overed = 3,
}

/// FFX / sound ids used by the client presentation layer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fx {
    pub bullet: i32,
    pub muzzle: i32,
    pub cartridge: i32,
    pub hit: i32,
    pub hit_low: i32,
    pub hit_hi: i32,
    pub after_accel: i32,
    pub delete_fx: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HitSe {
    pub low: i16,
    pub hi: i16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Skip,
    Rigid,
    Energy,
    Missile,
    Blade,
}

/// Range-decay curve packed by `0x8247d350` and evaluated by `0x8298be98`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RangeDecay {
    pub no_decay_range: f32,
    pub damp_range: f32,
    pub guarantee_rate: f32,
    pub min_power_rate: f32,
}

impl RangeDecay {
    pub fn multiplier(self, dist: f32) -> f32 {
        let g = self.guarantee_rate * 0.01;
        let m = self.min_power_rate * 0.01;
        if dist <= self.no_decay_range {
            1.0
        } else if dist < self.damp_range {
            let span = self.damp_range - self.no_decay_range;
            let t = if span <= 0.0 {
                0.0
            } else {
                ((dist - self.no_decay_range) / span).clamp(0.0, 1.0)
            };
            1.0 + (g - 1.0) * t
        } else if dist < MAX_DECAY_RANGE {
            let span = MAX_DECAY_RANGE - self.damp_range;
            let t = if span <= 0.0 {
                0.0
            } else {
                ((dist - self.damp_range) / span).clamp(0.0, 1.0)
            };
            g + (m - g) * t
        } else {
            m
        }
    }
}

/// Ballistic parameters from `bullet/bulletrigid.bin` / `bullet/bulletenergy.bin`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flight {
    pub min_speed: f32,
    pub max_speed: f32,
    pub air_cp: f32,
    pub stalled_air_cp_h: f32,
    pub stalled_air_cp_v: f32,
    pub gravity: f32,
    pub brake: f32,
    pub stall_to_vanish_frame: Option<f32>,
}

/// Missile action selected by `BulletMissileSt::StdActID` / `HeightActID` /
/// `CloseActID` / `TargetLostActID` (`MISSILE_ACTION_ID`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MissileAction {
    /// 0 現状維持 — keep the current direction.
    #[default]
    Keep,
    /// 1 通常追尾 — steer toward the target at `TraceTrunAngle`.
    Homing,
    /// 2 自律探索後追尾 — wander until the target is acquired, then home.
    SearchThenHoming,
    /// 3 追尾（水平のみ） — home in yaw only, keeping the current vertical speed.
    HomingHorizontal,
    /// 4 直進 — fly straight along the launch direction.
    Straight,
    /// 5 直進（ターゲット現在位置へ） — aim once at the target, then fly straight.
    StraightToTarget,
    /// 6 迷走 — wander on a deterministic random heading.
    Wander,
    /// 7 射撃 — fire `ShootBulletID` at `ShootInterval` frames.
    Shoot,
    /// 8 射撃（後死亡） — fire once, then disappear.
    ShootThenDie,
    /// 9 自爆 — detonate.
    SelfDestruct,
    /// 10 ターゲット周回 — orbit the target.
    Orbit,
}

impl MissileAction {
    pub fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Homing,
            2 => Self::SearchThenHoming,
            3 => Self::HomingHorizontal,
            4 => Self::Straight,
            5 => Self::StraightToTarget,
            6 => Self::Wander,
            7 => Self::Shoot,
            8 => Self::ShootThenDie,
            9 => Self::SelfDestruct,
            10 => Self::Orbit,
            _ => Self::Keep,
        }
    }

    pub fn is_homing(self) -> bool {
        matches!(
            self,
            Self::Homing | Self::SearchThenHoming | Self::HomingHorizontal | Self::Orbit
        )
    }
}

/// `MISSILE_CROWD_ID`: missile-salvo spread pattern.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MissileCrowd {
    #[default]
    None,
    Random,
    Circle,
    StraightLine,
    RandomGround,
    CircleGround,
    StraightLineGround,
}

impl MissileCrowd {
    pub fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Random,
            2 => Self::Circle,
            3 => Self::StraightLine,
            4 => Self::RandomGround,
            5 => Self::CircleGround,
            6 => Self::StraightLineGround,
            _ => Self::None,
        }
    }

    /// Ground variants keep the spread horizontal; air variants also fan vertically.
    pub fn ground(self) -> bool {
        matches!(
            self,
            Self::RandomGround | Self::CircleGround | Self::StraightLineGround
        )
    }
}

/// Sub-munition split specification from `BulletMissileSt`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MissileSplit {
    pub force_trace_frame: f32,
    pub start_frame: f32,
    pub start_dist: f32,
    pub arise_id: u32,
    pub count: u8,
    pub shoot_speed: f32,
}

/// Missile flight parameters from `bullet/bulletmissile.bin`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MissileFlight {
    pub accel: f32,
    pub air_cp: f32,
    pub before_accel_gravity: f32,
    pub after_accel_gravity: f32,
    pub brake: f32,
    pub accel_start_frame: f32,
    pub accel_end_frame: f32,
    pub act_start_frame: f32,
    pub trace_turn_deg_s: f32,
    pub min_speed: f32,
    pub max_speed: f32,
    pub hit_radius: f32,
    pub proximity_fuse_range: f32,
    pub split: Option<MissileSplit>,
    /// `bShootable` (+0x04): may be shot down by an `bInterceptable` bullet.
    pub shootable: bool,
    /// `bCanGoWater` (+0x05): passes through water instead of expiring.
    pub can_go_water: bool,
    /// `bInterceptable` (+0x07): can shoot down `bShootable` bullets.
    pub interceptable: bool,
    /// `StdActID` (+0x40): action after `ActStartFrame`.
    pub std_act: MissileAction,
    /// `bFollowBulletVel` (+0x41): orientation follows velocity before the action.
    pub follow_bullet_vel: bool,
    /// `ForceTraceFrame` (+0x42): frames after launch where trace limits are ignored.
    pub force_trace_frame: f32,
    /// `LockDist` (+0x48): auto-lock acquisition radius in metres.
    pub lock_dist: f32,
    /// `LockAng` (+0x4c): auto-lock acquisition half-angle in degrees.
    pub lock_ang_deg: f32,
    /// `TraceDist` (+0x50): maximum target range while homing, in metres.
    pub trace_dist: f32,
    /// `TraceAng` (+0x54): maximum target off-boresight angle while homing, degrees.
    pub trace_ang_deg: f32,
    /// `HeightActStartDist` (+0x60): descent (m) from launch that triggers `HeightActID`.
    pub height_act_start_dist: f32,
    /// `HeightActID` (+0x64).
    pub height_act: MissileAction,
    /// `TargetLostActID` (+0x65).
    pub target_lost_act: MissileAction,
    /// `CrowdType` (+0x67): salvo spread pattern.
    pub crowd: MissileCrowd,
    /// `GroupCtrlMinSpread` (+0x68): spread radius at zero target distance, metres.
    pub group_ctrl_min_spread: f32,
    /// `GroupCtrlMaxSpread` (+0x69): spread radius at/after `GroupCtrlSpreadDist`.
    pub group_ctrl_max_spread: f32,
    /// `GroupCtrlSpreadDist` (+0x6a): target distance where spread reaches max, metres.
    pub group_ctrl_spread_dist: f32,
    /// `HitBulletID` (+0x6c): bullet spawned alongside the impact blast.
    pub hit_bullet_id: u32,
    /// `PerfRandomRate` (+0x70): random acceleration/homing variation, 0..1.
    pub perf_random_rate: f32,
    /// `BulletWeight` (+0x74): speed-change inertia (heavier reacts slower).
    pub bullet_weight: f32,
    /// `MaxQuakeAngle` (+0x78): launch wobble amplitude, degrees.
    pub max_quake_angle_deg: f32,
    /// `LockOnce` (+0x79): require a lock before homing (`0` = free homing).
    pub lock_once: bool,
    /// `QuakeFrame` (+0x7a): launch wobble duration, frames.
    pub quake_frame: f32,
    /// `CloseActID` (+0x5c): action when the close trigger fires.
    pub close_act: MissileAction,
    /// `CloseActStartDist` (+0x58): close-trigger target range, metres.
    pub close_act_start_dist: f32,
    /// `CloseActStartFrame` (+0x5e): close-trigger minimum age, frames.
    pub close_act_start_frame: f32,
}

/// `BULLET__GLUE_ST` (`param/def/bulletglue.def`, row size 0x48) reduced to the columns the
/// glue controller reads.
///
/// 360 chain: `0x828e7f38` allocates the 0x20-byte glue controller (vtable `0x820a35e0`,
/// row pointer at controller +0x8). `0x828e8848` dispatches state 0 `0x828e8038` (attached:
/// fuse + payload), state 1 `0x828e8758` (search/fire), state 2 `0x828e8430` (wait for the
/// payload), state 3 `0x828e8218` (glue flight) and state 4 teardown `0x828e82e8`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlueSpec {
    /// `BulletID` (+0x20): payload bullet spawned by `0x828e7e80` after
    /// `BulletLaunchDelayFrame`.
    pub bullet_id: u32,
    /// `AirCP` (+0x24): drag coefficient in the state-3 flight step (`0x828e8218` ->
    /// `0x828dd2e0`).
    pub air_cp: f32,
    /// `Gravity` (+0x28): downward acceleration; `0x828e8218` converts the row value with
    /// `1/60` (`0x82004408`) before subtracting it from the flight delta.
    pub gravity: f32,
    /// `LifeTimeFrame` (+0x2c): lifetime in 60 Hz frames (state 0 writes
    /// `LifeTimeFrame * 1/60` to the owner bullet `+0x290`).
    pub life_time_frame: i32,
    /// `GluedProximityFuseRange` (+0x30): post-attach proximity fuse radius in metres.
    /// State 0 `0x828e8038` creates the fuse `0x828ef258` and arms it through
    /// `0x828ef760`, which passes `range` and `range * 0.5` (`0x8202081c`) to the physics
    /// sphere ctor `0x82b8dd58`.
    pub glued_proximity_fuse_range: f32,
    /// `SearchVolAng` (+0x34): search half-angle in degrees. `0x828e8488` multiplies it by
    /// `0x8371c0e8` (deg2rad) and copies the result to all four cone angle slots.
    pub search_vol_ang: f32,
    /// `SearchVolDist` (+0x38): search distance in metres, copied directly to the volume
    /// query in `0x828e8488`.
    pub search_vol_dist: f32,
    /// `BulletLaunchDelayFrame` (+0x3c): 60 Hz frames before `BulletID` spawns
    /// (`0x828e8038` compares `delay * 1/60` against the state timer).
    pub bullet_launch_delay_frame: u16,
    /// `ShootBulletID` (+0x40): child bullet fired at the searched target
    /// (`0x828e8758` passes row +0x40 to the burst ctor `0x828ddc50`).
    pub shoot_bullet_id: u32,
    /// `OnceShootCount` (+0x44): children per salvo (`0x828de0c8` loop count).
    pub once_shoot_count: u8,
    /// `ShootInterval` (+0x45): 60 Hz frames between salvos. `0x828de278` multiplies it by
    /// `1/60` (`0x82004408`); `0` writes `-1.0` (`0x82000fc8`) and fires one salvo only.
    pub shoot_interval: u8,
    /// `ShootSpeed` (+0x46): child launch speed in m/s (`0x828de0c8` reads the halfword and
    /// stores it in the shoot request).
    pub shoot_speed: f32,
}

impl GlueSpec {
    pub fn from_row(row: &BulletGlueSt) -> Self {
        Self {
            bullet_id: row.bullet_id,
            air_cp: row.air_cp,
            gravity: row.gravity,
            life_time_frame: row.life_time_frame,
            glued_proximity_fuse_range: row.glued_proximity_fuse_range,
            search_vol_ang: row.search_vol_ang,
            search_vol_dist: row.search_vol_dist,
            bullet_launch_delay_frame: row.bullet_launch_delay_frame,
            shoot_bullet_id: row.shoot_bullet_id,
            once_shoot_count: row.once_shoot_count,
            shoot_interval: row.shoot_interval,
            shoot_speed: f32::from(row.shoot_speed),
        }
    }

    /// `LifeTimeFrame` is authored in 60 Hz frames (`0x82004408` = 1/60 in state 0).
    pub fn life_seconds(&self) -> f32 {
        if self.life_time_frame > 0 {
            self.life_time_frame as f32 * TICK_DT
        } else {
            0.0
        }
    }

    /// `BulletLaunchDelayFrame` is authored in 60 Hz frames (`0x828e8038`).
    pub fn launch_delay_seconds(&self) -> f32 {
        f32::from(self.bullet_launch_delay_frame) * TICK_DT
    }

    /// `GluedProximityFuseRange` (+0x30), metres. `0` disables the fuse.
    pub fn fuse_radius(&self) -> f32 {
        self.glued_proximity_fuse_range.max(0.0)
    }

    /// `SearchVolAng` (+0x34) is a half-angle in degrees, clamped to the valid cone range.
    pub fn search_half_angle_deg(&self) -> f32 {
        self.search_vol_ang.clamp(0.0, 180.0)
    }

    /// Cosine of `SearchVolAng * 0x8371c0e8` (deg2rad), used by [`Glue::search_target`].
    pub fn search_cone_cos(&self) -> f32 {
        self.search_half_angle_deg().to_radians().cos()
    }

    /// `SearchVolDist` (+0x38), metres. `0` disables target search.
    pub fn search_range(&self) -> f32 {
        self.search_vol_dist.max(0.0)
    }

    /// `ShootInterval` (+0x45) converted by `0x828de278` to seconds. `None` when the row
    /// value is 0: the 360 code stores `-1.0` and fires a single salvo.
    pub fn shoot_interval_seconds(&self) -> Option<f32> {
        (self.shoot_interval > 0).then(|| f32::from(self.shoot_interval) * TICK_DT)
    }

    /// Children in one salvo (`OnceShootCount`, +0x44), capped to the 255-loop budget.
    pub fn salvo_count(&self) -> u8 {
        self.once_shoot_count
    }
}

/// The glue controller state selected by `0x828e8848`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GluePhase {
    /// State 3 `0x828e8218`: ballistic glue flight.
    #[default]
    Flying,
    /// State 0 `0x828e8038`: stuck to the impact point, waiting for the fuse / payload.
    Attached,
    /// State 1 `0x828e8758`: searched a target and is firing salvos.
    Burst,
    /// State 4 `0x828e82e8`: all children/effects released.
    Spent,
}

/// One deterministic output of [`Glue::step_attached`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlueStep {
    None,
    /// Spawn the `BulletID` payload (`0x828e7e80`) along `dir`.
    Payload {
        bullet_id: u32,
        dir: Vec3,
    },
    /// Fire `count` children of `bullet_id` in one salvo (`0x828de0c8`).
    Salvo {
        bullet_id: u32,
        dir: Vec3,
        count: u8,
        speed: f32,
    },
    Despawn,
}

/// Runtime glue controller (`0x828e7f38`, 0x20 bytes on 360: vtable +0x0, owner bullet
/// +0x4, row +0x8, state +0xc, state timer +0x10, payload +0x14, fuse +0x18, burst +0x1c).
#[derive(Clone, Copy, Debug)]
pub struct Glue {
    pub spec: GlueSpec,
    pub position: Vec3,
    pub velocity: Vec3,
    /// Search-cone axis (`0x828e8488` takes the owning bullet's rotation).
    pub forward: Vec3,
    pub phase: GluePhase,
    /// 60 Hz state timer (`+0x10`), reset to 0 by `0x828e7f08` when the state changes.
    pub age: f32,
    /// Remaining life in seconds (`LifeTimeFrame / 60`).
    pub life: f32,
    /// Salvo timer in seconds (`0x828de278`).
    pub burst_timer: f32,
    pub payload_spawned: bool,
}

impl Glue {
    pub fn new(spec: GlueSpec, position: Vec3, dir: Vec3, speed: f32) -> Self {
        let dir = dir.normalize_or_zero();
        let dir = if dir == Vec3::ZERO { Vec3::NEG_Z } else { dir };
        Self {
            spec,
            position,
            velocity: dir * speed.max(0.0),
            forward: dir,
            phase: GluePhase::Flying,
            age: 0.0,
            life: spec.life_seconds(),
            burst_timer: 0.0,
            payload_spawned: false,
        }
    }

    /// Builds a glue controller from a `BULLET__GLUE_ST` row id, if the id names one.
    pub fn from_bullet_id(id: u32, position: Vec3, dir: Vec3, speed: f32) -> Option<Self> {
        glue_spec_from_bullet(id).map(|spec| Self::new(spec, position, dir, speed))
    }

    /// State 3 `0x828e8218`: advance the ballistic glue flight and return the world delta.
    /// Returns `None` once the row lifetime expires.
    pub fn step_flight(&mut self, dt: f32) -> Option<Vec3> {
        if self.phase != GluePhase::Flying {
            return None;
        }
        let frames = dt * TICK_RATE;
        let speed = self.velocity.length();
        if speed > 0.0 {
            let dir = self.velocity / speed;
            let drag = (speed * self.spec.air_cp * frames).min(speed);
            self.velocity -= dir * drag;
        }
        self.velocity.y -= self.spec.gravity * frames;
        if self.velocity.length_squared() > 0.0 {
            self.forward = self.velocity.normalize_or(self.forward);
        }
        self.age += dt;
        if self.life > 0.0 {
            self.life -= dt;
            if self.life <= 0.0 {
                self.phase = GluePhase::Spent;
                return None;
            }
        }
        let delta = self.velocity * dt;
        self.position += delta;
        Some(delta)
    }

    /// Attaches the controller at an impact point and starts the state-0 timer.
    pub fn attach(&mut self, position: Vec3, forward: Vec3) {
        self.position = position;
        self.velocity = Vec3::ZERO;
        let forward = forward.normalize_or_zero();
        if forward != Vec3::ZERO {
            self.forward = forward;
        }
        self.phase = GluePhase::Attached;
        self.age = 0.0;
        self.burst_timer = 0.0;
    }

    /// Any target inside `GluedProximityFuseRange` (+0x30), metres.
    pub fn fuse_triggered_at(&self, targets: &[Vec3]) -> bool {
        let radius = self.spec.fuse_radius();
        radius > 0.0
            && targets
                .iter()
                .any(|pos| (*pos - self.position).length_squared() <= radius * radius)
    }

    /// Any target inside `GluedProximityFuseRange` (+0x30), metres.
    pub fn fuse_triggered(&self, targets: &[(crate::ids::NetId, Vec3)]) -> bool {
        let positions: Vec<Vec3> = targets.iter().map(|(_, pos)| *pos).collect();
        self.fuse_triggered_at(&positions)
    }

    /// Nearest target inside the `SearchVolAng` / `SearchVolDist` cone (`0x828e8488`).
    pub fn search_target_pos(&self, targets: &[Vec3]) -> Option<Vec3> {
        let range = self.spec.search_range();
        if range <= 0.0 {
            return None;
        }
        let cos_half = self.spec.search_cone_cos();
        let mut best: Option<(f32, Vec3)> = None;
        for pos in targets {
            let offset = *pos - self.position;
            let dist_sq = offset.length_squared();
            if dist_sq <= 0.0 || dist_sq > range * range {
                continue;
            }
            let dist = dist_sq.sqrt();
            if (offset / dist).dot(self.forward) < cos_half {
                continue;
            }
            if best.map_or(true, |(best_dist, _)| dist < best_dist) {
                best = Some((dist, *pos));
            }
        }
        best.map(|(_, pos)| pos)
    }

    /// Nearest target inside the `SearchVolAng` / `SearchVolDist` cone (`0x828e8488`).
    pub fn search_target(
        &self,
        targets: &[(crate::ids::NetId, Vec3)],
    ) -> Option<crate::ids::NetId> {
        let range = self.spec.search_range();
        if range <= 0.0 {
            return None;
        }
        let cos_half = self.spec.search_cone_cos();
        let mut best: Option<(f32, crate::ids::NetId)> = None;
        for (id, pos) in targets {
            let offset = *pos - self.position;
            let dist_sq = offset.length_squared();
            if dist_sq <= 0.0 || dist_sq > range * range {
                continue;
            }
            let dist = dist_sq.sqrt();
            if (offset / dist).dot(self.forward) < cos_half {
                continue;
            }
            if best.map_or(true, |(best_dist, _)| dist < best_dist) {
                best = Some((dist, *id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// State 0/1 `0x828e8038` / `0x828e8758`: fuse, payload delay, and salvo timing.
    /// Position-only form used by `acvd-game`, where targets are Bevy entities rather than
    /// simulation `NetId`s.
    pub fn step_attached_pos(&mut self, dt: f32, targets: &[Vec3]) -> GlueStep {
        if self.phase == GluePhase::Spent {
            return GlueStep::Despawn;
        }
        if self.life > 0.0 {
            self.life -= dt;
            if self.life <= 0.0 {
                self.phase = GluePhase::Spent;
                return GlueStep::Despawn;
            }
        }
        self.age += dt;
        match self.phase {
            GluePhase::Flying | GluePhase::Spent => GlueStep::None,
            GluePhase::Attached => {
                let fuse = self.fuse_triggered_at(targets);
                let payload_due = self.spec.bullet_id > 0
                    && !self.payload_spawned
                    && (fuse || self.age >= self.spec.launch_delay_seconds());
                if payload_due {
                    self.payload_spawned = true;
                    if !fuse && self.spec.shoot_bullet_id != 0 {
                        self.phase = GluePhase::Burst;
                        self.burst_timer = 0.0;
                    }
                    return GlueStep::Payload {
                        bullet_id: self.spec.bullet_id,
                        dir: self.forward,
                    };
                }
                if self.spec.shoot_bullet_id != 0 {
                    self.phase = GluePhase::Burst;
                    self.burst_timer = 0.0;
                    return GlueStep::None;
                }
                GlueStep::None
            }
            GluePhase::Burst => {
                if self.burst_timer > 0.0 {
                    self.burst_timer -= dt;
                    if self.burst_timer > 0.0 {
                        return GlueStep::None;
                    }
                }
                let Some(target_pos) = self.search_target_pos(targets) else {
                    return GlueStep::None;
                };
                let dir = (target_pos - self.position).normalize_or(self.forward);
                if let Some(interval) = self.spec.shoot_interval_seconds() {
                    self.burst_timer = interval;
                } else {
                    self.phase = GluePhase::Spent;
                }
                GlueStep::Salvo {
                    bullet_id: self.spec.shoot_bullet_id,
                    dir,
                    count: self.spec.salvo_count(),
                    speed: self.spec.shoot_speed,
                }
            }
        }
    }

    /// State 0/1 `0x828e8038` / `0x828e8758`: fuse, payload delay, and salvo timing.
    pub fn step_attached(&mut self, dt: f32, targets: &[(crate::ids::NetId, Vec3)]) -> GlueStep {
        let positions: Vec<Vec3> = targets.iter().map(|(_, pos)| *pos).collect();
        self.step_attached_pos(dt, &positions)
    }
}

/// Resolves the glue controller spec for a `BULLET__GLUE_ST` row id.
pub fn glue_spec_from_bullet(id: u32) -> Option<GlueSpec> {
    find(BULLET_BULLETGLUE_BIN, id).map(|row| GlueSpec::from_row(&row.data))
}

/// `BULLET_LAUNCH_ENEMY_ST` (`param/def/bulletlaunchenemy.def`, row size 0x50) reduced to
/// the three name columns that define the spawned Gene/launched enemy.
///
/// 360 chain: the enemy generator (`ENEMY_GENERATE_PARAM.ene_bullet_id` rows 6000..6200)
/// and the Gene launch path `0x8295bce8` read the row at `owner +0x58 + 0x20`; the three
/// consecutive 16-byte strings are `BehaviorName` (+0x20), `ModelName` (+0x30) and
/// `LogicName` (+0x40). `0x8295bce8` formats the entity name with `%s_Gene`
/// (`0x820b615c`) from `ModelName`, then calls the enemy spawn request `0x829952e8` ->
/// `0x829947f0` -> `0x8294ec30`, which copies them into the spawn record: name +0x44,
/// behavior +0x150, model +0x290 and logic +0x3c0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchEnemySpec {
    /// `BehaviorName` (+0x20): enemy behavior class name, one of the
    /// `EnemyCommonSt.behavior_name` tags (`auto`, `atk-mt`, `def-mt`, ...).
    pub behavior_name: &'static str,
    /// `ModelName` (+0x30): enemy model stem (`e1040`, `e0010`, ...); also feeds the
    /// `%s_Gene` entity name and the `model_ene:<model>/<model>` binder paths.
    pub model_name: &'static str,
    /// `LogicName` (+0x40): AI logic script stem (`e0010`, `e0030_gene`, `ch8_e1040`, ...);
    /// empty on the sentry `sg-*` rows, which keep the default logic.
    pub logic_name: &'static str,
}

impl LaunchEnemySpec {
    pub fn from_row(row: &BulletLaunchEnemySt) -> Self {
        Self {
            behavior_name: row.behavior_name,
            model_name: row.model_name,
            logic_name: row.logic_name,
        }
    }

    /// Entity name built by `0x8295bce8` (`0x820b615c` `%s_Gene`) from `ModelName`.
    pub fn spawn_name(&self) -> String {
        format!("{}_Gene", self.model_name)
    }

    /// Main FLVER binder (`ModelName` -> `model/ene/<m>/<m>_m.bnd.dcx|<m>.flv`). The 360
    /// model cache builds the same `model_ene:\%s\%s` path in `0x82b4dc80`/`0x82306400`.
    pub fn model_asset(&self) -> String {
        format!("model/ene/{m}/{m}_m.bnd.dcx|{m}.flv", m = self.model_name)
    }

    /// Animation binder (`model/ene/<m>/<m>_a.bnd.dcx`), the sibling of [`Self::model_asset`].
    pub fn anim_binder(&self) -> String {
        format!("model/ene/{m}/{m}_a.bnd.dcx", m = self.model_name)
    }

    /// AI logic script (`LogicName` -> `script/enemy/<logic>.lc`); on the disc
    /// `script/enemy/e0030_gene.lc` and `script/enemy/e0210_gene.lc` are the shipped stems.
    /// Empty `LogicName` keeps the enemy's default script (`None`).
    pub fn logic_script(&self) -> Option<String> {
        (!self.logic_name.is_empty()).then(|| format!("script/enemy/{}.lc", self.logic_name))
    }

    /// One enemy-create request, matching the strings `0x8294ec30` copies into the spawn
    /// record (`name` +0x44, `behavior` +0x150, `model` +0x290, `logic` +0x3c0).
    pub fn spawn_request(&self) -> LaunchEnemySpawn {
        LaunchEnemySpawn {
            spawn_name: self.spawn_name(),
            behavior_name: self.behavior_name,
            model_name: self.model_name,
            logic_name: self.logic_name,
        }
    }
}

/// The name/behavior/model/logic tuple the 360 enemy spawn record carries for a launched
/// enemy (`0x8294ec30`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchEnemySpawn {
    /// Entity name from `%s_Gene` (`0x820b615c`).
    pub spawn_name: String,
    pub behavior_name: &'static str,
    pub model_name: &'static str,
    pub logic_name: &'static str,
}

/// Resolves the launched-enemy spec for a `BULLET_LAUNCH_ENEMY_ST` row id.
pub fn launch_enemy_spec_from_bullet(id: u32) -> Option<LaunchEnemySpec> {
    find(PARAM_ENEMY_BULLET_BULLETLAUNCHENEMY_BIN, id)
        .map(|row| LaunchEnemySpec::from_row(&row.data))
}

/// `ENEMY_WEAPON_ST` (`param/def/enemyweapon.def`, row size 0x44) reduced to the columns the
/// 360 enemy weapon controller reads. The row for one slot is resolved by
/// `0x829514e0` from the attack record's weapon id; every getter below is the matching
/// 360 accessor in `0x82950300..0x82950688`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnemyWeaponSpec {
    /// `WeaponJconID` (+0x02): joint-control id of the weapon animation track (`0x82950310`).
    pub weapon_jcon_id: i16,
    /// `WeaponPolyID` (+0x04): first model/mesh id (`0x82950300`).
    pub weapon_poly_id: u16,
    /// `WeaponLockDir` (+0x06): bend the weapon toward the locked target (`0x82950348`).
    pub weapon_lock_dir: bool,
    /// `bSelfHitEnable` (+0x07): the weapon's own hit volume may hit its owner (`0x82950490`).
    pub b_self_hit_enable: bool,
    /// `EquipAnimID` (+0x08): clip played when the weapon is equipped (`0x829504e0`,
    /// default 0xcc when the row is 0).
    pub equip_anim_id: u16,
    /// `ReleaseAnimID` (+0x0a): clip played when the weapon is released (`0x82950500`,
    /// default 0xcd when the row is 0).
    pub release_anim_id: u16,
    /// `LaserSightType` (+0x0c): 0 none, 1/2 the two laser-sight behaviours (`0x82950688`).
    pub laser_sight_type: i8,
    /// `bAutoShootAfterEquip` (+0x0d): fire as soon as the equip action completes
    /// (`0x82950520`, used by `0x82969880`).
    pub b_auto_shoot_after_equip: bool,
    /// `BladeWaveHitLength` (+0x10): blade-wave hit length in metres (`0x82950468`).
    pub blade_wave_hit_length: u8,
    /// `LaserSightEnable` (+0x11): extra laser-sight enable byte (`0x82955c80` uses the type).
    pub laser_sight_enable: u8,
    /// `ShootConeAngle` (+0x12): aim acceptance cone in degrees (`0x82950b98` -> `0x82b6b2c8`).
    pub shoot_cone_angle: u16,
    /// `ShootChargeAnimId` (+0x14): charge clip id, -1 none (`0x82950388` -> `0x82942e00`).
    pub shoot_charge_anim_id: i16,
    /// `weaponNameID` (+0x16): scan/HUD name id (`0x82950658` -> `0x82b1b3c0` type 7).
    pub weapon_name_id: u8,
    /// `ShootAnimeGroupID` (+0x18): attack animation group (`0x829503b4`).
    pub shoot_anime_group_id: u16,
    /// `WeaponPolyCount` (+0x1a): mesh count for the selected poly (`0x829503f8`).
    pub weapon_poly_count: u16,
    /// `BulletSnipePosDirectionRate` (+0x1d): percent of shots that use the snipe position
    /// (`0x829505b8`, wrapped as a bool by `0x82950c18`).
    pub bullet_snipe_pos_direction_rate: u8,
    /// `BulletDir_MaxTargetPointRadius` (+0x1f): target-point scatter radius in metres
    /// (`0x82950618`, direction mode 0 in `0x8291f7c8`).
    pub bullet_dir_max_target_point_radius: u8,
    /// `BulletDir_ZeroErrorLockFrame` (+0x20): frames until the aim error reaches zero
    /// (`0x829505d8` converts to seconds with `1/60`).
    pub bullet_dir_zero_error_lock_frame: u16,
    /// `bUseAiVirtualTarget` (+0x23): use the AI virtual target instead of the raw target
    /// position (`0x82950360` -> `0x8296a908`).
    pub b_use_ai_virtual_target: bool,
    /// `ShootStiffFrame` (+0x26): per-joint firing stiffness in frames (`0x82950448`,
    /// applied by `0x8293f390` -> `0x82bf1660`).
    pub shoot_stiff_frame: u16,
    /// `bUseSnipePosFollowMode` (+0x28): enable the snipe-position follow path
    /// (`0x82950628` -> `0x829e65f8`).
    pub b_use_snipe_pos_follow_mode: bool,
    /// `ShootForceBendSideAngle` (+0x29): horizontal force-bend limit in degrees
    /// (`0x82950bc8`).
    pub shoot_force_bend_side_angle: u8,
    /// `ShootForceBendLengthAngle` (+0x2a): vertical force-bend limit in degrees
    /// (`0x82950bf0`).
    pub shoot_force_bend_length_angle: u8,
    /// `bCurvedFire` (+0x2b): curved-fire flag; slot `+0x104` (`0x8296d798`) requires an
    /// attack record of type 3.
    pub b_curved_fire: bool,
    /// `SnipePosFollowRotSpeedX` (+0x2c): yaw follow limit in degrees/frame
    /// (`0x82950638`, `0x829e6810` multiplies by `deg2rad * context scale`).
    pub snipe_pos_follow_rot_speed_x: f32,
    /// `SnipePosFollowRotSpeedY` (+0x30): pitch follow limit in degrees/frame
    /// (`0x82950648`).
    pub snipe_pos_follow_rot_speed_y: f32,
}

/// `0x8371c0e8` = `0x3c8efa35` (`PI / 180`), used by every enemy-weapon angle getter
/// (`0x82950b98`, `0x82950bc8`, `0x82950bf0`, `0x829e6810`).
pub const ENEMY_WEAPON_DEG2RAD: f32 = 0.017_453_292_384_743_69;
/// `0x82004408` = `0x3c888889` (`1 / 60`), the frame -> second scale in
/// `BulletDir_ZeroErrorLockFrame` (`0x829505d8`).
pub const ENEMY_WEAPON_FRAME_SECS: f32 = 0.016_666_667_535_901_07;

/// Bullet direction mode selected by the enemy weapon fields in the `0x8291f7c8` chain.
/// `0x8291c858` writes the integer mode ids 0 (target point), 5 (snipe position) and
/// 6 (zero-error lock); curved fire is a separate vtable slot (`0x8296d798`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnemyBulletDirMode {
    /// `BulletDir_MaxTargetPointRadius > 0` -> mode 0 (aim at a point inside the radius).
    TargetPoint,
    /// `BulletSnipePosDirectionRate > 0` -> mode 5 (snipe-position direction).
    SnipePosition,
    /// `BulletDir_ZeroErrorLockFrame > 0` -> mode 6 (error decays to zero).
    ZeroErrorLock,
    /// No direction column set but `bCurvedFire` is on -> curved missile fire
    /// (`0x8296d798` slot `+0x104`).
    Curved,
}

impl EnemyBulletDirMode {
    /// Integer mode id written by `0x8291c858`; `Curved` is not part of that chain.
    pub fn mode_id(self) -> Option<i32> {
        match self {
            Self::TargetPoint => Some(0),
            Self::SnipePosition => Some(5),
            Self::ZeroErrorLock => Some(6),
            Self::Curved => None,
        }
    }
}

impl EnemyWeaponSpec {
    /// Copies one generated `ENEMY_WEAPON_ST` row (0x44 bytes, `param/enemy/enemyweapon.bin`,
    /// `system/paramlist.xml` resource 31 / ParamFile id 0x1f).
    pub fn from_row(row: &EnemyWeaponSt) -> Self {
        Self {
            weapon_jcon_id: row.weapon_jcon_id,
            weapon_poly_id: row.weapon_poly_id,
            weapon_lock_dir: row.weapon_lock_dir != 0,
            b_self_hit_enable: row.b_self_hit_enable != 0,
            equip_anim_id: row.equip_anim_id,
            release_anim_id: row.release_anim_id,
            laser_sight_type: row.laser_sight_type,
            b_auto_shoot_after_equip: row.b_auto_shoot_after_equip != 0,
            blade_wave_hit_length: row.blade_wave_hit_length,
            laser_sight_enable: row.laser_sight_enable,
            shoot_cone_angle: row.shoot_cone_angle,
            shoot_charge_anim_id: row.shoot_charge_anim_id,
            weapon_name_id: row.weapon_name_id,
            shoot_anime_group_id: row.shoot_anime_group_id,
            weapon_poly_count: row.weapon_poly_count,
            bullet_snipe_pos_direction_rate: row.bullet_snipe_pos_direction_rate,
            bullet_dir_max_target_point_radius: row.bullet_dir_max_target_point_radius,
            bullet_dir_zero_error_lock_frame: row.bullet_dir_zero_error_lock_frame,
            b_use_ai_virtual_target: row.b_use_ai_virtual_target != 0,
            shoot_stiff_frame: row.shoot_stiff_frame,
            b_use_snipe_pos_follow_mode: row.b_use_snipe_pos_follow_mode != 0,
            shoot_force_bend_side_angle: row.shoot_force_bend_side_angle,
            shoot_force_bend_length_angle: row.shoot_force_bend_length_angle,
            b_curved_fire: row.b_curved_fire != 0,
            snipe_pos_follow_rot_speed_x: row.snipe_pos_follow_rot_speed_x,
            snipe_pos_follow_rot_speed_y: row.snipe_pos_follow_rot_speed_y,
        }
    }

    /// `0x829518a8`: base poly id plus the caller's mesh offset.
    pub fn poly_id(&self, index: u16) -> u16 {
        self.weapon_poly_id.wrapping_add(index)
    }

    /// `0x82958918`: a positive poly count selects `poly_id + count`, otherwise the mesh is
    /// `poly_id + index + 1` (weapon polies start at 1).
    pub fn mesh_id(&self, index: u16) -> u16 {
        if self.weapon_poly_count > 0 {
            self.weapon_poly_id.wrapping_add(self.weapon_poly_count)
        } else {
            self.weapon_poly_id.wrapping_add(index.wrapping_add(1))
        }
    }

    /// `0x82950b98`: `ShootConeAngle` degrees -> radians.
    pub fn cone_rad(&self) -> f32 {
        f32::from(self.shoot_cone_angle) * ENEMY_WEAPON_DEG2RAD
    }

    /// `0x82950bc8`: `ShootForceBendSideAngle` degrees -> radians.
    pub fn bend_side_rad(&self) -> f32 {
        f32::from(self.shoot_force_bend_side_angle) * ENEMY_WEAPON_DEG2RAD
    }

    /// `0x82950bf0`: `ShootForceBendLengthAngle` degrees -> radians.
    pub fn bend_length_rad(&self) -> f32 {
        f32::from(self.shoot_force_bend_length_angle) * ENEMY_WEAPON_DEG2RAD
    }

    /// `0x82950448` + `0x8293f390` (`0x82bf1660`): stiffness is authored in frames.
    pub fn stiff_frames(&self) -> f32 {
        f32::from(self.shoot_stiff_frame)
    }

    /// `0x829505d8`: lock-error frames -> seconds (`1/60`).
    pub fn zero_error_lock_seconds(&self) -> f32 {
        f32::from(self.bullet_dir_zero_error_lock_frame) * ENEMY_WEAPON_FRAME_SECS
    }

    /// `0x829505b8`: snipe-position direction rate, 0..100 percent.
    pub fn snipe_pos_direction_percent(&self) -> u8 {
        self.bullet_snipe_pos_direction_rate.min(100)
    }

    /// `0x829e6810`: per-tick yaw/pitch follow limit in radians.
    pub fn follow_rot_rad_per_frame(&self) -> Vec2 {
        Vec2::new(
            self.snipe_pos_follow_rot_speed_x.abs() * ENEMY_WEAPON_DEG2RAD,
            self.snipe_pos_follow_rot_speed_y.abs() * ENEMY_WEAPON_DEG2RAD,
        )
    }

    /// `0x82955c80`: builds the per-slot laser-sight bit mask and keeps the last type.
    /// Types 1 and 2 set a slot bit; `LaserSightEnable` is the extra enable byte.
    pub fn laser_sight_bits(specs: &[Self]) -> (u32, i8) {
        let mut mask = 0u32;
        let mut last = 0i8;
        for (slot, spec) in specs.iter().take(32).enumerate() {
            if (1..=2).contains(&spec.laser_sight_type) {
                mask |= 1 << slot;
                last = spec.laser_sight_type;
            }
        }
        (mask, last)
    }

    /// Whether any laser-sight column is set for this slot.
    pub fn laser_sight_active(&self) -> bool {
        self.laser_sight_type > 0 || self.laser_sight_enable != 0
    }

    /// Direction-mode chain from `0x8291f7c8`: target-point radius (slot `+0x7c`) ->
    /// snipe-position rate (`+0x88`) -> zero-error lock (`+0x8c`). `bCurvedFire`
    /// (`0x8296d798`, slot `+0x104`) is the fallback for curved missiles.
    pub fn bullet_dir_mode(&self) -> Option<EnemyBulletDirMode> {
        if self.bullet_dir_max_target_point_radius > 0 {
            Some(EnemyBulletDirMode::TargetPoint)
        } else if self.bullet_snipe_pos_direction_rate > 0 {
            Some(EnemyBulletDirMode::SnipePosition)
        } else if self.bullet_dir_zero_error_lock_frame > 0 {
            Some(EnemyBulletDirMode::ZeroErrorLock)
        } else if self.b_curved_fire {
            Some(EnemyBulletDirMode::Curved)
        } else {
            None
        }
    }

    /// `0x8296ab88`: with force-bend angles set, the target must lie inside the bend
    /// envelope; otherwise `0x8296a380` accepts it inside `ShootConeAngle` (radians).
    pub fn aim_within_cone(&self, forward: Vec3, target_dir: Vec3) -> bool {
        let forward = forward.normalize_or_zero();
        let target_dir = target_dir.normalize_or_zero();
        if forward == Vec3::ZERO || target_dir == Vec3::ZERO {
            return false;
        }
        let side = self.bend_side_rad();
        let length = self.bend_length_rad();
        if side > 0.0 || length > 0.0 {
            let (yaw, pitch) = relative_yaw_pitch(forward, target_dir);
            yaw.abs() <= side + 1e-5 && pitch.abs() <= length + 1e-5
        } else if self.cone_rad() > 0.0 {
            forward.dot(target_dir).clamp(-1.0, 1.0).acos() <= self.cone_rad() + 1e-5
        } else {
            // No cone and no force-bend angles: the row does not constrain the aim.
            true
        }
    }

    /// `0x8296ab88` / `0x8296a380`: clamps the aim to the force-bend side/length angles.
    /// A zero pair returns the target direction unchanged.
    pub fn bend_aim(&self, forward: Vec3, target_dir: Vec3) -> Vec3 {
        let forward = forward.normalize_or_zero();
        let target_dir = target_dir.normalize_or_zero();
        if forward == Vec3::ZERO || target_dir == Vec3::ZERO {
            return target_dir;
        }
        let side = self.bend_side_rad();
        let length = self.bend_length_rad();
        if side <= 0.0 && length <= 0.0 {
            return target_dir;
        }
        let (yaw, pitch) = relative_yaw_pitch(forward, target_dir);
        let (fy, fp) = yaw_pitch(forward);
        let yaw = fy + yaw.clamp(-side, side);
        let pitch = (fp + pitch.clamp(-length, length)).clamp(
            -std::f32::consts::FRAC_PI_2 + 1e-4,
            std::f32::consts::FRAC_PI_2 - 1e-4,
        );
        yaw_pitch_dir(yaw, pitch)
    }

    /// `0x829e6810`: step a (yaw, pitch) pair toward the target by at most the authored
    /// degrees/frame. The 360 multiplies by `deg2rad` and a context scale (`f30`);
    /// `frame_scale` carries that scale (1.0 for one fixed 60 Hz tick).
    pub fn snipe_follow_step(&self, current: Vec2, target: Vec2, frame_scale: f32) -> Vec2 {
        let step = self.follow_rot_rad_per_frame() * frame_scale;
        let delta = (target - current).clamp(-step, step);
        current + delta
    }
}

/// `AIAC_WEAPON_CHIP_PARAMETER` row ids selected by `AC_AI_PARAM_ST::wep_ctrl_lv_*`
/// (`param/acaiparam.bin`; every shipped row stores 110/210/310/410/510/610/710).
/// `MTAiWeaponState` (`0x823c7ff0`) resolves the selected row through ParamFile id 0x59
/// (`0x82330db8`, `0x8239fc28`) and copies its 0x40 bytes into each per-weapon
/// `AiWeaponCapability` slot at `+0x118` (getter `0x823c7638`).
pub const AIAC_WEAPON_CHIP_RIFLE: u32 = 110;
pub const AIAC_WEAPON_CHIP_CHARGE: u32 = 210;
pub const AIAC_WEAPON_CHIP_MISSILE: u32 = 310;
pub const AIAC_WEAPON_CHIP_RIGID_BLADE: u32 = 410;
pub const AIAC_WEAPON_CHIP_EN_BLADE: u32 = 510;
pub const AIAC_WEAPON_CHIP_LOCKABLE_SNIPE: u32 = 610;
pub const AIAC_WEAPON_CHIP_NOLOCK_SNIPE: u32 = 710;

/// One `AIAC_WEAPON_CHIP_PARAMETER` row (`airesource/AIAcWeaponChipParameter.bin`,
/// `system/paramlist.xml` resource 89 / ParamFile id 0x59) reduced to the columns the
/// 360 AI weapon controller exposes to its scripts.
///
/// Script getters: `0x8368e160` `GetFlashPanicType`, `0x8368e260` `GetNoHitRate`,
/// `0x8368e2c8` `GetNoShootTimeMin`, `0x8368e330` `GetNoShootTimeMax`,
/// `0x8368e398` `GetNoHitRadius`, `0x8368e468` `GetPurgeDist`, `0x8368e878`
/// `GetChargeRate`, `0x8368eae8` `GetSnipeCheckType`. Terminal use:
/// `script/include/OpBuilder.lua` / `DefaultMemberAI.lua`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnemyWeaponChip {
    /// `type_flash_panic` +0x01 (`GetFlashPanicType`): 0 nothing, 1 conditional call,
    /// 2 call, 3 flash-auto (`FLASH_ERROR_SHOOT_TYPE_*`, `constdefine.lua:111-114`).
    pub type_flash_panic: u8,
    /// `nohit_rate` +0x03 [0..100] (`GetNoHitRate`): percent chance that a shot is a
    /// deliberate miss (`Op_ShootNoHit`).
    pub nohit_rate: u8,
    /// `no_shoot_min` +0x18 [s] (`GetNoShootTimeMin`): minimum idle between shots.
    pub no_shoot_min: f32,
    /// `no_shoot_max` +0x1c [s] (`GetNoShootTimeMax`): maximum idle between shots;
    /// `0` skips the `Op_Nothing` wait.
    pub no_shoot_max: f32,
    /// `nohit_rad` +0x20 [m] (`GetNoHitRadius`): deliberate-miss radius passed to
    /// `CreateShootNoHit(..., radius, 99)`.
    pub nohit_rad: f32,
    /// `purge_dist` +0x24 [m] (`GetPurgeDist`): `WeaponPurge()` + `Unaim()` when the
    /// target closes inside this distance; `0` disables.
    pub purge_dist: f32,
    /// `charge_rate` +0x30 [0..100] (`GetChargeRate`): charge fraction required by
    /// `CreateShootCharge(..., chargeRate)`.
    pub charge_rate: u8,
    /// `snipe_check_type` +0x37 (`GetSnipeCheckType`): `1` requires
    /// `IsSideWeaponLosOk` before the snipe stance may aim.
    pub snipe_check_type: u8,
}

impl EnemyWeaponChip {
    /// Copies one generated `AIAC_WEAPON_CHIP_PARAMETER` row (0x40 bytes).
    pub fn from_row(row: &AiacWeaponChipParameter) -> Self {
        Self {
            type_flash_panic: row.type_flash_panic,
            nohit_rate: row.nohit_rate,
            no_shoot_min: row.no_shoot_min,
            no_shoot_max: row.no_shoot_max,
            nohit_rad: row.nohit_rad,
            purge_dist: row.purge_dist,
            charge_rate: row.charge_rate,
            snipe_check_type: row.snipe_check_type,
        }
    }

    /// `OpBuilder.lua:6-7` / `DefaultMemberAI.lua:154-158`: with `no_shoot_max > 0` the
    /// layer runs `Op_Nothing(..., no_shoot_min, no_shoot_max, 1)`. `roll` is [0, 1).
    pub fn no_shoot_wait(&self, roll: f32) -> f32 {
        if self.no_shoot_max <= 0.0 {
            return 0.0;
        }
        let lo = self.no_shoot_min.min(self.no_shoot_max);
        let hi = self.no_shoot_min.max(self.no_shoot_max);
        lo + (hi - lo) * roll.clamp(0.0, 1.0)
    }

    /// `OpBuilder.lua:9-10`: `RandomRangeInt(1,100) <= nohit_prob` -> `Op_ShootNoHit`.
    /// `roll` is the 1..=100 integer the 360 draws.
    pub fn rolls_miss(&self, roll: u32) -> bool {
        self.nohit_rate > 0 && roll.clamp(1, 100) <= u32::from(self.nohit_rate)
    }

    /// `OpBuilder.lua:55-57`: `distTarget < chip.purge_dist` -> `WeaponPurge()`.
    pub fn should_purge(&self, distance: f32) -> bool {
        self.purge_dist > 0.0 && distance < self.purge_dist
    }

    /// `DefaultMemberAI.lua:160` / `operations.lua:465-470`: the charge fraction passed
    /// to `CreateShootCharge(..., chargeRate)` as [0..1].
    pub fn required_charge(&self) -> f32 {
        f32::from(self.charge_rate.min(100)) / 100.0
    }

    /// `OpBuilder.lua:78-79`: `chip.snipeCheckType == 1` -> `IsSideWeaponLosOk`.
    pub fn requires_side_los(&self) -> bool {
        self.snipe_check_type == 1
    }
}

fn yaw_pitch(dir: Vec3) -> (f32, f32) {
    (dir.x.atan2(dir.z), dir.y.atan2(dir.x.hypot(dir.z)))
}

fn yaw_pitch_dir(yaw: f32, pitch: f32) -> Vec3 {
    let cp = pitch.cos();
    Vec3::new(yaw.sin() * cp, pitch.sin(), yaw.cos() * cp)
}

fn wrap_rad(mut a: f32) -> f32 {
    while a > std::f32::consts::PI {
        a -= std::f32::consts::TAU;
    }
    while a < -std::f32::consts::PI {
        a += std::f32::consts::TAU;
    }
    a
}

fn relative_yaw_pitch(forward: Vec3, target: Vec3) -> (f32, f32) {
    let (fy, fp) = yaw_pitch(forward);
    let (ty, tp) = yaw_pitch(target);
    (wrap_rad(ty - fy), tp - fp)
}

/// Melee blade parameters from `bullet/bulletblade.bin` and `acvparts.bin` category 10.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BladeSpec {
    pub hit_radius: f32,
    pub blade_radius: f32,
    pub max_hits: u8,
    /// `BulletBladeSt.damage_hit_count_map` (`+0x22`): distinct map objects per swing.
    pub max_map_hits: u8,
    pub decay_power: f32,
    pub decay_recoil: f32,
    /// `BulletBladeSt.b_near_hit_only` (`+0x21`): only targets within the 2.0 m near gate.
    pub near_hit_only: bool,
    pub physical: bool,
    pub infinite_ammo: bool,
}

/// Secondary AoE blast (`BULLET_ARISE_ST` -> `BULLET_EXPLOSION_ST` / `BULLET_STATUS_ERROR_ST`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImpactBlast {
    /// `BulletExplosionSt.MaxRadius` (+0x24).
    pub radius: f32,
    /// `BulletExplosionSt.InitRadius` (+0x20); the sphere starts here and grows to `radius`.
    pub init_radius: f32,
    /// `BulletExplosionSt.DamageFrame` (+0x28), in 60 Hz frames.
    pub damage_frame: f32,
    /// `BulletExplosionSt.DamageHitCount` (+0x3c); 0 = one initial hit.
    pub damage_hit_count: u8,
    /// `BulletExplosionSt.MinEffectRate` (+0x3d), percent (byte * 0.01).
    pub min_effect_rate: u8,
    /// `BulletExplosionSt.FlashRange` (+0x30), metres.
    pub flash_range: f32,
    /// `BulletExplosionSt.FlashTime` (+0x34), seconds.
    pub flash_time: f32,
    /// `BulletExplosionSt.bWireThrough` (+0x6): the damage sphere admits the wire layer.
    pub wire_through: bool,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    pub hit_fx: i32,
    pub hit_se: i16,
}

/// Solved `BulletExplosionSt` sphere radius at `tick` frames.
///
/// Proof: `0x828e7278` computes `t = clamp(elapsed / DamageFrame, 0, 1)` then returns
/// `InitRadius + (MaxRadius - InitRadius) * t` (row `+0x20`, `+0x24`, `+0x28`).
pub fn explosion_radius_at(init_radius: f32, max_radius: f32, damage_frame: f32, tick: u32) -> f32 {
    if damage_frame <= 0.0 {
        return max_radius;
    }
    let t = (tick as f32 / damage_frame.round().max(1.0)).clamp(0.0, 1.0);
    init_radius + (max_radius - init_radius) * t
}

/// Solved `BulletExplosionSt` damage multiplier at `tick` frames.
///
/// Proof: `0x828e72e0` clamps `1 - elapsed / DamageFrame` to `[0, 1]` and floors it at
/// `MinEffectRate * 0.01` (`0x820026d0` = 0.01, row `+0x3d`). The behavior-4 explosion chain
/// does not read `DamageFrameDecayRate` (+0x2c).
pub fn explosion_scale_at(damage_frame: f32, min_effect_rate: u8, tick: u32) -> f32 {
    if damage_frame <= 0.0 {
        return 1.0;
    }
    let t = (tick as f32 / damage_frame.round().max(1.0)).clamp(0.0, 1.0);
    (1.0 - t).max(min_effect_rate as f32 * 0.01)
}

/// Scheduled `(tick, damage_scale)` hits for one target of a `BulletExplosionSt`.
///
/// `DamageHitCount` is read by `0x8298fd00` (+0x3c) into the hit-sphere ctor `0x8298fea0` and
/// enforced per target by `0x829a8a28`; 0 is the single initial blast used by most rows.
pub fn explosion_hits(
    damage_frame: f32,
    damage_hit_count: u8,
    min_effect_rate: u8,
) -> Vec<(u32, f32)> {
    if damage_hit_count == 0 {
        return vec![(0, 1.0)];
    }
    let frames = if damage_frame > 0.0 {
        damage_frame.round() as u32
    } else {
        0
    };
    let hits = damage_hit_count as u32;
    (1..=hits)
        .map(|i| {
            let tick = ((frames as f32) * (i as f32 - 0.5) / hits as f32).round() as u32;
            (
                tick,
                explosion_scale_at(damage_frame, min_effect_rate, tick),
            )
        })
        .collect()
}

impl ImpactBlast {
    /// 360 `BulletExplosionSt.DamageFrame` is authored in 60 Hz frames
    /// (`DAT_82004408` = 1/60), see `0x828e8218` converting it before use.
    pub fn explosion_frames(&self) -> u32 {
        if self.damage_frame > 0.0 {
            self.damage_frame.round() as u32
        } else {
            0
        }
    }

    /// Explosion sphere radius at `tick` frames after detonation (see [`explosion_radius_at`]).
    pub fn explosion_radius_at(&self, tick: u32) -> f32 {
        explosion_radius_at(self.init_radius, self.radius, self.damage_frame, tick)
    }

    /// Damage multiplier at `tick` frames after detonation (see [`explosion_scale_at`]).
    pub fn explosion_scale_at(&self, tick: u32) -> f32 {
        explosion_scale_at(self.damage_frame, self.min_effect_rate, tick)
    }

    /// Scheduled damage applications for one target (see [`explosion_hits`]).
    pub fn explosion_hits(&self) -> Vec<(u32, f32)> {
        explosion_hits(
            self.damage_frame,
            self.damage_hit_count,
            self.min_effect_rate,
        )
    }

    /// Total damage multiplier over every scheduled hit; the single-player Bevy path applies
    /// the same 360 schedule in one hit (it has no persistent blast entity yet).
    pub fn explosion_total_scale(&self) -> f32 {
        self.explosion_hits().iter().map(|(_, scale)| scale).sum()
    }

    /// 360 collision filter for the blast sphere. `0x8298f730` starts from `0x20000000` and,
    /// when `BulletExplosionSt.bWireThrough` (+0x6) is set, ORs in `0x00100004` (the wire
    /// layer) before `0x8298e458` passes it to the world query `0x82b8d278`.
    pub fn collision_filter(&self) -> u32 {
        const BASE: u32 = 0x2000_0000;
        if self.wire_through {
            BASE | 0x0010_0004
        } else {
            BASE
        }
    }
}

/// Hand-weapon firing mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FireMode {
    #[default]
    Auto,
    PelletSpread,
    Burst,
    Charge,
}

/// Result of stepping one weapon's trigger for a tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TriggerAction {
    None,
    StartCharge,
    Fire { power_scale: f32, pellets: usize },
}

/// Authored `param/acanimparam.bin` #3 = `10.0`, read by `0x82882c90` and stored by
/// `0x82883198`/`0x82882a78` at request `+8`. The request field is a **transition**
/// parameter, not clip speed: `0x82c41d30` copies it to slot `+0x5c`, and
/// `0x82cab170` accumulates the crossfade weight until that value.
pub const WEAPON_ARM_DEPLOY_BLEND_FRAMES: f32 = 10.0;
/// Authored `param/acanimparam.bin` #4 = `80.0`, read by `0x82882cc0` and stored at
/// request `+8` by `0x82883228`. It is the stow crossfade length, not a frame step.
pub const WEAPON_ARM_STOW_BLEND_FRAMES: f32 = 80.0;
/// `base+1` (`0x82883278`) and `base+3` (`0x828832b8`) also write `10.0` to request `+8`;
/// `0x82882ad0`/`0x82882b58` use `30.0`. Those are blend/crossfade weights too.
pub const WEAPON_ARM_DEPLOYED_BLEND_FRAMES: f32 = 10.0;
pub const WEAPON_ARM_READY_BLEND_FRAMES: f32 = 10.0;
/// The actual clip advance is [`WEAPON_ARM_FRAME_STEP`] per 60 Hz tick. Proof:
/// `0x82852408` passes `dt * clip_speed(+0x68) * request_speed(+0x44)` to `0x8289a928`,
/// which advances by `delta * 60`; request `+0x44` is the builder's `f3 = 1.0`, and
/// `+0x68` initializes to `1.0` in `0x82c425f0`. The builder's `+8` (`10.0`/`80.0`)
/// never reaches that multiply.
pub const WEAPON_ARM_FRAME_STEP: f32 = 1.0;
/// Fixed simulation tick rate used by the presentation accumulator.
pub const WEAPON_ARM_TICK_HZ: f32 = 60.0;
pub const WEAPON_ARM_DEPLOY_SPEED: f32 = WEAPON_ARM_FRAME_STEP;
pub const WEAPON_ARM_STOW_SPEED: f32 = WEAPON_ARM_FRAME_STEP;
pub const WEAPON_ARM_DEPLOYED_SPEED: f32 = WEAPON_ARM_FRAME_STEP;
pub const WEAPON_ARM_READY_SPEED: f32 = WEAPON_ARM_FRAME_STEP;
/// Default used only when a part has no dumped clip length.
pub const WEAPON_ARM_CLIP_FRAMES: f32 = 300.0;
/// Ranged fire and ready clips are 60 frames; blade weapon arms have a 40-frame attack clip
/// (`am7020_a.bnd.dcx` `a00_006`) and are stepped separately by the presentation rig.
pub const WEAPON_ARM_FIRE_FRAMES: f32 = 60.0;

/// Deploy/stow clip length for a category-2 weapon-arm part.
///
/// Dumped from `am*_a.bnd.dcx` `a00_004`/`a00_005` (all four leg bases 0/10/20/30 have the
/// same length within a part):
/// - `am7110..am7140` (`a00_004`/`005`): 290 frames.
/// - `am7510..am7540`: 320 frames.
/// - every other weapon arm, including `am7020` and `am7420`: 300 frames.
///
/// The 360 clip base selector is `0x82882d28`; `0x82882fa8` adds 4/5 to it. Do not use one
/// global 300 for gameplay: a 320-frame arm would switch to `base+1` twenty frames early and
/// a 290-frame arm would hold the folded pose for ten ticks.
pub const fn weapon_arm_clip_frames(part: u16) -> f32 {
    match part {
        7110..=7140 => 290.0,
        7510..=7540 => 320.0,
        _ => WEAPON_ARM_CLIP_FRAMES,
    }
}

/// 360 `WeaponArmCtrl` phase (`0x820930e8`, `0x8289d890`, `0x8289d908`, `0x8289da68`,
/// `0x8289dab8`). The low three bits of the replicated `combat_flags` byte carry this code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WeaponArmPhase {
    /// Folded / stowed (`base + 0`).
    #[default]
    Stowed = 0,
    /// Unfolding (`base + 4`).
    Deploying = 1,
    /// Combat-ready idle (`base + 1`).
    Deployed = 2,
    /// Trigger held / aiming (`base + 3`).
    Ready = 3,
    /// Fire/recoil clip (`base + 2`).
    Firing = 4,
    /// Folding back (`base + 5`).
    Stowing = 5,
}

impl WeaponArmPhase {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Deploying,
            2 => Self::Deployed,
            3 => Self::Ready,
            4 => Self::Firing,
            5 => Self::Stowing,
            _ => Self::Stowed,
        }
    }
}

/// Authoritative transform/fire state of a built-in weapon arm. Deploy and stow advance
/// at the traced 60 Hz one-frame clip step; `busy` is the `0x8289d990` fire lockout while
/// either the `base+4` deploy or `base+5` stow clip is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponArmState {
    pub phase: WeaponArmPhase,
    pub frame: f32,
    /// Alternates the L/R FLVER muzzle (101/102 for the two primary barrels).
    pub barrel: u8,
    /// Authored `base+4` clip length (part-specific; see [`weapon_arm_clip_frames`]).
    pub deploy_frames: f32,
    /// Authored `base+5` clip length.
    pub stow_frames: f32,
}

impl Default for WeaponArmState {
    fn default() -> Self {
        Self {
            phase: WeaponArmPhase::Stowed,
            frame: 0.0,
            barrel: 0,
            deploy_frames: WEAPON_ARM_CLIP_FRAMES,
            stow_frames: WEAPON_ARM_CLIP_FRAMES,
        }
    }
}

impl WeaponArmState {
    /// State initialized with the equipped part's authored deploy/stow clip length.
    pub fn for_part(part: u16) -> Self {
        let frames = weapon_arm_clip_frames(part);
        Self {
            deploy_frames: frames,
            stow_frames: frames,
            ..Self::default()
        }
    }

    /// Overrides both transition lengths (used when the caller already loaded the clips).
    pub fn set_clip_frames(&mut self, deploy_frames: f32, stow_frames: f32) {
        self.deploy_frames = deploy_frames.max(1.0);
        self.stow_frames = stow_frames.max(1.0);
    }

    pub fn busy(&self) -> bool {
        matches!(
            self.phase,
            WeaponArmPhase::Deploying | WeaponArmPhase::Stowing
        )
    }

    /// `0x8289d990`: the built-in gun may fire only after the unfold clip has reached a
    /// combat-ready phase. Weapon arms never take the kneeling ready-position lock — firing
    /// while moving is their signature mechanic — so `stance` is intentionally ignored.
    pub fn can_fire(&self, _stance: bool) -> bool {
        !self.busy()
            && matches!(
                self.phase,
                WeaponArmPhase::Deployed | WeaponArmPhase::Ready | WeaponArmPhase::Firing
            )
    }

    /// Remaining **30 Hz** ticks for the current deploy/stow/fire transition. The wire
    /// field is a `u8`; a 300-frame clip is 5 s at the traced 60 Hz step, so 60 Hz ticks
    /// would not fit. `apply_replicated` expands these back to clip frames at 60 Hz.
    pub fn ticks_remaining(&self) -> u8 {
        let (frames, speed) = match self.phase {
            WeaponArmPhase::Deploying => (self.deploy_frames, WEAPON_ARM_DEPLOY_SPEED),
            WeaponArmPhase::Stowing => (self.stow_frames, WEAPON_ARM_STOW_SPEED),
            WeaponArmPhase::Firing => (WEAPON_ARM_FIRE_FRAMES, 1.0),
            _ => return 0,
        };
        ((frames - self.frame).max(0.0) / (speed * 2.0))
            .ceil()
            .clamp(0.0, 255.0) as u8
    }

    fn advance(&mut self, speed: f32, frames: f32, done: WeaponArmPhase) {
        self.frame += speed;
        if self.frame >= frames - 1.0 {
            self.phase = done;
            self.frame = 0.0;
        }
    }

    /// Advances one 60 Hz tick.
    ///
    /// `combat_mode` is false in Scan Mode (`0x8289d990` stows the arm). `request_toggle` is
    /// the Weapon Switch / Bay Swap rising edge: stowed -> deploy (`0x828488b8`) and
    /// ready/firing -> stow (`0x828488e0`). There is no automatic deploy; while stowed the
    /// normal hand weapons are active. `want_fire` starts the ready/aim clip and sustains it.
    /// `stance` is accepted for wire/API compatibility but never gates a weapon arm.
    pub fn step(
        &mut self,
        combat_mode: bool,
        request_toggle: bool,
        want_fire: bool,
        _stance: bool,
    ) {
        if !combat_mode {
            match self.phase {
                WeaponArmPhase::Stowed => {}
                WeaponArmPhase::Stowing => self.advance(
                    WEAPON_ARM_STOW_SPEED,
                    self.stow_frames,
                    WeaponArmPhase::Stowed,
                ),
                _ => {
                    // Enter the fold clip at frame 0; the first 60 Hz clip step is applied on
                    // the next animation update, not on the request tick.
                    self.phase = WeaponArmPhase::Stowing;
                    self.frame = 0.0;
                }
            }
            return;
        }

        if request_toggle {
            match self.phase {
                WeaponArmPhase::Stowed => {
                    self.phase = WeaponArmPhase::Deploying;
                    self.frame = 0.0;
                    return;
                }
                WeaponArmPhase::Deployed | WeaponArmPhase::Ready | WeaponArmPhase::Firing => {
                    self.phase = WeaponArmPhase::Stowing;
                    self.frame = 0.0;
                    return;
                }
                WeaponArmPhase::Deploying | WeaponArmPhase::Stowing => {}
            }
        }

        match self.phase {
            WeaponArmPhase::Stowed => {}
            WeaponArmPhase::Deploying => self.advance(
                WEAPON_ARM_DEPLOY_SPEED,
                self.deploy_frames,
                WeaponArmPhase::Deployed,
            ),
            WeaponArmPhase::Stowing => self.advance(
                WEAPON_ARM_STOW_SPEED,
                self.stow_frames,
                WeaponArmPhase::Stowed,
            ),
            WeaponArmPhase::Deployed => {
                if want_fire {
                    self.phase = WeaponArmPhase::Ready;
                    self.frame = 0.0;
                }
            }
            WeaponArmPhase::Ready => {
                if want_fire {
                    self.frame =
                        (self.frame + WEAPON_ARM_READY_SPEED).min(WEAPON_ARM_FIRE_FRAMES - 1.0);
                } else {
                    self.phase = WeaponArmPhase::Deployed;
                    self.frame = 0.0;
                }
            }
            WeaponArmPhase::Firing => {
                self.advance(1.0, WEAPON_ARM_FIRE_FRAMES, WeaponArmPhase::Deployed);
                if self.phase == WeaponArmPhase::Deployed && want_fire {
                    self.phase = WeaponArmPhase::Ready;
                }
            }
        }
    }

    /// Call after a successful shot; alternates the two primary L/R muzzle dummies.
    pub fn on_fired(&mut self) {
        self.phase = WeaponArmPhase::Firing;
        self.frame = 0.0;
        self.barrel ^= 1;
    }

    /// Restores the compact replicated phase/ticks/barrel. `ticks` are 30 Hz wire ticks;
    /// `frame` is reconstructed at the traced 60 Hz clip step.
    pub fn apply_replicated(&mut self, phase: WeaponArmPhase, ticks: u8, barrel: u8) {
        self.phase = phase;
        self.barrel = barrel & 1;
        self.frame = match phase {
            WeaponArmPhase::Deploying => {
                self.deploy_frames - f32::from(ticks) * WEAPON_ARM_DEPLOY_SPEED * 2.0
            }
            WeaponArmPhase::Stowing => {
                self.stow_frames - f32::from(ticks) * WEAPON_ARM_STOW_SPEED * 2.0
            }
            WeaponArmPhase::Firing => WEAPON_ARM_FIRE_FRAMES - f32::from(ticks) * 2.0,
            _ => 0.0,
        }
        .clamp(0.0, self.deploy_frames.max(self.stow_frames));
    }
}

/// Advances a render-rate accumulator and steps the fixed 60 Hz weapon-arm state.
///
/// `dt` is wall-clock seconds. The accumulator is capped at four ticks so a long hitch cannot
/// teleport the arm through an entire deploy, and the switch edge is allowed to start the
/// state machine immediately even when the accumulator has not reached 1.0 yet.
///
/// Returns the number of 60 Hz state steps applied.
#[allow(clippy::too_many_arguments)]
pub fn advance_weapon_arm_clock(
    state: &mut WeaponArmState,
    accum: &mut f32,
    dt: f32,
    combat_mode: bool,
    request_toggle: bool,
    want_fire: bool,
    stance: bool,
) -> u32 {
    *accum = (*accum + dt.max(0.0) * WEAPON_ARM_TICK_HZ).clamp(0.0, 4.0);
    let mut stepped = 0u32;
    while *accum >= 1.0 || (request_toggle && stepped == 0) {
        state.step(
            combat_mode,
            request_toggle && stepped == 0,
            want_fire,
            stance,
        );
        *accum = (*accum - 1.0).max(0.0);
        stepped += 1;
        if stepped >= 4 {
            break;
        }
    }
    stepped
}

/// `ARM_AIM_COLLATE.CoreMotionID` (+0x22) stance axis: the 72 rows of
/// `param/armaimcollate.bin` are named `[ATK]`, `[DEF]` and `[SNP]` in blocks of 24.
pub const ARM_AIM_STANCE_ATTACK: u8 = 1;
pub const ARM_AIM_STANCE_DEFENSE: u8 = 2;
pub const ARM_AIM_STANCE_SNIPE: u8 = 3;

/// The 360 arm-weapon aim lookup `0x823313b0`: scans `param/armaimcollate.bin` for the row
/// whose `LegsMotionID` (+0), `WeaponSize` (+1) and `CoreMotionID` (+0x22) equal the
/// arguments and returns its `AimDataID` (+0x20, `lhz r3, 0x20(r11)` at `0x8233146c`).
/// A miss returns the `-1` result of `0x82331460`, so this returns `None`.
pub fn arm_aim_data_id(legs_motion_id: u8, core_motion_id: u8, weapon_size: u8) -> Option<u16> {
    PARAM_ARMAIMCOLLATE_BIN
        .iter()
        .find(|row| {
            row.data.legs_motion_id == legs_motion_id
                && row.data.weapon_size == weapon_size
                && row.data.core_motion_id == core_motion_id
        })
        .map(|row| row.data.aim_data_id)
}

/// `ARM_AIM_COLLATE.CoreMotionID` for a weapon's live stance. Sniper rifles aim in `[SNP]`,
/// ready-position weapons hold `[DEF]`, and everything else uses `[ATK]` (the row-name
/// groups of `param/armaimcollate.bin`).
pub fn arm_aim_stance(sniper: bool, ready: bool) -> u8 {
    if sniper {
        ARM_AIM_STANCE_SNIPE
    } else if ready {
        ARM_AIM_STANCE_DEFENSE
    } else {
        ARM_AIM_STANCE_ATTACK
    }
}

/// One equipped weapon's deterministic state.
#[derive(Clone, Copy, Debug)]
pub struct Gun {
    pub remaining: u16,
    pub magazine: u16,
    pub reload_time: f32,
    pub reload_stab_factor: f32,
    pub cooldown: f32,
    pub init_speed: f32,
    pub kind: Kind,
    pub flight: Flight,
    pub missile_flight: Option<MissileFlight>,
    pub blade: Option<BladeSpec>,
    pub is_missile: bool,
    pub weapon_lock_max: u8,
    pub burst_count: u8,
    pub burst_interval: f32,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    /// `BulletAriseSt.DamagePierce` (+0x11) of the equipped weapon's `arise_id`
    /// (category-11 +0x144). `0x829c1220` stores it at wrapper +0x21,
    /// `0x8298f1f8` at spawn +0x3d, `0x8298c868` at actor +0x2c5; `0x8298c468`
    /// returns 0 when it is set, so the hit sphere skips bullet-vs-bullet
    /// collision in `0x8298aeb8` / `0x8298b5c0` / `0x8298d888`.
    pub damage_pierce: bool,
    pub en_drain: f32,
    pub decay: RangeDecay,
    pub fx: Fx,
    pub shoot: i16,
    /// `acweaponsoundparam.reload` (`+0x2`); `w%08d` cue, `<= 0` silent.
    pub reload: i16,
    /// `acweaponsoundparam.magazine_reload` (`+0x4`); used when the magazine runs dry.
    pub magazine_reload: i16,
    /// `acweaponsoundparam.reload_frame` (`+0x6`); 60 Hz frames before the reload cue.
    pub reload_frame: i16,
    /// `acweaponsoundparam.charged` (`+0xA`); emitted once when charge reaches full.
    pub charged: i16,
    /// `acweaponsoundparam.fly_loop` (`+0xC`); flight loop for projectiles/missiles.
    pub fly_loop: i16,
    /// `acweaponsoundparam.after_accel_follow` (`+0x10`); missile boost-ignition cue.
    pub after_accel_follow: i16,
    /// `acweaponsoundparam.se_range_type` (`+0x12`); CCM audible-range class (1..=4).
    pub se_range_type: u8,
    pub hit_se: HitSe,
    pub stance: bool,
    pub sniper: bool,
    /// Category-10 record byte +0x115: 1 `武器小`, 2 `武器中`, 3 `武器大`, the
    /// `ARM_AIM_COLLATE.WeaponSize` key (360 `0x823313b0` compares it at row +1).
    pub weapon_size: u8,
    /// `ARM_AIM_COLLATE` match for this gun (360 `0x823313b0`); its `AimDataID` names the
    /// `param/armweaponaiminfo.bin` pose row (`0x82331708`). 0 when no row matches.
    pub aim_data_id: u16,
    pub fire_mode: FireMode,
    pub charge_time: f32,
    pub charge_ticks: f32,
    pub burst_wait: f32,
    pub burst_remaining: u8,
    pub burst_timer: f32,
    pub trigger_held: bool,
}

impl Gun {
    pub fn is_silent(&self) -> bool {
        self.kind == Kind::Skip
    }

    /// `ARM_AIM_COLLATE.CoreMotionID` key for this gun's live stance.
    pub fn aim_stance(&self) -> u8 {
        arm_aim_stance(self.sniper, self.stance)
    }

    /// `AimDataID` of the `(legs motion, stance, weapon size)` row (360 `0x823313b0`).
    pub fn aim_data_id_for(&self, legs_motion_id: u8) -> Option<u16> {
        arm_aim_data_id(legs_motion_id, self.aim_stance(), self.weapon_size)
    }

    /// High-velocity rounds are validated against rewound hit spheres instead of forward sim.
    pub fn is_hitscan(&self) -> bool {
        self.kind != Kind::Skip && self.init_speed >= FAST_PROJECTILE_MPS
    }

    pub fn charge_fraction(&self) -> f32 {
        if self.charge_time > 0.0 {
            (self.charge_ticks / self.charge_time).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// One 60 Hz trigger tick. `can` folds in ammo, cooldown, EN, and action restrictions.
    pub fn step_trigger(&mut self, want: bool, can: bool, stance_ready: bool) -> TriggerAction {
        let was_held = self.trigger_held;
        self.trigger_held = want;
        match self.fire_mode {
            FireMode::Auto => {
                if want && can && stance_ready {
                    TriggerAction::Fire {
                        power_scale: 1.0,
                        pellets: 1,
                    }
                } else {
                    TriggerAction::None
                }
            }
            FireMode::PelletSpread => {
                if want && can && stance_ready {
                    TriggerAction::Fire {
                        power_scale: 1.0,
                        pellets: self.burst_count.max(1) as usize,
                    }
                } else {
                    TriggerAction::None
                }
            }
            FireMode::Burst => {
                if self.burst_remaining > 0 {
                    self.burst_timer = (self.burst_timer - 1.0).max(0.0);
                    if self.burst_timer <= 0.0 && self.remaining > 0 {
                        self.burst_remaining -= 1;
                        let delay = self.burst_wait.max(self.burst_interval).max(2.0);
                        self.burst_timer = delay;
                        return TriggerAction::Fire {
                            power_scale: 1.0,
                            pellets: 1,
                        };
                    }
                    return TriggerAction::None;
                }
                if want && can && stance_ready {
                    let count = self.burst_count.max(1).min(self.remaining as u8);
                    if count > 1 {
                        self.burst_remaining = count - 1;
                        self.burst_timer = self.burst_wait.max(self.burst_interval).max(2.0);
                    }
                    TriggerAction::Fire {
                        power_scale: 1.0,
                        pellets: 1,
                    }
                } else {
                    TriggerAction::None
                }
            }
            FireMode::Charge => {
                if want && can && stance_ready {
                    let started = self.charge_ticks <= 0.0;
                    self.charge_ticks = (self.charge_ticks + 1.0).min(self.charge_time.max(1.0));
                    if started {
                        TriggerAction::StartCharge
                    } else {
                        TriggerAction::None
                    }
                } else if !want && was_held && self.charge_ticks > 0.0 && can {
                    let frac = self.charge_fraction();
                    self.charge_ticks = 0.0;
                    TriggerAction::Fire {
                        power_scale: 0.5 + 0.5 * frac,
                        pellets: 1,
                    }
                } else {
                    if !want || !can {
                        self.charge_ticks = 0.0;
                    }
                    TriggerAction::None
                }
            }
        }
    }

    pub fn apply_reload_stability(&mut self, ctrl: &AcCtrlParam) {
        if self.kind != Kind::Skip && self.reload_time > 0.0 {
            let balance = if self.stance {
                ctrl.snipe_attack_balance
            } else {
                ctrl.attack_balance
            };
            let denom = ctrl.attack_stab_max_rate - 1.0;
            let mut factor = if denom.abs() > 1.0e-6 {
                let t = (self.reload_stab_factor - 1.0) / denom;
                (1.0 - t) + t * balance
            } else {
                1.0
            };
            if !self.stance {
                factor *= ctrl.arm_shoot_stability;
            }
            self.reload_time *= factor.max(0.05);
        }
    }

    /// Bay-swap and reload lockout status for the compact `AcRecord::reload` byte.
    pub fn reload_ticks(&self) -> u8 {
        self.cooldown.ceil().clamp(0.0, 255.0) as u8
    }
}

/// A shot emitted by the armament simulator.
#[derive(Clone, Copy, Debug)]
pub struct Shot {
    pub id: ProjectileId,
    pub slot: WeaponSlot,
    pub position: Vec3,
    pub dir: Vec3,
    pub target: Option<NetId>,
    pub gun: Gun,
    pub seed: u8,
    /// Weapon-arm barrel/muzzle index (alternates the two primary L/R dummies).
    pub barrel: u8,
    /// Salvo index/count for `MissileCrowd` spread (`GroupCtrl*`).
    pub group_index: u8,
    pub group_count: u8,
}

/// Output of one armament tick.
#[derive(Clone, Debug, Default)]
pub struct WeaponOutput {
    pub shots: Vec<Shot>,
    pub blades: Vec<BladeLaunch>,
    pub swap_started: [bool; 2],
    pub swap_finished: [bool; 2],
}

/// One per-AC armament: hand weapons, hanger/bay weapons, shoulder unit, and rack-swap state.
#[derive(Clone, Debug)]
pub struct Armament {
    /// Normal L/R hand weapons. These remain equipped alongside a weapon arm and are the
    /// active guns while the arm is stowed.
    pub hands: [Gun; 2],
    /// Built-in category-10 weapon of a weapon arm (`acvparts` cat-2 `+0xf4`). Silent for
    /// ordinary arms. Kept separate from `hands` because ACVD does not disable hand weapons
    /// when a weapon arm is equipped.
    pub weapon_arm_gun: Gun,
    pub bays: [Gun; 2],
    pub shoulder: Gun,
    /// `true` when the hanger/bay weapon is in the hand (the shoulder rack is empty).
    pub active_bay: [bool; 2],
    /// Remaining ticks of an active bay swap (`0` = idle).
    pub swap_ticks: [u16; 2],
    /// Queued missile/rocket salvo rounds (`Some(target)` for homing missiles).
    pub salvo: Vec<Option<NetId>>,
    pub salvo_timer: f32,
    pub salvo_index: u32,
    /// Rising-edge latch for the one-shot bay buttons.
    pub prev_bay: [bool; 2],
    pub weapon_arm: bool,
    /// Authoritative unfold/ready/fire lockout state for a built-in weapon arm.
    pub weapon_arm_state: WeaponArmState,
}

impl Default for Armament {
    fn default() -> Self {
        let silent = silent();
        Self {
            hands: [silent, silent],
            weapon_arm_gun: silent,
            bays: [silent, silent],
            shoulder: silent,
            active_bay: [false; 2],
            swap_ticks: [0; 2],
            salvo: Vec::new(),
            salvo_timer: 0.0,
            salvo_index: 0,
            prev_bay: [false; 2],
            weapon_arm: false,
            weapon_arm_state: WeaponArmState::default(),
        }
    }
}

impl Armament {
    /// Builds the armament exactly as the single-player `Armament::from_design` does.
    pub fn from_design(design: &AcAssemblyDesignSt) -> Self {
        let ctrl = AcCtrlParam::calculate(design);
        let weapon_arm = part_field(design.arms as i64, 2, "is_weapon_arm") != 0.0;
        // ACVD keeps the L/R hand weapons on a weapon-arm design. Only the hanger bays,
        // shoulder unit, and Overed Weapon are unavailable; those slots already resolve to
        // `silent()` below because the game clears them when the arms are swapped.
        let mut hands = [gun(design.armwep_r as i64), gun(design.armwep_l as i64)];
        let mut bays = if weapon_arm {
            [silent(), silent()]
        } else {
            [gun(design.hanger_r as i64), gun(design.hanger_l as i64)]
        };
        let mut shoulder = if weapon_arm {
            silent()
        } else {
            let arms_mount =
                (part_field(design.arms as i64, 2, "shoulder_mount_count").round() as u8).max(1);
            shoulder_gun(design.shoulder as i64, arms_mount)
        };
        let mut weapon_arm_gun = silent();
        if weapon_arm {
            let wid = part_field(design.arms as i64, 2, "weapon_arm_id") as i64;
            weapon_arm_gun = gun_from_category(wid, 10, 1);
            weapon_arm_gun.apply_reload_stability(&ctrl);
        }
        for g in hands
            .iter_mut()
            .chain(bays.iter_mut())
            .chain(std::iter::once(&mut shoulder))
        {
            g.apply_reload_stability(&ctrl);
        }
        let legs_motion_id = part_field(design.legs as i64, 3, "legs_motion_id") as u8;
        for g in hands.iter_mut().chain(std::iter::once(&mut weapon_arm_gun)) {
            g.aim_data_id = g.aim_data_id_for(legs_motion_id).unwrap_or(0);
        }
        Self {
            hands,
            weapon_arm_gun,
            bays,
            shoulder,
            weapon_arm,
            weapon_arm_state: WeaponArmState::for_part(design.arms as u16),
            ..Self::default()
        }
    }

    /// The gun currently in `hand` (hand slot or hanger slot when the rack is active).
    pub fn active_gun(&self, hand: usize) -> &Gun {
        if self.active_bay[hand.min(1)] {
            &self.bays[hand.min(1)]
        } else {
            &self.hands[hand.min(1)]
        }
    }

    fn active_gun_mut(&mut self, hand: usize) -> &mut Gun {
        if self.active_bay[hand.min(1)] {
            &mut self.bays[hand.min(1)]
        } else {
            &mut self.hands[hand.min(1)]
        }
    }

    pub fn swapping(&self, hand: usize) -> bool {
        self.swap_ticks[hand.min(1)] > 0
    }

    /// Compact replicated combat flags (`acvd_proto::combat_flags` layout).
    pub fn combat_flags(&self) -> u8 {
        let mut flags = 0;
        if self.active_bay[0] {
            flags |= acvd_proto::combat_flags::RIGHT_BAY_ACTIVE;
        }
        if self.active_bay[1] {
            flags |= acvd_proto::combat_flags::LEFT_BAY_ACTIVE;
        }
        if self.swapping(0) {
            flags |= acvd_proto::combat_flags::RIGHT_SWAPPING;
        }
        if self.swapping(1) {
            flags |= acvd_proto::combat_flags::LEFT_SWAPPING;
        }
        if self.weapon_arm {
            flags |= (self.weapon_arm_state.phase.code()
                << acvd_proto::combat_flags::WEAPON_ARM_PHASE_SHIFT)
                & acvd_proto::combat_flags::WEAPON_ARM_PHASE_MASK;
        }
        flags
    }

    /// Restores the compact combat flags/swap timers from an authoritative state.
    pub fn apply_combat_state(&mut self, flags: u8, swap_ticks: [u16; 2]) {
        self.active_bay[0] = flags & acvd_proto::combat_flags::RIGHT_BAY_ACTIVE != 0;
        self.active_bay[1] = flags & acvd_proto::combat_flags::LEFT_BAY_ACTIVE != 0;
        self.swap_ticks = swap_ticks;
        if self.weapon_arm {
            let phase = WeaponArmPhase::from_code(
                (flags & acvd_proto::combat_flags::WEAPON_ARM_PHASE_MASK)
                    >> acvd_proto::combat_flags::WEAPON_ARM_PHASE_SHIFT,
            );
            self.weapon_arm_state.phase = phase;
        }
    }

    /// Compact weapon-arm deploy/stow/fire lockout timer and muzzle alternation state.
    pub fn weapon_arm_ticks(&self) -> u8 {
        if self.weapon_arm {
            self.weapon_arm_state.ticks_remaining()
        } else {
            0
        }
    }

    /// Full per-slot state used by `LocalPlayerState` (prediction replays fire validation).
    pub fn write_local_state(&self, out: &mut acvd_proto::LocalPlayerState) {
        out.combat_flags = self.combat_flags();
        out.swap_ticks = self.swap_ticks;
        out.hand_ammo = [self.hands[0].remaining, self.hands[1].remaining];
        out.bay_ammo = [self.bays[0].remaining, self.bays[1].remaining];
        out.shoulder_ammo = self.shoulder.remaining;
        out.hand_cooldown = [self.hands[0].cooldown, self.hands[1].cooldown];
        out.bay_cooldown = [self.bays[0].cooldown, self.bays[1].cooldown];
        out.shoulder_cooldown = self.shoulder.cooldown;
        out.hand_charge = [self.hands[0].charge_ticks, self.hands[1].charge_ticks];
        out.bay_charge = [self.bays[0].charge_ticks, self.bays[1].charge_ticks];
        out.shoulder_charge = self.shoulder.charge_ticks;
        out.burst_remaining = [self.hands[0].burst_remaining, self.hands[1].burst_remaining];
        out.burst_timer = [self.hands[0].burst_timer, self.hands[1].burst_timer];
        out.weapon_arm_ticks = self.weapon_arm_ticks();
        out.weapon_arm_barrel = self.weapon_arm_state.barrel;
        out.weapon_arm_frame = self.weapon_arm_state.frame;
    }

    pub fn read_local_state(&mut self, state: &acvd_proto::LocalPlayerState) {
        self.apply_combat_state(state.combat_flags, state.swap_ticks);
        if self.weapon_arm {
            let phase = WeaponArmPhase::from_code(
                (state.combat_flags & acvd_proto::combat_flags::WEAPON_ARM_PHASE_MASK)
                    >> acvd_proto::combat_flags::WEAPON_ARM_PHASE_SHIFT,
            );
            self.weapon_arm_state.apply_replicated(
                phase,
                state.weapon_arm_ticks,
                state.weapon_arm_barrel,
            );
            self.weapon_arm_state.frame = state.weapon_arm_frame;
        }
        self.hands[0].remaining = state.hand_ammo[0];
        self.hands[1].remaining = state.hand_ammo[1];
        self.bays[0].remaining = state.bay_ammo[0];
        self.bays[1].remaining = state.bay_ammo[1];
        self.shoulder.remaining = state.shoulder_ammo;
        self.hands[0].cooldown = state.hand_cooldown[0];
        self.hands[1].cooldown = state.hand_cooldown[1];
        self.bays[0].cooldown = state.bay_cooldown[0];
        self.bays[1].cooldown = state.bay_cooldown[1];
        self.shoulder.cooldown = state.shoulder_cooldown;
        self.hands[0].charge_ticks = state.hand_charge[0];
        self.hands[1].charge_ticks = state.hand_charge[1];
        self.bays[0].charge_ticks = state.bay_charge[0];
        self.bays[1].charge_ticks = state.bay_charge[1];
        self.shoulder.charge_ticks = state.shoulder_charge;
        self.hands[0].burst_remaining = state.burst_remaining[0];
        self.hands[1].burst_remaining = state.burst_remaining[1];
        self.hands[0].burst_timer = state.burst_timer[0];
        self.hands[1].burst_timer = state.burst_timer[1];
    }

    /// Replaces the armament with a fresh one (respawn reload).
    pub fn replenish(&mut self, design: &AcAssemblyDesignSt) {
        *self = Self::from_design(design);
    }

    /// Steps one fixed tick with the weapon arm assumed to be in combat mode.
    #[allow(clippy::too_many_arguments)]
    pub fn step_tick(
        &mut self,
        input: &InputFrame,
        tick: u32,
        net_id: NetId,
        match_seed: u64,
        position: Vec3,
        aim_dir: Vec3,
        lock_target: NetId,
        lock_pos: Option<Vec3>,
        blocked: bool,
        en: &mut f32,
        next_projectile: &mut u32,
        shot_seq: &mut u32,
    ) -> WeaponOutput {
        self.step_tick_mode(
            input,
            tick,
            net_id,
            match_seed,
            position,
            aim_dir,
            lock_target,
            lock_pos,
            blocked,
            true,
            en,
            next_projectile,
            shot_seq,
        )
    }

    /// Steps one fixed tick of cooldowns, swaps, triggers, and salvo release.
    ///
    /// `blocked` is the action restriction (`AcActRestrictionParamSt.b_shoot == 0`): scan mode,
    /// kick, or blade. `combat_mode` is false in Scan Mode, which stows a weapon arm. `lock_pos`
    /// is the server's interest hint only; damage is never trusted from it.
    #[allow(clippy::too_many_arguments)]
    pub fn step_tick_mode(
        &mut self,
        input: &InputFrame,
        tick: u32,
        net_id: NetId,
        match_seed: u64,
        position: Vec3,
        aim_dir: Vec3,
        lock_target: NetId,
        lock_pos: Option<Vec3>,
        blocked: bool,
        combat_mode: bool,
        en: &mut f32,
        next_projectile: &mut u32,
        shot_seq: &mut u32,
    ) -> WeaponOutput {
        let mut out = WeaponOutput::default();
        let want_arm = input.fire_r || input.fire_l;
        // `am7020` is one cat-10 weapon in `hands[0]`, but the 360 blade actor and hit shape are
        // selected by the trigger that fired it: left-only presses drive the left blade chain,
        // right (and both) drive the right chain. The two-side body clip is shared.
        let weapon_arm_side = usize::from(input.fire_l && !input.fire_r);
        // A weapon-arm design has no bay carousel. Weapon Switch / Bay Swap is a single
        // toggle between "hands active, arm stowed" and "hands racked, arm active".
        let requests = [input.bay_r, input.bay_l];
        let switch_edge = (requests[0] && !self.prev_bay[0]) || (requests[1] && !self.prev_bay[1]);
        if self.weapon_arm {
            self.weapon_arm_state.step(
                combat_mode,
                switch_edge,
                want_arm,
                self.weapon_arm_gun.stance,
            );
            self.prev_bay = requests;
        }
        for gun in self
            .hands
            .iter_mut()
            .chain(std::iter::once(&mut self.weapon_arm_gun))
            .chain(self.bays.iter_mut())
            .chain(std::iter::once(&mut self.shoulder))
        {
            gun.cooldown = (gun.cooldown - 1.0).max(0.0);
        }

        // Bay/rack swap: one 150-tick carousel, flipped at the grab.
        if !self.weapon_arm {
            for side in 0..2 {
                if requests[side] && !self.prev_bay[side] && !self.swapping(side) {
                    // A rack swap needs an incoming hanger weapon; an empty bay is a no-op.
                    if self.bays[side].kind != Kind::Skip {
                        self.swap_ticks[side] = BAY_SWAP_TICKS;
                        out.swap_started[side] = true;
                    }
                }
                // The swap starts on this tick; its 150-tick carousel begins next tick.
                if self.swap_ticks[side] > 0 && !out.swap_started[side] {
                    self.swap_ticks[side] -= 1;
                    if self.swap_ticks[side] == 0 {
                        self.active_bay[side] = !self.active_bay[side];
                        out.swap_finished[side] = true;
                    }
                }
            }
            self.prev_bay = requests;
        }

        let right = aim_dir.cross(Vec3::Y).normalize_or(Vec3::X);
        let hands_active =
            !self.weapon_arm || matches!(self.weapon_arm_state.phase, WeaponArmPhase::Stowed);
        for side in 0..2 {
            if !hands_active {
                break;
            }
            let want = if side == 0 {
                input.fire_r
            } else {
                input.fire_l
            };
            if self.swapping(side) || blocked {
                // Still advance held triggers/charge decay with `want = false` so a charge cannot
                // finish while the arm is busy.
                let gun = self.active_gun_mut(side);
                let _ = gun.step_trigger(false, false, true);
                continue;
            }
            let barrel = 0;
            let gun = self.active_gun_mut(side);
            let has_ammo = gun
                .blade
                .map_or(gun.remaining > 0, |b| b.infinite_ammo || gun.remaining > 0);
            let can = !gun.is_silent() && has_ammo && gun.cooldown <= 0.0 && *en >= gun.en_drain;
            if gun.kind == Kind::Blade {
                if want && can {
                    let blade = gun.blade.unwrap_or_default();
                    let launch = BladeLaunch {
                        hand_idx: side,
                        body_action: 0,
                        physical: blade.physical,
                        target: lock_pos.map(|p| (0, p)),
                        target_valid: lock_pos.is_some(),
                        hit_radius: blade.hit_radius,
                        blade_radius: blade.blade_radius,
                        max_hits: blade.max_hits,
                        max_map_hits: blade.max_map_hits,
                        near_hit_only: blade.near_hit_only,
                        decay_power: blade.decay_power,
                        decay_recoil: blade.decay_recoil,
                        damage_type: gun.damage_type,
                        damage_power: gun.damage_power,
                        damage_recoil: gun.damage_recoil,
                        trail_fx: gun.fx.bullet,
                        hit_low_fx: gun.fx.hit_low,
                        hit_hi_fx: gun.fx.hit_hi,
                        hit_low_se: gun.hit_se.low,
                        hit_hi_se: gun.hit_se.hi,
                    };
                    out.blades.push(launch);
                    *en = (*en - gun.en_drain).max(0.0);
                    if !blade.infinite_ammo {
                        gun.remaining = gun.remaining.saturating_sub(1);
                    }
                    gun.cooldown = gun.reload_time.max(1.0);
                }
                continue;
            }
            match gun.step_trigger(want, can, true) {
                TriggerAction::None | TriggerAction::StartCharge => {}
                TriggerAction::Fire {
                    power_scale,
                    pellets,
                } => {
                    *en = (*en - gun.en_drain).max(0.0);
                    gun.remaining = gun.remaining.saturating_sub(1);
                    if gun.burst_remaining == 0 {
                        gun.cooldown = gun.reload_time.max(1.0);
                    }
                    let slot = if side == 0 {
                        WeaponSlot::RightHand
                    } else {
                        WeaponSlot::LeftHand
                    };
                    let origin = position + Vec3::Y * 4.5 + aim_dir * 1.0;
                    Self::emit_gun_shots(
                        gun,
                        slot,
                        origin,
                        aim_dir,
                        lock_target,
                        tick,
                        net_id,
                        match_seed,
                        next_projectile,
                        shot_seq,
                        power_scale,
                        pellets,
                        right,
                        barrel,
                        &mut out,
                    );
                }
            }
        }

        // Built-in weapon arm: only while deployed/ready/firing. The normal hands above are
        // locked during this phase, and firing does not require a kneeling stance.
        let arm_active = self.weapon_arm
            && matches!(
                self.weapon_arm_state.phase,
                WeaponArmPhase::Deployed | WeaponArmPhase::Ready | WeaponArmPhase::Firing
            );
        let mut wa_fired = false;
        if arm_active {
            let gun = &mut self.weapon_arm_gun;
            let has_ammo = gun
                .blade
                .map_or(gun.remaining > 0, |b| b.infinite_ammo || gun.remaining > 0);
            let can = !blocked
                && !gun.is_silent()
                && has_ammo
                && gun.cooldown <= 0.0
                && *en >= gun.en_drain;
            if gun.kind == Kind::Blade {
                if want_arm && can {
                    let blade = gun.blade.unwrap_or_default();
                    out.blades.push(BladeLaunch {
                        hand_idx: weapon_arm_side,
                        // Built-in weapon arm blade action (`0xdd` = 221), `0x82883370`.
                        body_action: 221,
                        physical: blade.physical,
                        target: lock_pos.map(|p| (0, p)),
                        target_valid: lock_pos.is_some(),
                        hit_radius: blade.hit_radius,
                        blade_radius: blade.blade_radius,
                        max_hits: blade.max_hits,
                        max_map_hits: blade.max_map_hits,
                        near_hit_only: blade.near_hit_only,
                        decay_power: blade.decay_power,
                        decay_recoil: blade.decay_recoil,
                        damage_type: gun.damage_type,
                        damage_power: gun.damage_power,
                        damage_recoil: gun.damage_recoil,
                        trail_fx: gun.fx.bullet,
                        hit_low_fx: gun.fx.hit_low,
                        hit_hi_fx: gun.fx.hit_hi,
                        hit_low_se: gun.hit_se.low,
                        hit_hi_se: gun.hit_se.hi,
                    });
                    *en = (*en - gun.en_drain).max(0.0);
                    if !blade.infinite_ammo {
                        gun.remaining = gun.remaining.saturating_sub(1);
                    }
                    gun.cooldown = gun.reload_time.max(1.0);
                    wa_fired = true;
                }
            } else {
                match gun.step_trigger(want_arm, can, true) {
                    TriggerAction::None | TriggerAction::StartCharge => {}
                    TriggerAction::Fire {
                        power_scale,
                        pellets,
                    } => {
                        *en = (*en - gun.en_drain).max(0.0);
                        gun.remaining = gun.remaining.saturating_sub(1);
                        if gun.burst_remaining == 0 {
                            gun.cooldown = gun.reload_time.max(1.0);
                        }
                        let origin = position + Vec3::Y * 4.5 + aim_dir * 1.0;
                        Self::emit_gun_shots(
                            gun,
                            WeaponSlot::RightHand,
                            origin,
                            aim_dir,
                            lock_target,
                            tick,
                            net_id,
                            match_seed,
                            next_projectile,
                            shot_seq,
                            power_scale,
                            pellets,
                            right,
                            self.weapon_arm_state.barrel,
                            &mut out,
                        );
                        wa_fired = true;
                    }
                }
            }
        }
        if wa_fired {
            self.weapon_arm_state.on_fired();
        }

        // Shoulder unit: missiles queue a salvo, everything else fires directly.
        let want_shoulder = input.fire_shoulder;
        if !blocked && !self.shoulder.is_silent() {
            let gun = &mut self.shoulder;
            let can = gun.remaining > 0 && gun.cooldown <= 0.0 && *en >= gun.en_drain;
            if self.salvo.is_empty() && want_shoulder && can {
                let burst = gun.burst_count.max(1) as usize;
                let count = if gun.is_missile {
                    burst
                } else {
                    burst.min(gun.remaining as usize)
                };
                for _ in 0..count {
                    self.salvo
                        .push(lock_target.is_some().then_some(lock_target));
                }
                if !self.salvo.is_empty() {
                    self.salvo_timer = 0.0;
                    self.salvo_index = 0;
                    gun.cooldown = gun.reload_time.max(1.0);
                }
            }
            if !self.salvo.is_empty() {
                self.salvo_timer = (self.salvo_timer - 1.0).max(0.0);
                if self.salvo_timer <= 0.0 {
                    let target = self.salvo.remove(0);
                    let gun = &mut self.shoulder;
                    let can = gun.remaining > 0 && *en >= gun.en_drain;
                    if can {
                        *en = (*en - gun.en_drain).max(0.0);
                        gun.remaining = gun.remaining.saturating_sub(1);
                        let side = if self.salvo_index % 2 == 0 { 1.0 } else { -1.0 };
                        let origin = position + Vec3::Y * 5.5 + aim_dir * 0.8;
                        let launch_dir = if gun.is_missile {
                            (aim_dir + Vec3::Y * 0.25 + right * (0.22 * side)).normalize_or(aim_dir)
                        } else {
                            aim_dir
                        };
                        let id = alloc_id(next_projectile);
                        let seed = shot_seed(match_seed, tick, net_id, *shot_seq);
                        *shot_seq = shot_seq.wrapping_add(1);
                        out.shots.push(Shot {
                            id,
                            slot: WeaponSlot::Shoulder,
                            position: origin + right * (0.6 * side),
                            dir: launch_dir,
                            target,
                            gun: *gun,
                            seed,
                            barrel: 0,
                            group_index: self.salvo_index.min(255) as u8,
                            group_count: gun.burst_count.max(1).min(255) as u8,
                        });
                    }
                    self.salvo_timer = self.shoulder.burst_interval.max(3.0);
                    self.salvo_index = self.salvo_index.wrapping_add(1);
                }
            }
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_gun_shots(
        gun: &Gun,
        slot: WeaponSlot,
        origin: Vec3,
        aim: Vec3,
        lock_target: NetId,
        tick: u32,
        net_id: NetId,
        match_seed: u64,
        next_projectile: &mut u32,
        shot_seq: &mut u32,
        power_scale: f32,
        pellets: usize,
        right: Vec3,
        barrel: u8,
        out: &mut WeaponOutput,
    ) {
        debug_assert!(!gun.is_silent());
        if gun.kind == Kind::Missile {
            let id = alloc_id(next_projectile);
            let seed = shot_seed(match_seed, tick, net_id, *shot_seq);
            *shot_seq = shot_seq.wrapping_add(1);
            let mut shot_gun = *gun;
            shot_gun.damage_power *= power_scale.clamp(0.1, 2.0);
            shot_gun.damage_recoil *= power_scale.clamp(0.1, 2.0);
            out.shots.push(Shot {
                id,
                slot,
                position: origin,
                dir: aim,
                target: lock_target.is_some().then_some(lock_target),
                gun: shot_gun,
                seed,
                barrel,
                group_index: 0,
                group_count: 1,
            });
            return;
        }
        let pellets = pellets.max(1);
        let up = right.cross(aim).normalize_or(Vec3::Y);
        let spread = if gun.stance || gun.sniper {
            0.0
        } else if pellets > 1 {
            0.04
        } else {
            0.0015
        };
        for p in 0..pellets {
            let mut rng = Pcg32::for_shot(match_seed, tick, net_id, *shot_seq);
            *shot_seq = shot_seq.wrapping_add(1);
            let az = if pellets > 1 {
                std::f32::consts::TAU * (p as f32) / (pellets as f32)
            } else {
                rng.range_f32(0.0, std::f32::consts::TAU)
            };
            let ring = if pellets > 1 {
                let jitter = rng.range_f32(-0.006, 0.006);
                (spread + jitter).max(0.0)
            } else {
                spread
            };
            let dir = if ring > 0.0 {
                (aim + (right * az.cos() + up * az.sin()) * ring).normalize_or(aim)
            } else {
                aim
            };
            let id = alloc_id(next_projectile);
            let seed = shot_seed(match_seed, tick, net_id, *shot_seq);
            let mut shot_gun = *gun;
            let scale = power_scale.clamp(0.1, 2.0);
            shot_gun.damage_power *= scale;
            shot_gun.damage_recoil *= scale;
            out.shots.push(Shot {
                id,
                slot,
                position: origin,
                dir,
                target: None,
                gun: shot_gun,
                seed,
                barrel: barrel.wrapping_add(p as u8),
                group_index: p.min(255) as u8,
                group_count: pellets.min(255) as u8,
            });
        }
    }
}

fn alloc_id(next: &mut u32) -> ProjectileId {
    let id = ProjectileId(*next);
    *next = next.wrapping_add(1);
    if *next == 0 {
        *next = 1;
    }
    id
}

fn shot_seed(match_seed: u64, tick: u32, net_id: NetId, shot_seq: u32) -> u8 {
    Pcg32::for_shot(match_seed, tick, net_id, shot_seq).next_u32() as u8
}

/// One in-flight rigid/energy projectile (fixed 60 Hz integration).
#[derive(Clone, Copy, Debug)]
pub struct Projectile {
    pub id: ProjectileId,
    pub owner: NetId,
    pub slot: WeaponSlot,
    pub position: Vec3,
    pub velocity: Vec3,
    pub flight: Flight,
    pub decay: RangeDecay,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    pub distance: f32,
    pub stall_drop: f32,
    pub stall_frames: f32,
    pub life: f32,
    pub hit: i32,
    pub hit_low: i32,
    pub hit_hi: i32,
    pub hit_se: HitSe,
    pub blast: Option<ImpactBlast>,
    pub seed: u8,
    pub age_tick: u32,
}

impl Projectile {
    pub fn from_shot(shot: &Shot, owner: NetId, tick: u32) -> Self {
        let gun = &shot.gun;
        Self {
            id: shot.id,
            owner,
            slot: shot.slot,
            position: shot.position,
            velocity: shot.dir * gun.init_speed.max(1.0),
            flight: gun.flight,
            decay: gun.decay,
            damage_type: gun.damage_type,
            damage_power: gun.damage_power,
            damage_recoil: gun.damage_recoil,
            distance: 0.0,
            stall_drop: 0.0,
            stall_frames: 0.0,
            life: MAX_LIFE,
            hit: gun.fx.hit,
            hit_low: gun.fx.hit_low,
            hit_hi: gun.fx.hit_hi,
            hit_se: gun.hit_se,
            blast: None,
            seed: shot.seed,
            age_tick: tick,
        }
    }

    /// One fixed 60 Hz step. Returns the world displacement or `None` when the round vanishes.
    pub fn step_tick(&mut self) -> Option<Vec3> {
        self.life -= TICK_DT;
        if self.life <= 0.0 {
            return None;
        }
        let stalled = self.distance > self.decay.damp_range;
        let (cp, brake) = if stalled {
            (self.flight.stalled_air_cp_h, self.flight.brake)
        } else {
            (self.flight.air_cp, 0.0)
        };
        let speed = self.velocity.length();
        if speed > 0.0 {
            let dir = self.velocity / speed;
            let drag = (speed * cp + brake).min(speed);
            self.velocity -= dir * drag;
        }
        self.velocity.y -= self.flight.gravity;
        let new_speed = self.velocity.length();
        if new_speed > 0.0 && self.flight.max_speed > 0.0 {
            let clamped = new_speed.clamp(self.flight.min_speed, self.flight.max_speed);
            self.velocity *= clamped / new_speed;
        }
        if stalled {
            if self.flight.gravity > 0.0 || self.flight.stalled_air_cp_v > 0.0 {
                self.stall_drop = (self.stall_drop + self.flight.gravity)
                    - self.stall_drop * self.flight.stalled_air_cp_v;
            }
            if let Some(vanish) = self.flight.stall_to_vanish_frame {
                self.stall_frames += 1.0;
                if self.stall_frames > vanish {
                    return None;
                }
            }
        }
        let step_vel = Vec3::new(
            self.velocity.x,
            self.velocity.y - self.stall_drop,
            self.velocity.z,
        );
        let delta = step_vel * TICK_DT;
        self.distance += delta.length();
        Some(delta)
    }

    pub fn effective_damage(&self) -> (f32, f32) {
        let mult = self.decay.multiplier(self.distance);
        (self.damage_power * mult, self.damage_recoil * mult)
    }
}

/// One in-flight homing missile (fixed 60 Hz integration).
#[derive(Clone, Copy, Debug)]
pub struct Missile {
    pub id: ProjectileId,
    pub owner: NetId,
    pub slot: WeaponSlot,
    pub position: Vec3,
    pub velocity: Vec3,
    pub flight: MissileFlight,
    pub decay: RangeDecay,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    /// Copied from the weapon's `BulletAriseSt.DamagePierce`; gates this
    /// projectile as an interceptor (`0x8298c468` returns 0 when set).
    pub damage_pierce: bool,
    pub target: Option<NetId>,
    pub age_frames: f32,
    pub ignited: bool,
    pub distance: f32,
    pub life: f32,
    pub bullet_fx: i32,
    pub hit: i32,
    pub hit_low: i32,
    pub hit_hi: i32,
    pub delete_fx: i32,
    pub after_accel_fx: i32,
    pub hit_se: HitSe,
    pub split_depth: u8,
    pub blast: Option<ImpactBlast>,
    pub seed: u8,
    /// Current `MISSILE_ACTION_ID` action.
    pub action: MissileAction,
    pub action_age: f32,
    pub action_started: bool,
    /// Launch direction kept by straight/keep actions.
    pub launch_dir: Vec3,
    /// World Y at launch; `HeightActStartDist` is measured down from here.
    pub launch_y: f32,
    /// Target acquired inside `LockDist`/`LockAng` at least once.
    pub locked_once: bool,
    /// Target was lost; `TargetLostActID` is latched.
    pub target_lost: bool,
    pub height_action_done: bool,
    pub close_action_done: bool,
    /// Deterministic `PerfRandomRate` multiplier for accel/homing.
    pub perf_scale: f32,
    /// Quake wobble remaining/total frames and rotation axis.
    pub quake_left: f32,
    pub quake_total: f32,
    pub quake_axis: Vec3,
    /// Salvo spread pattern/index.
    pub crowd: MissileCrowd,
    pub group_index: u8,
    pub group_count: u8,
    /// Sub-munitions to spawn this tick (`ShootBulletID` action).
    pub pending_fire: u8,
    pub fired: bool,
    /// Parent detonates instead of just expiring (`SelfDestruct`).
    pub detonate: bool,
}

/// Rotates `dir` toward `to` by at most `deg_s * TICK_DT` degrees.
fn turn_toward(dir: Vec3, to: Vec3, deg_s: f32) -> Vec3 {
    let dot = dir.dot(to).clamp(-1.0, 1.0);
    let ang = dot.acos();
    if ang <= 1.0e-4 {
        return dir;
    }
    let max_turn = deg_s.max(0.0).to_radians() * TICK_DT;
    let frac = (max_turn / ang).min(1.0);
    let rot = Quat::from_rotation_arc(dir, to);
    (Quat::IDENTITY.slerp(rot, frac) * dir).normalize_or(dir)
}

impl Missile {
    pub fn from_shot(shot: &Shot, owner: NetId) -> Self {
        let gun = &shot.gun;
        let flight = gun.missile_flight.unwrap_or_default();
        let max_life = ((flight.accel_end_frame + 120.0) / TICK_RATE).clamp(5.0, 14.0);
        let perf_scale = if flight.perf_random_rate > 0.0 {
            let mut rng = Pcg32::new(u64::from(shot.seed) ^ 0x50_45_52_46, 0x9E37_79B9);
            1.0 + (rng.next_f32() * 2.0 - 1.0) * flight.perf_random_rate.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let quake_total = flight.quake_frame.max(0.0);
        let quake_axis = {
            let mut rng = Pcg32::new(u64::from(shot.seed) ^ 0x51_55_41_4B, 0x85EB_CA6B);
            let axis = Vec3::new(
                rng.next_f32() * 2.0 - 1.0,
                rng.next_f32() * 2.0 - 1.0,
                rng.next_f32() * 2.0 - 1.0,
            );
            axis.normalize_or(Vec3::Y)
        };
        Self {
            id: shot.id,
            owner,
            slot: shot.slot,
            position: shot.position,
            velocity: shot.dir * gun.init_speed.max(flight.min_speed).max(10.0),
            flight,
            decay: gun.decay,
            damage_type: gun.damage_type,
            damage_power: gun.damage_power,
            damage_recoil: gun.damage_recoil,
            damage_pierce: gun.damage_pierce,
            target: shot.target,
            age_frames: 0.0,
            ignited: false,
            distance: 0.0,
            life: max_life,
            bullet_fx: gun.fx.bullet,
            hit: gun.fx.hit,
            hit_low: gun.fx.hit_low,
            hit_hi: gun.fx.hit_hi,
            delete_fx: gun.fx.delete_fx,
            after_accel_fx: gun.fx.after_accel,
            hit_se: gun.hit_se,
            split_depth: 0,
            blast: None,
            seed: shot.seed,
            action: MissileAction::Keep,
            action_age: 0.0,
            action_started: false,
            launch_dir: shot.dir,
            launch_y: shot.position.y,
            locked_once: false,
            target_lost: false,
            height_action_done: false,
            close_action_done: false,
            perf_scale,
            quake_left: quake_total,
            quake_total,
            quake_axis,
            crowd: flight.crowd,
            group_index: shot.group_index,
            group_count: shot.group_count,
            pending_fire: 0,
            fired: false,
            detonate: false,
        }
    }

    /// One fixed 60 Hz homing/boost/coast step. Returns `(delta, just_ignited)` or `None`.
    pub fn step_tick(&mut self, target_pos: Option<Vec3>) -> Option<(Vec3, bool)> {
        self.life -= TICK_DT;
        if self.life <= 0.0 {
            return None;
        }
        self.age_frames += 1.0;
        self.action_age += TICK_DT;
        let in_launch = self.age_frames < self.flight.accel_start_frame;
        let in_boost = self.age_frames >= self.flight.accel_start_frame
            && self.age_frames <= self.flight.accel_end_frame;
        let just_ignited = in_boost && !self.ignited;
        if just_ignited {
            self.ignited = true;
        }
        let mut speed = self.velocity.length();
        let mut dir = if speed > 1.0e-4 {
            self.velocity / speed
        } else {
            self.launch_dir
        };

        // `StdActID` starts at `ActStartFrame` (+0x38), replacing the launch keep.
        if !self.action_started && self.age_frames >= self.flight.act_start_frame.max(0.0) {
            self.action = self.flight.std_act;
            self.action_started = true;
            self.action_age = 0.0;
            if self.action == MissileAction::Keep {
                self.launch_dir = dir;
            }
        }

        // Target acquisition (`LockDist`/`LockAng`, 0x828ed0c8) and retention
        // (`TraceDist`/`TraceAng`, 0x828eac20) with `ForceTraceFrame` grace.
        let mut aim = None;
        let mut raw_target_dist = None;
        if let Some(tpos) = target_pos {
            let rel = tpos - self.position;
            let dist = rel.length();
            if dist > 1.0e-3 {
                raw_target_dist = Some(dist);
                let to_target = rel / dist;
                let angle = dir.angle_between(to_target);
                let acquired = self.flight.lock_dist > 0.0
                    && dist <= self.flight.lock_dist
                    && angle <= self.flight.lock_ang_deg.to_radians();
                if acquired {
                    self.locked_once = true;
                }
                let lock_ok = !self.flight.lock_once || self.locked_once;
                let trace_ok = self.flight.trace_dist > 0.0
                    && dist <= self.flight.trace_dist
                    && angle <= self.flight.trace_ang_deg.to_radians();
                let forced = self.age_frames <= self.flight.force_trace_frame;
                if lock_ok && (trace_ok || forced) {
                    aim = Some((to_target, dist));
                } else if self.action.is_homing() && !self.target_lost {
                    self.target_lost = true;
                }
            }
        } else if self.action.is_homing() {
            self.target_lost = true;
        }

        // `TargetLostActID` (+0x65) latches once.
        if self.target_lost && self.action.is_homing() {
            self.action = self.flight.target_lost_act;
            self.action_age = 0.0;
            if self.action == MissileAction::StraightToTarget {
                if let Some((to_target, _)) = aim {
                    self.launch_dir = to_target;
                }
            }
        }

        // `HeightActStartDist`/`HeightActID` (+0x60/+0x64): falling past the
        // launch height by the configured distance.
        if !self.height_action_done
            && self.flight.height_act != MissileAction::Keep
            && self.velocity.y < 0.0
            && (self.launch_y - self.position.y) >= self.flight.height_act_start_dist.max(0.0)
        {
            self.action = self.flight.height_act;
            self.action_age = 0.0;
            self.height_action_done = true;
            self.fired = false;
        }

        // `CloseActStartFrame`/`CloseActStartDist`/`CloseActID` (+0x5e/+0x58/+0x5c).
        if !self.close_action_done
            && self.flight.close_act != MissileAction::Keep
            && self.flight.close_act_start_dist > 0.0
            && self.age_frames >= self.flight.close_act_start_frame
        {
            if let Some(dist) = raw_target_dist {
                if dist <= self.flight.close_act_start_dist {
                    self.action = self.flight.close_act;
                    self.action_age = 0.0;
                    self.close_action_done = true;
                    self.fired = false;
                }
            }
        }

        // `CrowdType`/`GroupCtrlMinSpread`/`GroupCtrlMaxSpread`/`GroupCtrlSpreadDist`
        // (+0x67..+0x6b): 0x829b17a0 interpolates the salvo radius from min at
        // zero range to max at `GroupCtrlSpreadDist`; 0x829b1dc8 distributes the
        // salvo around the target.
        if let Some((to_target, dist)) = aim {
            if self.crowd != MissileCrowd::None && self.group_count > 1 {
                let (min, max) = (
                    self.flight.group_ctrl_min_spread,
                    self.flight.group_ctrl_max_spread,
                );
                let radius = if self.flight.group_ctrl_spread_dist > 0.0 {
                    let t = (dist / self.flight.group_ctrl_spread_dist).clamp(0.0, 1.0);
                    min + (max - min) * t
                } else {
                    max
                };
                let angle = match self.crowd {
                    MissileCrowd::Circle | MissileCrowd::CircleGround => {
                        std::f32::consts::TAU * f32::from(self.group_index)
                            / f32::from(self.group_count)
                    }
                    MissileCrowd::StraightLine | MissileCrowd::StraightLineGround => {
                        if self.group_index % 2 == 0 {
                            0.0
                        } else {
                            std::f32::consts::PI
                        }
                    }
                    MissileCrowd::Random | MissileCrowd::RandomGround => {
                        let mut rng =
                            Pcg32::new(u64::from(self.seed) ^ u64::from(self.group_index), 0xC0_4D);
                        rng.next_f32() * std::f32::consts::TAU
                    }
                    MissileCrowd::None => 0.0,
                };
                let right = to_target.cross(Vec3::Y).normalize_or(Vec3::X);
                let up = if self.crowd.ground() {
                    Vec3::ZERO
                } else {
                    right.cross(to_target).normalize_or(Vec3::Y)
                };
                let offset = right * (angle.cos() * radius) + up * (angle.sin() * radius);
                aim = Some(((to_target * dist + offset).normalize_or(to_target), dist));
            }
        }

        // Action steering.
        match self.action {
            MissileAction::Homing | MissileAction::SearchThenHoming => {
                if let Some((to_target, _)) = aim {
                    let steer = if self.action == MissileAction::SearchThenHoming {
                        self.locked_once
                    } else {
                        true
                    };
                    if steer {
                        dir = turn_toward(
                            dir,
                            to_target,
                            self.flight.trace_turn_deg_s * self.perf_scale,
                        );
                    }
                }
            }
            MissileAction::HomingHorizontal => {
                if let Some((to_target, _)) = aim {
                    let flat = Vec3::new(to_target.x, 0.0, to_target.z);
                    if flat.length_squared() > 1.0e-6 {
                        dir = turn_toward(
                            dir,
                            flat.normalize_or(dir),
                            self.flight.trace_turn_deg_s * self.perf_scale,
                        );
                        dir.y = (self.velocity.y / speed.max(1.0e-4)).clamp(-1.0, 1.0);
                        dir = dir.normalize_or(self.launch_dir);
                    }
                }
            }
            MissileAction::Orbit => {
                if let Some((to_target, _)) = aim {
                    let tangent = Vec3::Y.cross(to_target).normalize_or(Vec3::ZERO);
                    if tangent != Vec3::ZERO {
                        let desired = (tangent + to_target * 0.15).normalize_or(tangent);
                        dir = turn_toward(
                            dir,
                            desired,
                            self.flight.trace_turn_deg_s * self.perf_scale,
                        );
                    }
                }
            }
            MissileAction::Straight => {
                dir = self.launch_dir;
            }
            MissileAction::Keep => {
                if self.action_started || !self.flight.follow_bullet_vel {
                    dir = self.launch_dir;
                }
            }
            MissileAction::StraightToTarget => {
                if self.action_age <= TICK_DT {
                    if let Some((to_target, _)) = aim {
                        self.launch_dir = to_target;
                    }
                }
                dir = self.launch_dir;
            }
            MissileAction::Wander => {
                let phase = (self.age_frames as u32 / 30).wrapping_add(u32::from(self.seed));
                let mut rng = Pcg32::new(u64::from(phase) ^ u64::from(self.seed), 0x5EED_5EED);
                let yaw = rng.next_f32() * std::f32::consts::TAU;
                let pitch = (rng.next_f32() - 0.5) * 1.2;
                let desired = Vec3::new(
                    yaw.cos() * pitch.cos(),
                    pitch.sin(),
                    yaw.sin() * pitch.cos(),
                );
                dir = turn_toward(
                    dir,
                    desired.normalize_or(dir),
                    self.flight.trace_turn_deg_s * self.perf_scale,
                );
            }
            MissileAction::Shoot | MissileAction::ShootThenDie => {
                if !self.fired {
                    self.fired = true;
                    if let Some(split) = self.flight.split {
                        self.pending_fire = split.count.max(1);
                    }
                }
                if self.action == MissileAction::ShootThenDie && self.action_age > 0.0 {
                    self.action = MissileAction::SelfDestruct;
                }
            }
            MissileAction::SelfDestruct => {
                self.detonate = true;
                self.life = 0.0;
                return None;
            }
        }

        // `MaxQuakeAngle`/`QuakeFrame` (+0x78/+0x7a): decaying launch wobble.
        if self.quake_left > 0.0 && self.quake_total > 0.0 {
            let amp =
                self.flight.max_quake_angle_deg.to_radians() * (self.quake_left / self.quake_total);
            let phase = self.age_frames * 0.7 + f32::from(self.seed);
            let rot = Quat::from_axis_angle(self.quake_axis, amp * phase.sin());
            dir = (rot * dir).normalize_or(dir);
            self.quake_left -= 1.0;
        }

        // `bFollowBulletVel` (+0x41): before the action starts, a false flag keeps
        // the launch heading even when gravity bends the velocity.
        if !self.action_started && !self.flight.follow_bullet_vel {
            dir = self.launch_dir;
        }

        // `PerfRandomRate` scales acceleration/homing, `BulletWeight` makes speed
        // changes slower without affecting gravity.
        let weight = if self.flight.bullet_weight > 0.0 {
            self.flight.bullet_weight
        } else {
            1.0
        };
        if in_boost {
            let accel = self.flight.accel * self.perf_scale;
            let drag = speed * self.flight.air_cp;
            speed = (speed + (accel - drag) / weight).max(0.0);
            if self.flight.max_speed > 0.0 {
                speed = speed.clamp(self.flight.min_speed, self.flight.max_speed);
            }
            self.velocity = dir * speed;
        } else if in_launch {
            self.velocity = dir * speed;
            self.velocity.y -= self.flight.before_accel_gravity;
        } else {
            let drag = (speed * self.flight.air_cp + self.flight.brake).min(speed * weight);
            speed = (speed - drag / weight).max(0.0);
            self.velocity = dir * speed;
            self.velocity.y -= self.flight.after_accel_gravity;
        }
        let delta = self.velocity * TICK_DT;
        self.distance += delta.length();
        Some((delta, just_ignited))
    }

    pub fn effective_damage(&self) -> (f32, f32) {
        let mult = self.decay.multiplier(self.distance);
        (self.damage_power * mult, self.damage_recoil * mult)
    }
}

#[cfg(test)]
pub(crate) fn test_missile(
    flight: MissileFlight,
    id: u32,
    position: Vec3,
    dir: Vec3,
    target: Option<NetId>,
) -> Missile {
    let mut gun = silent();
    gun.kind = Kind::Missile;
    gun.is_missile = true;
    gun.init_speed = 100.0;
    gun.missile_flight = Some(flight);
    let shot = Shot {
        id: ProjectileId(id),
        slot: WeaponSlot::Shoulder,
        position,
        dir,
        target,
        gun,
        seed: 7,
        barrel: 0,
        group_index: 0,
        group_count: 1,
    };
    Missile::from_shot(&shot, NetId(1))
}

/// Applies a melee blade swing hit window to a target AC.
pub fn blade_hits(
    ac: &SimAc,
    target_pos: Vec3,
    target_spheres: &[crate::damage::HitSphere],
) -> Option<Vec3> {
    let blade = ac.motion.blade.as_ref()?;
    if blade.phase != BladePhase::Swing {
        return None;
    }
    let forward = (Quat::from_rotation_y(ac.motion.yaw) * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
    let origin = ac.position + Vec3::Y * 4.5 + forward * 2.0;
    let reach = blade.launch.hit_radius.clamp(6.0, 35.0);
    let sweep_r = blade.launch.blade_radius.max(2.0);
    let tip = origin + forward * reach;
    for sphere in target_spheres {
        let center = target_pos + Vec3::Y * sphere.offset_y;
        if let Some((_, p, _)) =
            crate::damage::swept_sphere_hits_sphere(origin, tip, sweep_r, center, sphere.radius)
        {
            return Some(p);
        }
    }
    None
}

/// Speed x weight scaling for the Boost Charge Kick (same params as `damage::SpeedWeightScale`).
pub fn kick_scaled(ac: &SimAc) -> (f32, f32) {
    let horiz_kmh = Vec3::new(ac.motion.velocity.x, 0.0, ac.motion.velocity.z).length()
        * TICK_RATE
        * KMH_PER_MS;
    crate::damage::SpeedWeightScale::kick().scale(
        ac.stats.ctrl.kick_power,
        ac.stats.ctrl.kick_recoil,
        horiz_kmh,
        ac.stats.ctrl.total_weight,
    )
}

/// Physical blade power/recoil scaling.
pub fn blade_scaled(ac: &SimAc, power: f32, recoil: f32, physical: bool) -> (f32, f32) {
    if !physical {
        return (power, recoil);
    }
    let horiz_kmh = Vec3::new(ac.motion.velocity.x, 0.0, ac.motion.velocity.z).length()
        * TICK_RATE
        * KMH_PER_MS;
    crate::damage::SpeedWeightScale::physical_blade().scale(
        power,
        recoil,
        horiz_kmh,
        ac.stats.ctrl.total_weight,
    )
}

fn silent() -> Gun {
    Gun {
        remaining: 0,
        magazine: 0,
        reload_time: 0.0,
        reload_stab_factor: 1.0,
        cooldown: 0.0,
        init_speed: 0.0,
        kind: Kind::Skip,
        flight: Flight::default(),
        missile_flight: None,
        blade: None,
        is_missile: false,
        weapon_lock_max: 0,
        burst_count: 1,
        burst_interval: 0.0,
        damage_type: DamageType::Ke,
        damage_power: 0.0,
        damage_recoil: 0.0,
        damage_pierce: false,
        en_drain: 0.0,
        decay: RangeDecay::default(),
        fx: Fx::default(),
        shoot: 0,
        reload: 0,
        magazine_reload: 0,
        reload_frame: 0,
        charged: 0,
        fly_loop: 0,
        after_accel_follow: 0,
        se_range_type: 0,
        hit_se: HitSe::default(),
        stance: false,
        sniper: false,
        weapon_size: 0,
        aim_data_id: 0,
        fire_mode: FireMode::Auto,
        charge_time: 0.0,
        charge_ticks: 0.0,
        burst_wait: 0.0,
        burst_remaining: 0,
        burst_timer: 0.0,
        trigger_held: false,
    }
}

fn gun(id: i64) -> Gun {
    gun_from_category(id, 10, 1)
}

fn shoulder_gun(id: i64, arms_mount: u8) -> Gun {
    gun_from_category(id, 12, arms_mount)
}

fn gun_from_category(id: i64, category: u8, arms_mount: u8) -> Gun {
    if id <= 0 {
        return silent();
    }
    if category == 12 && part_field(id, 12, "has_weapon_spec") == 0.0 {
        return silent();
    }
    let magazine = part_field(id, category, "magazine").max(0.0) as u16;
    let init_speed = part_field(id, category, "init_speed");
    let bullet_id = part_field(id, category, "bullet_id") as u32;
    let damage_type = DamageType::from_raw(part_field(id, category, "damage_type") as u8);
    let (kind, flight, missile_flight, blade, speed) =
        flight_or_blade(bullet_id, init_speed, damage_type, magazine);
    let hit_id = part_field(id, category, "hit_id") as u32;
    let (fx, hit_se) = fx_and_hit_se_for(hit_id);
    let sound = weapon_sound_row(hit_id);
    let is_missile = part_field(id, category, "is_missile") == 1.0 || kind == Kind::Missile;
    let base_burst = (part_field(id, category, "burst_count") as u8).max(1);
    let burst_count = if category == 12 {
        base_burst.saturating_mul(arms_mount.max(1))
    } else {
        base_burst
    };
    let lock_once = (part_field(id, category, "lock_once") as u8).max(1);
    let lock_use_burst = part_field(id, category, "lock_use_burst") != 0.0;
    let weapon_lock_max = if is_missile {
        if lock_use_burst {
            base_burst
        } else {
            lock_once
        }
    } else {
        0
    };
    let charge_time = if category == 10 {
        part_field(id, 10, "charge_time").max(0.0)
    } else {
        0.0
    };
    let burst_wait = if category == 10 {
        part_field(id, 10, "burst_wait").max(0.0)
    } else {
        0.0
    };
    let burst_interval = part_field(id, category, "burst_interval").max(0.0);
    let fire_mode = if category == 10 && charge_time > 0.0 {
        FireMode::Charge
    } else if category == 10
        && burst_count > 1
        && !is_missile
        && (burst_wait > 0.0 || burst_interval > 0.0)
    {
        FireMode::Burst
    } else if category == 10 && burst_count > 1 && !is_missile {
        FireMode::PelletSpread
    } else {
        FireMode::Auto
    };
    Gun {
        remaining: magazine,
        magazine,
        reload_time: part_field(id, category, "reload_time"),
        reload_stab_factor: if category == 11 {
            1.0
        } else {
            part_field(id, category, "reload_stab_factor")
        },
        cooldown: 0.0,
        init_speed: speed,
        kind,
        flight,
        missile_flight,
        blade,
        is_missile,
        weapon_lock_max,
        burst_count,
        burst_interval,
        damage_type,
        damage_power: part_field(id, category, "damage_power"),
        damage_recoil: part_field(id, category, "damage_recoil"),
        damage_pierce: category == 11
            && arise_damage_pierce(part_field(id, category, "arise_id") as u32),
        en_drain: part_field(id, category, "en_drain"),
        decay: RangeDecay {
            no_decay_range: part_field(id, category, "no_decay_range"),
            damp_range: part_field(id, category, "damp_range"),
            guarantee_rate: part_field(id, category, "guarantee_rate"),
            min_power_rate: part_field(id, category, "min_power_rate"),
        },
        fx,
        shoot: sound.map_or(DEFAULT_SHOOT, |s| s.shoot),
        reload: sound.map_or(0, |s| s.reload),
        magazine_reload: sound.map_or(0, |s| s.magazine_reload),
        reload_frame: sound.map_or(0, |s| s.reload_frame),
        charged: sound.map_or(0, |s| s.charged),
        fly_loop: sound.map_or(0, |s| s.fly_loop),
        after_accel_follow: sound.map_or(0, |s| s.after_accel_follow),
        se_range_type: sound.map_or(0, |s| s.se_range_type),
        hit_se,
        stance: category == 10 && part_field(id, 10, "ready_position") != 0.0,
        sniper: category == 10 && part_field(id, 10, "weapon_kind") == 5.0,
        weapon_size: part_field(id, category, "weapon_size") as u8,
        aim_data_id: 0,
        fire_mode,
        charge_time,
        charge_ticks: 0.0,
        burst_wait,
        burst_remaining: 0,
        burst_timer: 0.0,
        trigger_held: false,
    }
}

fn speed(init: f32, max_km_h: u16) -> f32 {
    if init > 0.0 {
        init
    } else {
        max_km_h as f32 / KMH_PER_MS
    }
}

fn flight_or_blade(
    id: u32,
    init_speed: f32,
    damage_type: DamageType,
    magazine: u16,
) -> (Kind, Flight, Option<MissileFlight>, Option<BladeSpec>, f32) {
    if let Some(row) = find(BULLET_BULLETBLADE_BIN, id) {
        let d = &row.data;
        let spec = BladeSpec {
            hit_radius: d.hit_radius,
            blade_radius: d.blade_radius,
            max_hits: d.damage_hit_count_chara.max(1),
            max_map_hits: d.damage_hit_count_map.max(1),
            decay_power: d.decay_power,
            decay_recoil: d.decay_recoil,
            near_hit_only: d.b_near_hit_only != 0,
            physical: damage_type != DamageType::Te,
            infinite_ammo: magazine == 0,
        };
        return (Kind::Blade, Flight::default(), None, Some(spec), 0.0);
    }
    let (kind, fl, mf, spd) = flight(id, init_speed);
    (kind, fl, mf, None, spd)
}

pub fn flight(id: u32, init_speed: f32) -> (Kind, Flight, Option<MissileFlight>, f32) {
    if let Some(row) = find(BULLET_BULLETMISSILE_BIN, id) {
        let d = &row.data;
        let mf = MissileFlight {
            accel: d.accel,
            air_cp: d.air_cp,
            before_accel_gravity: d.before_accel_gravity,
            after_accel_gravity: d.after_accel_gravity,
            brake: d.brake,
            accel_start_frame: d.accel_start_frame as f32,
            accel_end_frame: d.accel_end_frame as f32,
            act_start_frame: d.act_start_frame as f32,
            trace_turn_deg_s: d.trace_trun_angle,
            min_speed: d.min_speed_km_h as f32 / KMH_PER_MS,
            max_speed: d.max_speed_km_h as f32 / KMH_PER_MS,
            hit_radius: d.hit_radius,
            proximity_fuse_range: d.proximity_fuse_range,
            split: (d.close_act_id == 8 && d.shoot_bullet_id > 0 && d.once_shoot_count > 0)
                .then_some(MissileSplit {
                    force_trace_frame: d.force_trace_frame as f32,
                    start_frame: d.close_act_start_frame as f32,
                    start_dist: d.close_act_start_dist,
                    arise_id: d.shoot_bullet_id,
                    count: d.once_shoot_count,
                    shoot_speed: d.shoot_speed as f32,
                }),
            shootable: d.b_shootable != 0,
            can_go_water: d.b_can_go_water != 0,
            interceptable: d.b_interceptable != 0,
            std_act: MissileAction::from_raw(d.std_act_id),
            follow_bullet_vel: d.b_follow_bullet_vel != 0,
            force_trace_frame: d.force_trace_frame as f32,
            lock_dist: d.lock_dist,
            lock_ang_deg: d.lock_ang,
            trace_dist: d.trace_dist,
            trace_ang_deg: d.trace_ang,
            height_act_start_dist: d.height_act_start_dist,
            height_act: MissileAction::from_raw(d.height_act_id),
            target_lost_act: MissileAction::from_raw(d.target_lost_act_id),
            crowd: MissileCrowd::from_raw(d.crowd_type),
            group_ctrl_min_spread: f32::from(d.group_ctrl_min_spread),
            group_ctrl_max_spread: f32::from(d.group_ctrl_max_spread),
            group_ctrl_spread_dist: f32::from(d.group_ctrl_spread_dist),
            hit_bullet_id: d.hit_bullet_id.max(0) as u32,
            perf_random_rate: d.perf_random_rate,
            bullet_weight: d.bullet_weight,
            max_quake_angle_deg: f32::from(d.max_quake_angle),
            lock_once: d.lock_once != 0,
            quake_frame: f32::from(d.quake_frame),
            close_act: MissileAction::from_raw(d.close_act_id),
            close_act_start_dist: d.close_act_start_dist,
            close_act_start_frame: d.close_act_start_frame as f32,
        };
        return (
            Kind::Missile,
            Flight::default(),
            Some(mf),
            speed(init_speed, d.max_speed_km_h),
        );
    }
    if let Some(row) = find(BULLET_BULLETRIGID_BIN, id) {
        let d = &row.data;
        return (
            Kind::Rigid,
            Flight {
                min_speed: d.min_speed_km_h as f32 / KMH_PER_MS,
                max_speed: d.max_speed_km_h as f32 / KMH_PER_MS,
                air_cp: d.air_cp,
                stalled_air_cp_h: d.stalled_air_cp_h,
                stalled_air_cp_v: d.stalled_air_cp_v,
                gravity: d.gravity,
                brake: d.brake,
                stall_to_vanish_frame: None,
            },
            None,
            speed(init_speed, d.max_speed_km_h),
        );
    }
    if let Some(row) = find(BULLET_BULLETENERGY_BIN, id) {
        let d = &row.data;
        return (
            Kind::Energy,
            Flight {
                min_speed: d.min_speed_km_h as f32 / KMH_PER_MS,
                max_speed: d.max_speed_km_h as f32 / KMH_PER_MS,
                air_cp: d.air_cp,
                stalled_air_cp_h: d.stalled_air_cp,
                stalled_air_cp_v: 0.0,
                gravity: 0.0,
                brake: d.brake,
                stall_to_vanish_frame: Some(d.stall_to_vanish_frame as f32),
            },
            None,
            speed(init_speed, d.max_speed_km_h),
        );
    }
    (Kind::Skip, Flight::default(), None, init_speed)
}

fn fx_and_hit_se_for(hit_id: u32) -> (Fx, HitSe) {
    let Some(row) = find(PARAM_ACWEAPONSFXPARAM_BIN, hit_id)
        .or_else(|| find(PARAM_ACWEAPONSFXPARAM_BIN, 1))
        .map(|r| &r.data)
    else {
        return (Fx::default(), HitSe::default());
    };
    let hit_type = u32::try_from(row.hit_sfx_type).ok();
    let hit_sfx = hit_type
        .and_then(|t| find(PARAM_BULLETHITSFXPARAM_BIN, t))
        .map(|r| &r.data);
    let hit_se = hit_type
        .and_then(|t| find(PARAM_BULLETHITSEPARAM_BIN, t))
        .map(|r| HitSe {
            low: r.data.dry_ac_low_damage,
            hi: r.data.ac_hi_damage,
        })
        .unwrap_or_default();
    let fx = Fx {
        bullet: row.bullet_sfx_id.into(),
        muzzle: row.muzzle_sfx_id.into(),
        cartridge: row.cartridge_sfx_id.into(),
        hit: hit_sfx.map_or(0, |d| d.default2.into()),
        hit_low: hit_sfx.map_or(0, |d| d.dry_ac_low_damage.into()),
        hit_hi: hit_sfx.map_or(0, |d| d.ac_hi_damage.into()),
        after_accel: row.after_accel_follow_sfx_id.into(),
        delete_fx: row.delete_sfx_id.into(),
    };
    (fx, hit_se)
}

/// `BulletAriseSt.DamagePierce` (+0x11). The fire path copies the whole arise
/// row through `0x829c1220` into the 0x34-byte wrapper (byte 1 of the +0x20
/// damage word), `0x8298f1f8` into spawn +0x3d, and `0x8298c868` into the
/// bullet actor at +0x2c5. `0x8298c468` returns 0 when +0x2c5 is nonzero, so
/// the hit sphere skips bullet-vs-bullet collision in `0x8298aeb8` /
/// `0x8298b5c0` / `0x8298d888`.
pub fn arise_damage_pierce(arise_id: u32) -> bool {
    find(BULLET_BULLETARISE_BIN, arise_id).is_some_and(|r| r.data.damage_pierce != 0)
}

/// Resolves an OW secondary blast row; shared with loadout tooling/tests.
pub fn impact_blast_from_arise(arise_id: u32) -> Option<ImpactBlast> {
    if arise_id == 0 {
        return None;
    }
    let arise = &find(BULLET_BULLETARISE_BIN, arise_id)?.data;
    let explosion = find(BULLET_BULLETEXPLOSION_BIN, arise.bullet_id).map(|r| r.data);
    let radius = explosion
        .map(|e| e.max_radius.max(e.init_radius))
        .or_else(|| find(BULLET_BULLETSTATUSERROR_BIN, arise.bullet_id).map(|r| r.data.hit_radius))
        .unwrap_or(0.0);
    if radius <= 0.0 {
        return None;
    }
    let sfx_id = u32::try_from(arise.sfx_type).unwrap_or(0);
    let (fx, hit_se) = if sfx_id > 0 {
        fx_and_hit_se_for(sfx_id)
    } else {
        (Fx::default(), HitSe::default())
    };
    Some(ImpactBlast {
        radius,
        init_radius: explosion.map_or(radius, |e| e.init_radius),
        damage_frame: explosion.map_or(0.0, |e| e.damage_frame),
        damage_hit_count: explosion.map_or(0, |e| e.damage_hit_count),
        min_effect_rate: explosion.map_or(100, |e| e.min_effect_rate),
        flash_range: explosion.map_or(0.0, |e| e.flash_range),
        flash_time: explosion.map_or(0.0, |e| e.flash_time),
        wire_through: explosion.is_some_and(|e| e.b_wire_through != 0),
        damage_type: DamageType::from_raw(arise.damage_type),
        damage_power: arise.damage_power,
        damage_recoil: arise.damage_recoil,
        hit_fx: if fx.hit > 0 { fx.hit } else { fx.bullet },
        hit_se: if hit_se.hi > 0 { hit_se.hi } else { hit_se.low },
    })
}

/// Resolves `BulletMissileSt::HitBulletID` (+0x6c) into an impact blast. The
/// id may point at an arise or explosion row; missile/rigid/energy ids are
/// spawned separately by `missile_from_bullet_id`.
pub fn impact_blast_from_bullet(bullet_id: u32) -> Option<ImpactBlast> {
    if bullet_id == 0 {
        return None;
    }
    if let Some(blast) = impact_blast_from_arise(bullet_id) {
        return Some(blast);
    }
    let explosion = &find(BULLET_BULLETEXPLOSION_BIN, bullet_id)?.data;
    let radius = explosion.max_radius.max(explosion.init_radius);
    if radius <= 0.0 {
        return None;
    }
    Some(ImpactBlast {
        radius,
        init_radius: explosion.init_radius,
        damage_frame: explosion.damage_frame,
        damage_hit_count: explosion.damage_hit_count,
        min_effect_rate: explosion.min_effect_rate,
        flash_range: explosion.flash_range,
        flash_time: explosion.flash_time,
        wire_through: explosion.b_wire_through != 0,
        damage_type: DamageType::from_raw(0),
        damage_power: explosion.decay_power,
        damage_recoil: explosion.decay_recoil,
        hit_fx: 0,
        hit_se: 0,
    })
}

/// Builds a missile from a raw `BulletMissileSt` id, used by `HitBulletID`,
/// `ShootBulletID`, and the close-action split. Returns `None` for non-missiles.
#[allow(clippy::too_many_arguments)]
pub fn missile_from_bullet_id(
    bullet_id: u32,
    id: ProjectileId,
    owner: NetId,
    slot: WeaponSlot,
    position: Vec3,
    dir: Vec3,
    target: Option<NetId>,
    seed: u8,
    group_index: u8,
    group_count: u8,
) -> Option<Missile> {
    let (kind, _, missile_flight, init_speed) = flight(bullet_id, 0.0);
    if kind != Kind::Missile {
        return None;
    }
    let mut gun = silent();
    gun.kind = kind;
    gun.is_missile = true;
    gun.init_speed = init_speed;
    gun.missile_flight = missile_flight;
    let shot = Shot {
        id,
        slot,
        position,
        dir,
        target,
        gun,
        seed,
        barrel: 0,
        group_index,
        group_count,
    };
    Some(Missile::from_shot(&shot, owner))
}

/// Pose id used by the client for an active blade swing; kept here so the sim never names clips.
pub fn blade_pose() -> u8 {
    pose_state::BLADE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats;
    use acvd_data::find;
    use acvd_data::generated::enemy::{ENEMY_ENEMYCOMMON_BIN, ENEMY_ENEMYWEAPON_BIN};

    #[test]
    fn weapon_sound_cues_match_the_360_row() {
        // `WEAPONSOUND_PARAM_ST`: reload +0x2, magazine_reload +0x4, reload_frame +0x6,
        // charged +0xA, fly_loop +0xC, after_accel_follow +0x10, se_range_type +0x12.
        // `0x82892790` loads the row; `0x82893ec0` reads +0x740..+0x74c; `0x82893624`
        // loads se_range_type from +0x752; `0x82891ce8` selects fly_loop/after_accel/
        // after_accel_follow from +0xC/+0xE/+0x10.
        let heat = weapon_sound_row(50710).expect("HEAT howitzer sound row");
        assert_eq!(heat.reload, 112);
        assert_eq!(heat.reload_frame, 45);
        assert_eq!(heat.fly_loop, 8007);
        assert_eq!(heat.se_range_type, 3);

        let charged = weapon_sound_row(60710).expect("OW charged sound row");
        assert_eq!(charged.charged, 5601);

        let follow = weapon_sound_row(53210).expect("missile follow sound row");
        assert_eq!(follow.after_accel_follow, 8088);

        // A live category-10 part resolves the same row through `gun_from_category`.
        let hit = part_field(1720, 10, "hit_id") as u32;
        let row = weapon_sound_row(hit).expect("part 1720 sound row");
        let gun = gun(1720);
        assert_eq!(gun.reload, row.reload);
        assert_eq!(gun.magazine_reload, row.magazine_reload);
        assert_eq!(gun.reload_frame, row.reload_frame);
        assert_eq!(gun.charged, row.charged);
        assert_eq!(gun.fly_loop, row.fly_loop);
        assert_eq!(gun.after_accel_follow, row.after_accel_follow);
        assert_eq!(gun.se_range_type, row.se_range_type);
    }

    #[test]
    fn arm_aim_collate_matches_the_360_key_columns() {
        // `0x823313b0` compares LegsMotionID (+0x00), WeaponSize (+0x01) and CoreMotionID
        // (+0x22), then returns AimDataID (`lhz` +0x20 at `0x8233146c`). Rows 1/25/49 are
        // the `[ATK]`/`[DEF]`/`[SNP]` 中２ 武器小 entries, all aim data 300.
        assert_eq!(arm_aim_data_id(10, ARM_AIM_STANCE_ATTACK, 1), Some(300));
        assert_eq!(arm_aim_data_id(10, ARM_AIM_STANCE_DEFENSE, 1), Some(300));
        assert_eq!(arm_aim_data_id(10, ARM_AIM_STANCE_SNIPE, 1), Some(300));
        assert_eq!(arm_aim_data_id(10, ARM_AIM_STANCE_ATTACK, 2), Some(300));
        assert_eq!(arm_aim_data_id(10, ARM_AIM_STANCE_ATTACK, 3), Some(300));
        // The 360 returns -1 (`0x82331460`) when no row matches.
        assert_eq!(arm_aim_data_id(99, ARM_AIM_STANCE_ATTACK, 1), None);
        assert_eq!(arm_aim_data_id(10, 0, 1), None);
        assert_eq!(arm_aim_data_id(10, ARM_AIM_STANCE_ATTACK, 0), None);
        assert_eq!(PARAM_ARMAIMCOLLATE_BIN.len(), 72);
    }

    #[test]
    fn weapon_size_is_the_category_10_0x115_class() {
        // The size class the collate keys on (`param/acvparts.bin` +0x115): handguns are
        // small, rifles/sniper rifles medium, cannons and weapon-arm built-ins large.
        assert_eq!(gun(421).weapon_size, 1);
        assert_eq!(gun(6010).weapon_size, 1);
        assert_eq!(gun(1610).weapon_size, 2);
        assert_eq!(gun(2410).weapon_size, 2);
        assert_eq!(gun(9110).weapon_size, 3);
        assert_eq!(gun(1210).weapon_size, 3);
        assert_eq!(gun(2010).weapon_size, 3);
        assert_eq!(gun(9210).weapon_size, 3);
    }

    #[test]
    fn armament_resolves_aim_data_from_legs_stance_and_size() {
        let design = acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .find(|r| r.id == 6001)
            .expect("design 6001")
            .data;
        let arm = Armament::from_design(&design);
        assert_eq!(arm.weapon_arm_gun.weapon_size, 3);
        assert_eq!(arm.weapon_arm_gun.aim_data_id, 300);
        assert_eq!(arm.hands[0].aim_data_id, 0, "silent hand has no aim row");
    }

    fn enemy_spec(id: u32) -> EnemyWeaponSpec {
        let row = find(ENEMY_ENEMYWEAPON_BIN, id).expect("enemy weapon row");
        EnemyWeaponSpec::from_row(&row.data)
    }

    #[test]
    fn enemy_weapon_spec_row_110_matches_360_getters() {
        // `0x82950310` jcon, `0x82950300` poly id, `0x82950348` lock dir,
        // `0x82950360` virtual target, `0x82950b98` cone, `0x82950448` stiff,
        // `0x82950bc8`/`0x82950bf0` bend, `0x82950638`/`0x82950648` follow speed.
        let spec = enemy_spec(110);
        assert_eq!(spec.weapon_jcon_id, 8);
        assert_eq!(spec.weapon_poly_id, 101);
        assert!(spec.weapon_lock_dir);
        assert!(spec.b_use_ai_virtual_target);
        assert_eq!(spec.shoot_cone_angle, 2);
        assert!((spec.cone_rad() - 2.0 * ENEMY_WEAPON_DEG2RAD).abs() < 1e-6);
        assert_eq!(spec.shoot_stiff_frame, 60);
        assert_eq!(spec.stiff_frames(), 60.0);
        assert_eq!(spec.shoot_force_bend_side_angle, 1);
        assert_eq!(spec.shoot_force_bend_length_angle, 2);
        assert!((spec.bend_side_rad() - ENEMY_WEAPON_DEG2RAD).abs() < 1e-6);
        assert!((spec.snipe_pos_follow_rot_speed_x - 0.26).abs() < 1e-6);
        // `0x829518a8`: poly id plus the caller's mesh offset.
        assert_eq!(spec.poly_id(3), 104);
        // `0x82958918`: positive count selects `poly_id + count`.
        assert_eq!(spec.weapon_poly_count, 1);
        assert_eq!(spec.mesh_id(0), 102);
    }

    fn aiac_chip(id: u32) -> EnemyWeaponChip {
        let row = find(
            acvd_data::generated::ai::AIRESOURCE_AI_AC_WEAPON_CHIP_PARAMETER_BIN,
            id,
        )
        .expect("AIAC weapon chip row");
        EnemyWeaponChip::from_row(&row.data)
    }

    #[test]
    fn enemy_weapon_chip_row_110_matches_360_getters() {
        // ParamFile id 0x59 row getter `0x82330db8`; `MTAiWeaponState` copy `0x823c7ff0`
        // (0x40 bytes); script getters `0x8368e160..0x8368eae8`.
        let chip = aiac_chip(AIAC_WEAPON_CHIP_RIFLE);
        assert_eq!(chip.type_flash_panic, 3, "GetFlashPanicType 0x8368e160");
        assert_eq!(chip.nohit_rate, 50, "GetNoHitRate 0x8368e260");
        assert_eq!(chip.no_shoot_min, 0.5, "GetNoShootTimeMin 0x8368e2c8");
        assert_eq!(chip.no_shoot_max, 0.5, "GetNoShootTimeMax 0x8368e330");
        assert_eq!(chip.nohit_rad, 15.0, "GetNoHitRadius 0x8368e398");
        assert_eq!(chip.purge_dist, 0.0, "GetPurgeDist 0x8368e468");
        assert_eq!(chip.charge_rate, 0, "GetChargeRate 0x8368e878");
        assert_eq!(chip.snipe_check_type, 0, "GetSnipeCheckType 0x8368eae8");
    }

    #[test]
    fn enemy_weapon_chip_charge_purge_and_snipe_rows() {
        // Row 210 (charge): `charge_rate` 100 -> required charge fraction 1.0.
        let charge = aiac_chip(AIAC_WEAPON_CHIP_CHARGE);
        assert_eq!(charge.charge_rate, 100);
        assert!((charge.required_charge() - 1.0).abs() < 1e-6);
        // Row 710 (no-lock stance): `purge_dist` 70 m, `snipe_check_type` 1.
        let stance = aiac_chip(AIAC_WEAPON_CHIP_NOLOCK_SNIPE);
        assert_eq!(stance.purge_dist, 70.0);
        assert!(stance.should_purge(69.9));
        assert!(!stance.should_purge(70.0));
        assert!(stance.requires_side_los());
        assert!(stance.rolls_miss(50), "row 710 nohit_rate 50");
        let rifle = aiac_chip(AIAC_WEAPON_CHIP_RIFLE);
        assert!(!rifle.should_purge(0.0), "row 110 disables purge");
        assert!(!rifle.requires_side_los());
    }

    #[test]
    fn enemy_weapon_chip_no_shoot_and_miss_gates() {
        let mut chip = aiac_chip(AIAC_WEAPON_CHIP_RIFLE);
        // `Op_Nothing` draws in [min, max]; roll 0 -> 0.5 s, roll 1 -> 0.5 s (row 110).
        assert!((chip.no_shoot_wait(0.0) - 0.5).abs() < 1e-6);
        assert!((chip.no_shoot_wait(1.0) - 0.5).abs() < 1e-6);
        chip.no_shoot_min = 0.2;
        chip.no_shoot_max = 0.6;
        assert!((chip.no_shoot_wait(0.0) - 0.2).abs() < 1e-6);
        assert!((chip.no_shoot_wait(1.0) - 0.6).abs() < 1e-6);
        chip.no_shoot_max = 0.0;
        assert_eq!(chip.no_shoot_wait(0.5), 0.0, "0 disables Op_Nothing");
        // `RandomRangeInt(1,100) <= nohit_prob`.
        chip.nohit_rate = 20;
        assert!(chip.rolls_miss(1));
        assert!(chip.rolls_miss(20));
        assert!(!chip.rolls_miss(21));
        assert!(!chip.rolls_miss(100));
        chip.nohit_rate = 0;
        assert!(!chip.rolls_miss(1));
    }

    #[test]
    fn enemy_weapon_mesh_without_poly_count_uses_index_plus_one() {
        // Row 5071 has poly 101 and count 0; `0x82958918` falls back to index + 1.
        let spec = enemy_spec(5071);
        assert_eq!(spec.weapon_poly_count, 0);
        assert_eq!(spec.mesh_id(0), 102);
        assert_eq!(spec.mesh_id(4), 106);
    }

    #[test]
    fn enemy_weapon_laser_sight_mask_uses_type() {
        // `0x82955c80` sets a bit for types 1/2 and keeps the last type; row 5071 has
        // type 1 + `laser_sight_enable` 1, row 9038 has neither.
        let specs = [enemy_spec(5071), enemy_spec(9038)];
        let (mask, last) = EnemyWeaponSpec::laser_sight_bits(&specs);
        assert_eq!(mask, 0b1);
        assert_eq!(last, 1);
        assert!(specs[0].laser_sight_active());
        assert!(!specs[1].laser_sight_active());
    }

    #[test]
    fn enemy_weapon_bullet_direction_mode_order() {
        // `0x8291f7c8` checks target-point radius (slot +0x7c), then snipe rate (+0x88),
        // then zero-error lock (+0x8c). Row 9038 sets all three.
        let mut spec = enemy_spec(9038);
        assert_eq!(
            spec.bullet_dir_mode(),
            Some(EnemyBulletDirMode::TargetPoint)
        );
        assert_eq!(
            spec.bullet_dir_mode().unwrap().mode_id(),
            Some(0),
            "0x8291c858 target-point mode id"
        );

        spec.bullet_dir_max_target_point_radius = 0;
        assert_eq!(
            spec.bullet_dir_mode(),
            Some(EnemyBulletDirMode::SnipePosition)
        );
        spec.bullet_snipe_pos_direction_rate = 0;
        assert_eq!(
            spec.bullet_dir_mode(),
            Some(EnemyBulletDirMode::ZeroErrorLock)
        );
        spec.bullet_dir_zero_error_lock_frame = 0;
        spec.b_curved_fire = true;
        assert_eq!(spec.bullet_dir_mode(), Some(EnemyBulletDirMode::Curved));
    }

    #[test]
    fn enemy_weapon_zero_error_lock_frames_scale_by_1_over_60() {
        // `0x829505d8`: 9999 frames * `0x82004408` (1/60).
        let spec = enemy_spec(9038);
        assert_eq!(spec.bullet_dir_zero_error_lock_frame, 9999);
        assert!((spec.zero_error_lock_seconds() - 166.65).abs() < 1e-3);
        assert_eq!(spec.snipe_pos_direction_percent(), 100);
    }

    #[test]
    fn enemy_weapon_cone_and_force_bend_acceptance() {
        // `0x8296ab88` uses the side/length bend angles; `0x8296a380` uses the cone when
        // both bend angles are zero.
        let spec = enemy_spec(110);
        let forward = Vec3::Z;
        let one_deg = Quat::from_rotation_y(ENEMY_WEAPON_DEG2RAD) * forward;
        let two_deg = Quat::from_rotation_y(2.0 * ENEMY_WEAPON_DEG2RAD) * forward;
        let three_deg = Quat::from_rotation_y(3.0 * ENEMY_WEAPON_DEG2RAD) * forward;
        assert!(spec.aim_within_cone(forward, one_deg));
        assert!(!spec.aim_within_cone(forward, two_deg));

        // Bend envelope: 1 deg side / 2 deg length around the forward axis.
        let bent = spec.bend_aim(forward, three_deg);
        let yaw = bent.x.atan2(bent.z);
        assert!((yaw - ENEMY_WEAPON_DEG2RAD).abs() < 1e-5);

        // Without bend angles the 2 deg cone is the acceptance test.
        let cone_only = EnemyWeaponSpec {
            shoot_cone_angle: 2,
            ..Default::default()
        };
        assert!(cone_only.aim_within_cone(forward, two_deg));
        assert!(!cone_only.aim_within_cone(forward, three_deg));
    }

    #[test]
    fn enemy_weapon_snipe_follow_step_clamps_per_frame() {
        // `0x829e6810`: delta is clamped to `deg/frame * deg2rad * scale`.
        let spec = enemy_spec(110);
        let step = spec.follow_rot_rad_per_frame();
        assert!((step.x - 0.26 * ENEMY_WEAPON_DEG2RAD).abs() < 1e-6);
        let start = Vec2::ZERO;
        let target = Vec2::new(1.0, -1.0);
        let next = spec.snipe_follow_step(start, target, 1.0);
        assert!((next.x - step.x).abs() < 1e-6);
        assert!((next.y + step.y).abs() < 1e-6);
    }

    #[test]
    fn enemy_weapon_equip_release_charge_and_name_columns() {
        // `0x829504e0`/`0x82950500` equip/release anims (row 3540 = 0xcc/0xcd),
        // `0x82950520` auto shoot, `0x82950388`/`0x82942e00` charge anim (row 7211),
        // `0x82950658` weapon name id, `0x829503b4` anime group.
        let drop = enemy_spec(3540);
        assert_eq!(drop.equip_anim_id, 204);
        assert_eq!(drop.release_anim_id, 205);
        assert!(drop.b_auto_shoot_after_equip);
        assert_eq!(drop.weapon_name_id, 102);
        assert_eq!(drop.shoot_anime_group_id, 1);
        assert_eq!(drop.mesh_id(0), 113);

        let aa = enemy_spec(7211);
        assert_eq!(aa.shoot_charge_anim_id, 242);
        assert_eq!(aa.shoot_anime_group_id, 1);
    }

    #[test]
    fn enemy_weapon_self_hit_blade_wave_and_virtual_target_columns() {
        // Row 4053: `b_self_hit_enable` (+0x07) via `0x82950490`, virtual target via
        // `0x82950360`; row 3511: blade-wave hit length 20 m via `0x82950468`.
        let crab = enemy_spec(4053);
        assert!(crab.b_self_hit_enable);
        assert!(crab.b_use_ai_virtual_target);
        assert_eq!(crab.mesh_id(0), 115);

        let blade = enemy_spec(3511);
        assert_eq!(blade.blade_wave_hit_length, 20);
    }

    fn default_armament() -> Armament {
        let loadout = stats::default_loadout();
        let design = stats::design_from_loadout(&loadout);
        Armament::from_design(&design)
    }

    fn idle_input() -> InputFrame {
        InputFrame::default()
    }

    #[test]
    fn default_loadout_exposes_guns_and_a_left_hanger() {
        let arm = default_armament();
        assert!(!arm.hands[0].is_silent(), "right hand gun");
        assert!(
            !arm.bays[1].is_silent(),
            "left hanger gun (design 5010 part 811)"
        );
    }

    #[test]
    fn bay_swap_starts_on_input_and_flips_at_frame_150() {
        let mut arm = default_armament();
        let mut input = idle_input();
        input.bay_l = true;
        let mut en = 1000.0;
        let mut next = 1;
        let mut seq = 0;
        let out = arm.step_tick(
            &input,
            1,
            NetId(1),
            7,
            Vec3::ZERO,
            Vec3::NEG_Z,
            NetId::NONE,
            None,
            false,
            &mut en,
            &mut next,
            &mut seq,
        );
        assert!(out.swap_started[1]);
        assert_eq!(arm.swap_ticks[1], BAY_SWAP_TICKS);
        assert!(!arm.active_bay[1]);
        for tick in 2..=(1 + BAY_SWAP_TICKS as u32) {
            arm.step_tick(
                &idle_input(),
                tick,
                NetId(1),
                7,
                Vec3::ZERO,
                Vec3::NEG_Z,
                NetId::NONE,
                None,
                false,
                &mut en,
                &mut next,
                &mut seq,
            );
        }
        assert!(arm.active_bay[1]);
        assert!(!arm.swapping(1));
        assert_eq!(
            arm.combat_flags() & acvd_proto::combat_flags::LEFT_BAY_ACTIVE,
            acvd_proto::combat_flags::LEFT_BAY_ACTIVE
        );
    }

    #[test]
    fn shot_spread_is_pcg32_seeded_and_reproducible() {
        fn first_dir(match_seed: u64) -> Vec3 {
            let mut arm = default_armament();
            let mut input = idle_input();
            input.fire_r = true;
            let mut en = 1000.0;
            let mut next = 1;
            let mut seq = 0;
            let out = arm.step_tick(
                &input,
                10,
                NetId(3),
                match_seed,
                Vec3::ZERO,
                Vec3::NEG_Z,
                NetId::NONE,
                None,
                false,
                &mut en,
                &mut next,
                &mut seq,
            );
            assert_eq!(out.shots.len(), 1, "default rifle fires one round");
            out.shots[0].dir
        }
        let a = first_dir(1234);
        let b = first_dir(1234);
        let c = first_dir(1235);
        assert_eq!(
            a, b,
            "same (seed, tick, net_id, shot_seq) reproduces the spread"
        );
        assert_ne!(a, c, "a different match seed changes the spread roll");
        assert!((a - Vec3::NEG_Z).length() < 0.01);
    }

    #[test]
    fn fast_rounds_are_classified_for_rewind() {
        let arm = default_armament();
        let mut gun = arm.hands[0];
        gun.init_speed = FAST_PROJECTILE_MPS + 1.0;
        assert!(gun.is_hitscan());
        gun.init_speed = FAST_PROJECTILE_MPS - 1.0;
        assert!(!gun.is_hitscan());
    }

    #[test]
    fn weapon_arm_deploy_stow_and_fire_lockout_match_360_speeds() {
        assert_eq!(
            acvd_data::generated::tuning::AC_ANIM_PARAM.weapon_arm_deploy_speed,
            WEAPON_ARM_DEPLOY_BLEND_FRAMES
        );
        assert_eq!(
            acvd_data::generated::tuning::AC_ANIM_PARAM.weapon_arm_stow_speed,
            WEAPON_ARM_STOW_BLEND_FRAMES
        );
        assert_eq!(WEAPON_ARM_DEPLOY_BLEND_FRAMES, 10.0);
        assert_eq!(WEAPON_ARM_STOW_BLEND_FRAMES, 80.0);
        assert_eq!(
            WEAPON_ARM_FRAME_STEP, 1.0,
            "0x82852408 -> 0x8289a928: 1.0 clip speed * 1.0 request speed * 60"
        );
        assert_eq!(WEAPON_ARM_DEPLOY_SPEED, WEAPON_ARM_FRAME_STEP);
        assert_eq!(WEAPON_ARM_STOW_SPEED, WEAPON_ARM_FRAME_STEP);
        let mut state = WeaponArmState::default();
        // Stowed is the initial combat state: the ordinary hand weapons are active.
        state.step(true, false, false, false);
        assert_eq!(state.phase, WeaponArmPhase::Stowed);
        assert!(!state.busy());
        assert!(!state.can_fire(false));

        // Weapon Switch enters the unfold at frame 0. `0x82852408` advances the
        // clip by one 60 Hz frame per tick; request `+8` is only the 10/80 blend.
        state.step(true, true, false, false);
        assert_eq!(state.phase, WeaponArmPhase::Deploying);
        assert_eq!(state.frame, 0.0);
        assert_eq!(state.ticks_remaining(), 150);
        assert!(state.busy());
        for _ in 0..300 {
            state.step(true, false, false, false);
        }
        assert_eq!(state.phase, WeaponArmPhase::Deployed);
        assert!(!state.busy());
        assert!(state.can_fire(true));

        state.on_fired();
        assert_eq!(state.phase, WeaponArmPhase::Firing);
        assert_eq!(state.barrel, 1);
        for _ in 0..60 {
            state.step(true, false, false, false);
        }
        assert_eq!(state.phase, WeaponArmPhase::Deployed);

        // Weapon Switch enters the fold at frame 0; neither hands nor arm may fire while busy.
        state.step(true, true, false, true);
        assert_eq!(state.phase, WeaponArmPhase::Stowing);
        assert_eq!(state.frame, 0.0);
        assert!(state.busy());
        assert!(!state.can_fire(true));
        assert_eq!(state.ticks_remaining(), 150);
        for _ in 0..300 {
            state.step(true, false, false, false);
        }
        assert_eq!(state.phase, WeaponArmPhase::Stowed);
        assert!(!state.can_fire(true));

        state.phase = WeaponArmPhase::Deployed;
        state.step(true, false, true, true);
        assert_eq!(state.phase, WeaponArmPhase::Ready);
        assert!(state.can_fire(true));

        // Scan Mode folds the arm without a switch request.
        state.step(false, false, false, false);
        assert_eq!(state.phase, WeaponArmPhase::Stowing);
        assert_eq!(state.frame, 0.0);
        for _ in 0..300 {
            state.step(false, false, false, false);
        }
        assert_eq!(state.phase, WeaponArmPhase::Stowed);
    }

    /// `am7020` is one cat-10 blade in `hands[0]`, but the pressed trigger must select the
    /// left or right blade actor. The 360 shares the two-side body clip-set row
    /// (`0x83714048` key `(2,2)`), so only `hand_idx`/`weapon_arm_side` differs.
    #[test]
    fn weapon_arm_blade_uses_the_pressed_trigger_side() {
        use acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES;

        let design = AC_ASSEMBLY_DESIGN_ST_FILES
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .find(|r| r.id == 6001)
            .expect("design 6001")
            .data;
        let mut arm = Armament::from_design(&design);
        arm.weapon_arm_state.phase = WeaponArmPhase::Deployed;
        let mut en = 1000.0;
        let mut next = 1;
        let mut seq = 0;
        for (fire_l, want_side) in [(false, 0usize), (true, 1usize)] {
            arm.weapon_arm_state.phase = WeaponArmPhase::Deployed;
            arm.weapon_arm_gun.cooldown = 0.0;
            let mut input = idle_input();
            input.fire_l = fire_l;
            input.fire_r = !fire_l;
            let out = arm.step_tick(
                &input,
                1,
                NetId(1),
                7,
                Vec3::ZERO,
                Vec3::NEG_Z,
                NetId::NONE,
                None,
                false,
                &mut en,
                &mut next,
                &mut seq,
            );
            assert_eq!(out.blades.len(), 1, "one weapon-arm blade launch");
            assert_eq!(
                out.blades[0].hand_idx, want_side,
                "pressed trigger must select the {want_side} blade side"
            );
            assert_eq!(
                out.blades[0].body_action, 221,
                "weapon-arm body action 221 (`0xdd`)"
            );
        }
    }

    /// The authored `a00_004`/`a00_005` lengths differ by part: 290 for am7110..7140, 300 for
    /// am7020/am7420, and 320 for am7510..7540. A single 300-frame timer cuts the long arms
    /// 20 frames early and holds the short arms 10 ticks too long.
    #[test]
    fn weapon_arm_clip_lengths_match_the_dumped_arm_binders() {
        assert_eq!(weapon_arm_clip_frames(7020), 300.0);
        assert_eq!(weapon_arm_clip_frames(7420), 300.0);
        assert_eq!(weapon_arm_clip_frames(7110), 290.0);
        assert_eq!(weapon_arm_clip_frames(7140), 290.0);
        assert_eq!(weapon_arm_clip_frames(7510), 320.0);
        assert_eq!(weapon_arm_clip_frames(7540), 320.0);

        let mut short = WeaponArmState::for_part(7110);
        short.step(true, true, false, false);
        for _ in 0..288 {
            short.step(true, false, false, false);
        }
        assert_eq!(short.phase, WeaponArmPhase::Deploying);
        short.step(true, false, false, false);
        assert_eq!(short.phase, WeaponArmPhase::Deployed, "290 frames / 1");

        let mut long = WeaponArmState::for_part(7510);
        long.step(true, true, false, false);
        for _ in 0..318 {
            long.step(true, false, false, false);
        }
        assert_eq!(long.phase, WeaponArmPhase::Deploying);
        long.step(true, false, false, false);
        assert_eq!(long.phase, WeaponArmPhase::Deployed, "320 frames / 1");
    }

    /// Deploy and stow both advance one authored clip frame per 60 Hz tick (`0x82852408`
    /// -> `0x8289a928`), so the 290/300/320-frame `a00_004`/`a00_005` clips take exactly
    /// 290/300/320 ticks (4.833/5.000/5.333 s). The `10.0`/`80.0` AcAnimParam values are
    /// crossfade lengths, not frame steps.
    #[test]
    fn weapon_arm_deploy_and_stow_ticks_match_the_authored_clip_lengths() {
        for (part, frames) in [(7110, 290u32), (7020, 300), (7510, 320)] {
            let seconds = frames as f32 / WEAPON_ARM_TICK_HZ;
            let authored_seconds = match frames {
                290 => 4.833_333_5,
                300 => 5.0,
                _ => 5.333_333_5,
            };
            assert!((seconds - authored_seconds).abs() < 1e-4);

            let mut state = WeaponArmState::for_part(part);
            state.step(true, true, false, false);
            assert_eq!(state.phase, WeaponArmPhase::Deploying);
            let mut deploy_ticks = 1u32;
            while state.phase == WeaponArmPhase::Deploying {
                state.step(true, false, false, false);
                deploy_ticks += 1;
                assert!(deploy_ticks <= frames + 2, "deploy {part} did not settle");
            }
            assert_eq!(deploy_ticks, frames, "deploy {part} clip frames");
            assert_eq!(state.phase, WeaponArmPhase::Deployed);

            state.step(true, true, false, false);
            assert_eq!(state.phase, WeaponArmPhase::Stowing);
            let mut stow_ticks = 1u32;
            while state.phase == WeaponArmPhase::Stowing {
                state.step(true, false, false, false);
                stow_ticks += 1;
                assert!(stow_ticks <= frames + 2, "stow {part} did not settle");
            }
            assert_eq!(stow_ticks, frames, "stow {part} clip frames");
            assert_eq!(state.phase, WeaponArmPhase::Stowed);
            assert!(
                (deploy_ticks as f32 / WEAPON_ARM_TICK_HZ - seconds).abs() < 1e-4,
                "deploy {part} must take {seconds} s"
            );
            assert!(
                (stow_ticks as f32 / WEAPON_ARM_TICK_HZ - seconds).abs() < 1e-4,
                "stow {part} must take {seconds} s"
            );
        }
    }

    /// A render-rate accumulator must produce the same wall-clock transition at 60, 144 and
    /// 240 FPS (within one 60 Hz tick).
    #[test]
    fn weapon_arm_accumulator_is_frame_rate_independent() {
        fn duration(part: u16, dt: f32) -> f32 {
            let mut state = WeaponArmState::for_part(part);
            let mut accum = 0.0;
            let mut elapsed = 0.0;
            let mut request = true;
            for _ in 0..10_000 {
                advance_weapon_arm_clock(&mut state, &mut accum, dt, true, request, false, false);
                request = false;
                elapsed += dt;
                if state.phase == WeaponArmPhase::Deployed {
                    return elapsed;
                }
            }
            panic!("deploy did not finish for {part} at dt {dt}");
        }

        for part in [7020, 7110, 7510] {
            let at_60 = duration(part, 1.0 / 60.0);
            let at_144 = duration(part, 1.0 / 144.0);
            let at_240 = duration(part, 1.0 / 240.0);
            let expected = if part == 7110 {
                290.0 / 60.0
            } else if part == 7510 {
                320.0 / 60.0
            } else {
                300.0 / 60.0
            };
            assert!(
                (at_60 - expected).abs() < 1e-4,
                "part {part} 60 Hz: {at_60} vs {expected}"
            );
            assert!(
                (at_144 - expected).abs() <= 1.0 / 60.0 + 1e-4,
                "part {part} 144 Hz: {at_144} vs {expected}"
            );
            assert!(
                (at_240 - expected).abs() <= 1.0 / 60.0 + 1e-4,
                "part {part} 240 Hz: {at_240} vs {expected}"
            );
        }
    }

    fn missile_test_flight() -> MissileFlight {
        MissileFlight {
            accel: 0.0,
            air_cp: 0.0,
            before_accel_gravity: 0.0,
            after_accel_gravity: 0.0,
            brake: 0.0,
            accel_start_frame: 0.0,
            accel_end_frame: 1000.0,
            act_start_frame: 0.0,
            trace_turn_deg_s: 0.0,
            min_speed: 0.0,
            max_speed: 0.0,
            hit_radius: 0.5,
            proximity_fuse_range: 0.0,
            split: None,
            shootable: true,
            can_go_water: false,
            interceptable: false,
            std_act: MissileAction::Homing,
            follow_bullet_vel: true,
            force_trace_frame: 0.0,
            lock_dist: 0.0,
            lock_ang_deg: 0.0,
            trace_dist: 0.0,
            trace_ang_deg: 0.0,
            height_act_start_dist: 0.0,
            height_act: MissileAction::Keep,
            target_lost_act: MissileAction::Keep,
            crowd: MissileCrowd::None,
            group_ctrl_min_spread: 0.0,
            group_ctrl_max_spread: 0.0,
            group_ctrl_spread_dist: 0.0,
            hit_bullet_id: 0,
            perf_random_rate: 0.0,
            bullet_weight: 1.0,
            max_quake_angle_deg: 0.0,
            lock_once: false,
            quake_frame: 0.0,
            close_act: MissileAction::Keep,
            close_act_start_dist: 0.0,
            close_act_start_frame: 0.0,
        }
    }

    // `LockDist` +0x48 / `LockAng` +0x4c: 0x828ed0c8 uses them for the missile's
    // auto-lock acquisition volume.
    #[test]
    fn missile_lock_dist_and_ang_gate_acquisition() {
        let mut flight = missile_test_flight();
        flight.lock_dist = 100.0;
        flight.lock_ang_deg = 20.0;
        flight.trace_dist = 800.0;
        flight.trace_ang_deg = 180.0;
        flight.lock_once = true;

        let mut front = test_missile(flight, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        front.step_tick(Some(Vec3::new(0.0, 0.0, -50.0)));
        assert!(front.locked_once, "target in front must be acquired");
        assert!(!front.target_lost);

        let mut behind = test_missile(flight, 2, Vec3::ZERO, Vec3::NEG_Z, None);
        behind.step_tick(Some(Vec3::new(0.0, 0.0, 50.0)));
        assert!(!behind.locked_once, "target outside LockAng must not lock");
        assert!(behind.target_lost);
    }

    // `TraceDist` +0x50 / `TraceAng` +0x54: 0x828eac20 returns outside-range/cone
    // and `TargetLostActID` +0x65 selects the lost action.
    #[test]
    fn missile_trace_limits_latch_target_lost_action() {
        let mut flight = missile_test_flight();
        flight.lock_dist = 1000.0;
        flight.lock_ang_deg = 180.0;
        flight.trace_dist = 100.0;
        flight.trace_ang_deg = 10.0;
        flight.target_lost_act = MissileAction::Straight;

        let mut far = test_missile(flight, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        far.step_tick(Some(Vec3::new(0.0, 0.0, -500.0)));
        assert!(far.target_lost, "500 m > TraceDist 100");
        assert_eq!(far.action, MissileAction::Straight);

        let mut near = test_missile(flight, 2, Vec3::ZERO, Vec3::NEG_Z, None);
        near.step_tick(Some(Vec3::new(0.0, 0.0, -50.0)));
        assert!(!near.target_lost);
    }

    // `HeightActStartDist` +0x60 / `HeightActID` +0x64: 0x828ea038 triggers
    // after falling the configured distance from launch.
    #[test]
    fn missile_height_action_triggers_after_descent() {
        let mut flight = missile_test_flight();
        flight.height_act_start_dist = 20.0;
        flight.height_act = MissileAction::SelfDestruct;
        let mut missile = test_missile(
            flight,
            1,
            Vec3::new(0.0, 100.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
            None,
        );
        let mut detonated = false;
        for _ in 0..40 {
            match missile.step_tick(None) {
                Some((delta, _)) => missile.position += delta,
                None => {
                    detonated = missile.detonate;
                    break;
                }
            }
        }
        assert!(detonated, "SelfDestruct height action must fire at 20 m");
        assert!(missile.height_action_done);
    }

    // `CloseActStartDist` +0x58 / `CloseActStartFrame` +0x5e / `CloseActID`
    // +0x5c: 0x828eaac0 fires once both gates are met; split count feeds
    // `ShootBulletID` children.
    #[test]
    fn missile_close_action_matches_distance_and_frame() {
        let mut flight = missile_test_flight();
        flight.close_act = MissileAction::ShootThenDie;
        flight.close_act_start_dist = 50.0;
        flight.close_act_start_frame = 10.0;
        flight.split = Some(MissileSplit {
            arise_id: 1,
            count: 3,
            ..Default::default()
        });
        let mut missile = test_missile(flight, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        for _ in 0..10 {
            missile.step_tick(Some(Vec3::new(0.0, 0.0, -20.0)));
        }
        assert_eq!(missile.action, MissileAction::ShootThenDie);
        assert_eq!(missile.pending_fire, 3);
    }

    // `CrowdType` +0x67 and `GroupCtrl*` +0x68..+0x6b: 0x829b17a0 interpolates
    // min/max spread, 0x829b1dc8 fans the salvo around the target.
    #[test]
    fn missile_crowd_spread_fans_salvo() {
        let mut flight = missile_test_flight();
        flight.crowd = MissileCrowd::Circle;
        flight.group_ctrl_min_spread = 5.0;
        flight.group_ctrl_max_spread = 50.0;
        flight.group_ctrl_spread_dist = 100.0;
        flight.trace_turn_deg_s = 1440.0;
        flight.trace_dist = 800.0;
        flight.trace_ang_deg = 180.0;
        flight.lock_dist = 800.0;
        flight.lock_ang_deg = 180.0;

        let mut left = test_missile(flight, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        left.group_index = 0;
        left.group_count = 2;
        let mut right = test_missile(flight, 2, Vec3::ZERO, Vec3::NEG_Z, None);
        right.group_index = 1;
        right.group_count = 2;
        left.step_tick(Some(Vec3::new(0.0, 0.0, -50.0)));
        right.step_tick(Some(Vec3::new(0.0, 0.0, -50.0)));
        assert!(
            left.velocity.x * right.velocity.x < 0.0,
            "circle crowd indices must fan to opposite sides: {} vs {}",
            left.velocity.x,
            right.velocity.x
        );
    }

    // `PerfRandomRate` +0x70: randomises acceleration/homing from the shot seed.
    #[test]
    fn missile_perf_random_rate_scales_performance() {
        let mut base = missile_test_flight();
        base.accel = 60.0;
        let steady = test_missile(base, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        assert!((steady.perf_scale - 1.0).abs() < 1e-6);

        let mut random = base;
        random.perf_random_rate = 0.5;
        let mut rolled = test_missile(random, 2, Vec3::ZERO, Vec3::NEG_Z, None);
        assert!((0.5..=1.5).contains(&rolled.perf_scale));
        rolled.step_tick(None);
        let mut plain = test_missile(base, 3, Vec3::ZERO, Vec3::NEG_Z, None);
        plain.step_tick(None);
        assert!((rolled.velocity.length() - plain.velocity.length()).abs() > 1e-4);
    }

    // `BulletWeight` +0x74: heavier bullets change speed more slowly, gravity
    // is unchanged.
    #[test]
    fn missile_bullet_weight_slows_speed_change_only() {
        let mut light = missile_test_flight();
        light.accel = 60.0;
        light.bullet_weight = 1.0;
        let mut heavy = light;
        heavy.bullet_weight = 10.0;
        let mut a = test_missile(light, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        let mut b = test_missile(heavy, 2, Vec3::ZERO, Vec3::NEG_Z, None);
        a.step_tick(None);
        b.step_tick(None);
        let da = a.velocity.length() - 100.0;
        let db = b.velocity.length() - 100.0;
        assert!((da - db * 10.0).abs() < 1e-3, "{da} vs {db}");

        let mut gl = missile_test_flight();
        gl.before_accel_gravity = 10.0;
        gl.accel_start_frame = 10.0;
        let mut gh = gl;
        gh.bullet_weight = 10.0;
        let mut ga = test_missile(gl, 3, Vec3::ZERO, Vec3::NEG_Z, None);
        let mut gb = test_missile(gh, 4, Vec3::ZERO, Vec3::NEG_Z, None);
        ga.step_tick(None);
        gb.step_tick(None);
        assert!((ga.velocity.y - gb.velocity.y).abs() < 1e-5);
    }

    // `bFollowBulletVel` +0x41: false keeps the launch heading before the
    // action starts; true lets the velocity vector (including gravity) define it.
    #[test]
    fn missile_follow_bullet_vel_controls_pre_action_heading() {
        let mut flight = missile_test_flight();
        flight.act_start_frame = 100.0;
        flight.accel_start_frame = 10.0;
        flight.before_accel_gravity = 10.0;
        flight.follow_bullet_vel = false;
        let mut locked_heading = test_missile(flight, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        flight.follow_bullet_vel = true;
        let mut velocity_heading = test_missile(flight, 2, Vec3::ZERO, Vec3::NEG_Z, None);
        for _ in 0..5 {
            locked_heading.step_tick(None);
            velocity_heading.step_tick(None);
        }
        let a = Vec3::new(locked_heading.velocity.x, 0.0, locked_heading.velocity.z).length();
        let b = Vec3::new(
            velocity_heading.velocity.x,
            0.0,
            velocity_heading.velocity.z,
        )
        .length();
        assert!(
            a > b + 1e-3,
            "fixed heading {a} should exceed velocity heading {b}"
        );
    }

    // `StdActID` +0x40: straight action ignores the target.
    #[test]
    fn missile_std_act_straight_ignores_target() {
        let mut flight = missile_test_flight();
        flight.std_act = MissileAction::Straight;
        flight.lock_dist = 800.0;
        flight.lock_ang_deg = 180.0;
        flight.trace_dist = 800.0;
        flight.trace_ang_deg = 180.0;
        flight.trace_turn_deg_s = 1440.0;
        let mut missile = test_missile(flight, 1, Vec3::ZERO, Vec3::NEG_Z, None);
        for _ in 0..5 {
            missile.step_tick(Some(Vec3::new(50.0, 0.0, -20.0)));
        }
        assert_eq!(missile.action, MissileAction::Straight);
        assert!(missile.velocity.x.abs() < 1e-5);
    }

    // `bShootable` +0x04 / `bCanGoWater` +0x05 / `bInterceptable` +0x07 are
    // copied from BULLET_MISSILE_ST.
    // `BulletExplosionSt.DamageFrame` (+0x28) is the sphere growth window: `0x828e7278`
    // interpolates InitRadius (+0x20) -> MaxRadius (+0x24) at elapsed/DamageFrame.
    #[test]
    fn explosion_radius_grows_from_init_to_max_over_damage_frame() {
        let blast = impact_blast_from_bullet(4010).expect("explosion row 4010");
        assert_eq!(blast.init_radius, 15.0);
        assert_eq!(blast.radius, 20.0);
        assert_eq!(blast.damage_frame, 5.0);
        assert!((blast.explosion_radius_at(0) - 15.0).abs() < 1e-4);
        assert!((blast.explosion_radius_at(3) - 18.0).abs() < 1e-4);
        assert!((blast.explosion_radius_at(5) - 20.0).abs() < 1e-4);
        // Beyond the window the 360 clamps t to 1.0.
        assert!((blast.explosion_radius_at(60) - 20.0).abs() < 1e-4);
    }

    // `0x828e72e0`: damage scale = clamp(1 - elapsed/DamageFrame, 0, 1), floored at
    // MinEffectRate (+0x3d) * 0.01 (`0x820026d0` = 0.01).
    #[test]
    fn explosion_damage_decays_to_min_effect_rate() {
        let decay = impact_blast_from_bullet(4010).expect("explosion row 4010");
        assert_eq!(decay.min_effect_rate, 0);
        assert!((decay.explosion_scale_at(0) - 1.0).abs() < 1e-4);
        assert!((decay.explosion_scale_at(5) - 0.0).abs() < 1e-4);

        // Row 4000 has MinEffectRate 100: the floor keeps the full scale.
        let floored = impact_blast_from_bullet(4000).expect("explosion row 4000");
        assert_eq!(floored.min_effect_rate, 100);
        assert!((floored.explosion_scale_at(5) - 1.0).abs() < 1e-4);
        assert!((floored.explosion_scale_at(10) - 1.0).abs() < 1e-4);
    }

    // `DamageHitCount` (+0x3c) is read by `0x8298fd00` into `0x8298fea0`; 0 means the single
    // initial blast (`0x829a8a28` only repeats hits when a nonzero count was stored).
    #[test]
    fn explosion_hit_count_schedules_repeated_hits() {
        let single = impact_blast_from_bullet(4999).expect("explosion row 4999");
        assert_eq!(single.damage_hit_count, 0);
        assert_eq!(single.explosion_hits(), vec![(0, 1.0)]);

        let repeated = BULLET_BULLETEXPLOSION_BIN
            .iter()
            .find(|r| r.data.damage_hit_count > 0)
            .expect("explosion row with DamageHitCount");
        let blast = impact_blast_from_bullet(repeated.id).expect("explosion row");
        let hits = blast.explosion_hits();
        assert_eq!(hits.len(), repeated.data.damage_hit_count as usize);
        for (tick, scale) in hits {
            assert!(tick <= blast.explosion_frames());
            assert!((scale - blast.explosion_scale_at(tick)).abs() < 1e-6);
        }
    }

    // `BulletAriseSt.DamagePierce` (+0x11) is carried into the 0x34-byte arise
    // wrapper at +0x21 by `0x829c1220` (byte 1 of the +0x20 damage word), then
    // `0x8298f1f8` copies it to spawn +0x3d and `0x8298c868` to actor +0x2c5.
    // `0x8298c468` returns 0 when +0x2c5 is nonzero, so the hit sphere skips
    // bullet-vs-bullet collision (`0x8298aeb8` -> `0x8298b5c0` / `0x8298d888`).
    #[test]
    fn arise_damage_pierce_reads_the_bullet_arise_column() {
        let pierced = BULLET_BULLETARISE_BIN
            .iter()
            .find(|r| r.data.damage_pierce != 0)
            .expect("arise row with DamagePierce");
        assert!(arise_damage_pierce(pierced.id));
        let plain = BULLET_BULLETARISE_BIN
            .iter()
            .find(|r| r.data.damage_pierce == 0)
            .expect("arise row without DamagePierce");
        assert!(!arise_damage_pierce(plain.id));
        // Category-11 `arise_id` (+0x144) is the fire-path wrapper row: the Huge
        // Cannon (part 610) points at arise 99615, whose DamagePierce is 1.
        let arise = part_field(610, 11, "arise_id") as u32;
        assert_eq!(arise, 99615);
        assert!(arise_damage_pierce(arise));
        assert!(gun_from_category(610, 11, 1).damage_pierce);
        // A category-10 gun has no category-11 arise row.
        assert!(!gun(1720).damage_pierce);
    }

    // `0x8298f7b0` behavior-4 case at `0x8298f90c` reads FlashRange (+0x30) / FlashTime
    // (+0x34) and passes them to the flash ctor `0x828e73b0`, which stores them at +0x10/+0x14.
    #[test]
    fn explosion_flash_fields_come_from_row() {
        let blast = impact_blast_from_bullet(4999).expect("explosion row 4999");
        assert_eq!(blast.flash_range, 150.0);
        assert_eq!(blast.flash_time, 5.0);
    }

    // `0x8298f730`: bWireThrough (+0x6) selects `0x20100004` (wire layer) over `0x20000000`.
    #[test]
    fn explosion_wire_through_selects_wire_collision_layer() {
        let solid = impact_blast_from_bullet(4000).expect("explosion row 4000");
        assert!(!solid.wire_through);
        assert_eq!(solid.collision_filter(), 0x2000_0000);

        let wire = BULLET_BULLETEXPLOSION_BIN
            .iter()
            .find(|r| r.data.b_wire_through != 0)
            .expect("explosion row with bWireThrough");
        let blast = impact_blast_from_bullet(wire.id).expect("explosion row");
        assert!(blast.wire_through);
        assert_eq!(blast.collision_filter(), 0x2010_0004);
    }

    // `0x8295bce8` Gene launch path: the `BULLET_LAUNCH_ENEMY_ST` row at owner +0x58+0x20
    // supplies BehaviorName (+0x20), ModelName (+0x30) and LogicName (+0x40); the entity
    // name is `%s_Gene` (`0x820b615c`) from ModelName and the three strings reach the enemy
    // spawn request (`0x829952e8` -> `0x829947f0` -> `0x8294ec30`, +0x150/+0x290/+0x3c0).
    #[test]
    fn launch_enemy_spec_reads_the_three_name_columns() {
        // 6000 `射出敵：e1040_自律（小）`.
        let gene = launch_enemy_spec_from_bullet(6000).expect("launch-enemy row 6000");
        assert_eq!(gene.behavior_name, "auto");
        assert_eq!(gene.model_name, "e1040");
        assert_eq!(gene.logic_name, "e1040_gene");
        assert_eq!(gene.spawn_name(), "e1040_Gene");
        assert_eq!(
            gene.model_asset(),
            "model/ene/e1040/e1040_m.bnd.dcx|e1040.flv"
        );
        assert_eq!(gene.anim_binder(), "model/ene/e1040/e1040_a.bnd.dcx");
        assert_eq!(
            gene.logic_script().as_deref(),
            Some("script/enemy/e1040_gene.lc")
        );
        assert_eq!(
            gene.spawn_request(),
            LaunchEnemySpawn {
                spawn_name: "e1040_Gene".into(),
                behavior_name: "auto",
                model_name: "e1040",
                logic_name: "e1040_gene",
            }
        );

        // 6010 `増援敵：e0010_ATKMT` uses the ATK-MT behavior and the e0010 AI logic.
        let mt = launch_enemy_spec_from_bullet(6010).expect("launch-enemy row 6010");
        assert_eq!(
            (mt.behavior_name, mt.model_name, mt.logic_name),
            ("atk-mt", "e0010", "e0010")
        );
        assert_eq!(mt.logic_script().as_deref(), Some("script/enemy/e0010.lc"));

        // 8000 `セントリーガン ガトリング１` has an empty LogicName -> default logic.
        let sentry = launch_enemy_spec_from_bullet(8000).expect("launch-enemy row 8000");
        assert_eq!(
            (sentry.behavior_name, sentry.model_name),
            ("sg-gat1", "e8000")
        );
        assert_eq!(sentry.logic_name, "");
        assert_eq!(sentry.logic_script(), None);
        assert_eq!(sentry.spawn_name(), "e8000_Gene");
    }

    // Every launch-enemy BehaviorName is a real `EnemyCommonSt.behavior_name` tag: the 360
    // spawn request stores it at +0x150 and the enemy behavior factory selects the class by
    // that tag (the normal enemy generator builds the same request in `0x82994018`).
    #[test]
    fn launch_enemy_behavior_names_are_enemy_common_tags() {
        use std::collections::BTreeSet;
        let tags: BTreeSet<&str> = ENEMY_ENEMYCOMMON_BIN
            .iter()
            .map(|row| row.data.behavior_name)
            .collect();
        for row in PARAM_ENEMY_BULLET_BULLETLAUNCHENEMY_BIN {
            assert!(
                tags.contains(row.data.behavior_name),
                "row {} behavior {:?} not in enemycommon",
                row.id,
                row.data.behavior_name
            );
        }
    }

    // The launch-enemy model stems resolve to the shipped enemy binder/FLVER and animation
    // binders; the 360 model cache builds the same `model_ene:\%s\%s` path at `0x82b4dc80`
    // and `0x82306400`.
    #[test]
    fn launch_enemy_models_resolve_the_enemy_binders() {
        let gene = launch_enemy_spec_from_bullet(6000).expect("launch-enemy row 6000");
        let mesh = acvd_data::assets_in("model/ene/e1040/e1040_m.bnd.dcx");
        assert!(mesh.iter().any(|a| a.name == "e1040.flv"));
        assert!(!acvd_data::assets_in(&gene.anim_binder()).is_empty());
        let sentry = launch_enemy_spec_from_bullet(8000).expect("launch-enemy row 8000");
        assert!(!acvd_data::assets_in(&sentry.anim_binder()).is_empty());
    }

    // `0x828e7f38` glue controller / `0x828e8848` state dispatch. The four formerly-UNWIRED
    // columns are `GluedProximityFuseRange` +0x30, `SearchVolAng` +0x34,
    // `SearchVolDist` +0x38 and `ShootInterval` +0x45.
    #[test]
    fn glue_spec_reads_the_four_live_columns() {
        // 4150000 `カブラカン用近接信管地雷テスト`: fuse 100 m, no search, one shot.
        let mine = glue_spec_from_bullet(4150000).expect("glue row 4150000");
        assert_eq!(mine.fuse_radius(), 100.0);
        assert_eq!(mine.search_range(), 0.0);
        assert_eq!(mine.search_half_angle_deg(), 0.0);
        assert_eq!(mine.shoot_interval_seconds(), None);

        // 35010 `イクバール トラップ１`: ±90 deg / 200 m search, 255-frame salvo interval.
        let trap = glue_spec_from_bullet(35010).expect("glue row 35010");
        assert_eq!(trap.search_half_angle_deg(), 90.0);
        assert_eq!(trap.search_range(), 200.0);
        assert!((trap.search_cone_cos() - 0.0).abs() < 1e-6);
        assert_eq!(trap.salvo_count(), 0);
        assert!((trap.shoot_interval_seconds().unwrap() - 4.25).abs() < 1e-6);
    }

    // `0x828e8488`: `SearchVolAng` is a half-angle in degrees (`0x8371c0e8` = deg2rad) and
    // `SearchVolDist` is a metre range; the nearest target inside both wins.
    #[test]
    fn glue_search_uses_search_angle_and_distance() {
        let spec = GlueSpec {
            search_vol_ang: 90.0,
            search_vol_dist: 200.0,
            shoot_bullet_id: 10,
            once_shoot_count: 3,
            ..GlueSpec::default()
        };
        let mut glue = Glue::new(spec, Vec3::ZERO, Vec3::NEG_Z, 0.0);
        glue.attach(Vec3::ZERO, Vec3::NEG_Z);

        assert_eq!(
            glue.search_target(&[(NetId(1), Vec3::new(0.0, 0.0, -199.0))]),
            Some(NetId(1))
        );
        assert_eq!(
            glue.search_target(&[(NetId(1), Vec3::new(0.0, 0.0, -201.0))]),
            None
        );
        // 45 deg off the cone axis is inside a 90 deg half-angle.
        let off_axis = Vec3::new(100.0, 0.0, -100.0);
        assert_eq!(glue.search_target(&[(NetId(2), off_axis)]), Some(NetId(2)));
        // Straight behind (180 deg) is outside.
        assert_eq!(
            glue.search_target(&[(NetId(3), Vec3::new(0.0, 0.0, 100.0))]),
            None
        );
        // Nearest of two valid targets.
        let near = NetId(4);
        let far = NetId(5);
        assert_eq!(
            glue.search_target(&[
                (far, Vec3::new(0.0, 0.0, -180.0)),
                (near, Vec3::new(0.0, 0.0, -20.0)),
            ]),
            Some(near)
        );
    }

    // `0x828e8038` -> `0x828ef760`: `GluedProximityFuseRange` (+0x30) is the post-attach
    // fuse radius; crossing it releases the payload before `BulletLaunchDelayFrame` (+0x3c).
    #[test]
    fn glue_fuse_range_gates_the_payload() {
        let spec = GlueSpec {
            bullet_id: 77,
            bullet_launch_delay_frame: 600,
            glued_proximity_fuse_range: 100.0,
            ..GlueSpec::default()
        };
        let mut glue = Glue::new(spec, Vec3::ZERO, Vec3::NEG_Z, 0.0);
        glue.attach(Vec3::ZERO, Vec3::NEG_Z);

        // Outside 100 m: the 10 s payload delay has not elapsed.
        let outside = [(NetId(1), Vec3::new(0.0, 0.0, -101.0))];
        assert!(!glue.fuse_triggered(&outside));
        assert_eq!(glue.step_attached(1.0 / 60.0, &outside), GlueStep::None);

        // Inside 100 m: the fuse triggers the payload immediately.
        let inside = [(NetId(1), Vec3::new(0.0, 0.0, -99.0))];
        assert!(glue.fuse_triggered(&inside));
        assert!(matches!(
            glue.step_attached(1.0 / 60.0, &inside),
            GlueStep::Payload { bullet_id: 77, .. }
        ));
    }

    // `0x828de278`: `ShootInterval` (+0x45) is scaled by 1/60 (`0x82004408`); 0 stores
    // `-1.0` (`0x82000fc8`) and fires one salvo. `0x828de0c8` emits OnceShootCount children.
    #[test]
    fn glue_salvo_interval_uses_shoot_interval_frames() {
        let spec = GlueSpec {
            search_vol_ang: 90.0,
            search_vol_dist: 200.0,
            shoot_bullet_id: 10,
            once_shoot_count: 3,
            shoot_interval: 255,
            shoot_speed: 20.0,
            ..GlueSpec::default()
        };
        let mut glue = Glue::new(spec, Vec3::ZERO, Vec3::NEG_Z, 0.0);
        glue.attach(Vec3::ZERO, Vec3::NEG_Z);
        let targets = [(NetId(1), Vec3::new(0.0, 0.0, -50.0))];

        // First attached tick switches to Burst; the next tick fires the salvo.
        assert_eq!(glue.step_attached(1.0 / 60.0, &targets), GlueStep::None);
        assert!(matches!(
            glue.step_attached(1.0 / 60.0, &targets),
            GlueStep::Salvo {
                bullet_id: 10,
                count: 3,
                speed: 20.0,
                ..
            }
        ));

        // 4.0 s later the 4.25 s interval has not elapsed.
        assert_eq!(glue.step_attached(4.0, &targets), GlueStep::None);
        // Remaining 0.25 s completes the interval.
        assert!(matches!(
            glue.step_attached(0.25, &targets),
            GlueStep::Salvo { count: 3, .. }
        ));

        // Interval 0 is one salvo only.
        let one_shot = GlueSpec {
            search_vol_ang: 90.0,
            search_vol_dist: 200.0,
            shoot_bullet_id: 10,
            once_shoot_count: 1,
            shoot_interval: 0,
            ..GlueSpec::default()
        };
        let mut glue = Glue::new(one_shot, Vec3::ZERO, Vec3::NEG_Z, 0.0);
        glue.attach(Vec3::ZERO, Vec3::NEG_Z);
        let _ = glue.step_attached(1.0 / 60.0, &targets);
        assert!(matches!(
            glue.step_attached(1.0 / 60.0, &targets),
            GlueStep::Salvo { count: 1, .. }
        ));
        assert_eq!(glue.phase, GluePhase::Spent);
    }

    // `BulletBladeSt.damage_hit_count_map` (+0x22) is loaded into the blade spec; the
    // 360 impact dispatcher `0x8298fd00` behavior 5 reads +0x22 and `0x8298fea0`
    // stores it at +0x35 for the per-map-victim hit gate `0x829a8a28`.
    #[test]
    fn blade_spec_reads_damage_hit_count_map() {
        let row = find(BULLET_BULLETBLADE_BIN, 10063).expect("bulletblade row 10063");
        let (kind, _, _, blade, _) = flight_or_blade(10063, 0.0, DamageType::Te, 0);
        assert_eq!(kind, Kind::Blade);
        let spec = blade.expect("blade spec");
        assert_eq!(spec.max_hits, 3);
        assert_eq!(spec.max_map_hits, row.data.damage_hit_count_map.max(1));
        assert_eq!(spec.max_map_hits, 3);
    }

    // `0x828e8218` state-3 flight: row +0x24 AirCP applies drag and row +0x28 Gravity
    // subtracts `gravity / 60` per tick; row +0x2c LifeTimeFrame bounds the flight.
    #[test]
    fn glue_flight_uses_air_cp_gravity_and_lifetime() {
        let spec = GlueSpec {
            air_cp: 0.0,
            gravity: 1.1,
            life_time_frame: 60,
            ..GlueSpec::default()
        };
        let mut glue = Glue::new(spec, Vec3::ZERO, Vec3::NEG_Z, 100.0);
        let delta = glue.step_flight(1.0 / 60.0).expect("first flight tick");
        assert!((delta.z + 100.0 / 60.0).abs() < 1e-5);
        assert!((glue.velocity.y + 1.1).abs() < 1e-5);
        assert!((glue.life - 59.0 / 60.0).abs() < 1e-5);

        // Lifetime 60 frames = 1 s.
        for _ in 1..60 {
            let _ = glue.step_flight(1.0 / 60.0);
        }
        assert!(glue.step_flight(1.0 / 60.0).is_none());
        assert_eq!(glue.phase, GluePhase::Spent);
    }
}
