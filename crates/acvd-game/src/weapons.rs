//! Hand-weapon fire: each arm slot reads its `acvparts.bin` firing fields
//! (`sheets/ac_part_fields.csv` category 10) and spawns a tracer that flies with the matching
//! `bullet/bulletrigid.bin` or `bullet/bulletenergy.bin` row. Blades and missiles are not fired
//! yet. Shots leave the weapon-root joint along `Pilot::aim_direction` (no upper-body aim).
//!
//! A hand part's `*_a.bnd.dcx` clips are `a00_000` stowed, `a00_001` deploy, `a00_002` fire and
//! `a00_003` stow (`ready_position` on that sheet). A weapon with `ready_position` and a deploy
//! clip stays stowed until fire is held, plays the deploy to its end before the first shot, and
//! plays the stow when fire is released. Any weapon with a fire clip restarts it on each shot.
//! The 360 part shoot handler `0x8289de30` requests the arm clip for the shoulder slot (`0xe`,
//! `0x82882b58`) every frame its trigger is held; `AimArm` `0x8284a570` requests it (`0x82882ad0`)
//! for a held hand weapon. The arm part's `a00_001` / `a00_003` play on that side while either is
//! active, but only on the bones the clip actually moves (the shoulder pads). The other tracks are a two-key
//! identity hold; writing them would plant the arm on the bind and erase the body stance.
//! Every ready weapon also plays the body clips in
//! `sheets/ac_states.csv` (`sniper_ready_*`, then `sniper_stow_*`); their blend rows are named
//! キャノン構え / キャノン解除. A sniper rifle (`weapon_kind` 5, no `ready_position`) does not.
//! Holding fire raises that arm (`ArmAim`): `*_arm01` turns the barrel onto the aim, and it
//! lowers again about a second after fire is let go.
//! Every shot kicks the arm with the `param/jcondata.bin` control the 360 registers for that slot
//! (`0x8287f2d8`): `sniper_$(LR)` for a sniper rifle, `gun_$(LR)` for any other hand weapon.
//! Effects come from the `param/acweaponsfxparam.bin` row named by the part's `hit_id` (row 1
//! when it has none): the muzzle flash at the weapon's effect point 101, the bullet effect on
//! the shot, and the `param/bullethitsfxparam.bin` `default2` effect where it hits the ground
//! (collision triangles keep no material). The shot sound is the `acweaponsoundparam` row with
//! that same `hit_id` (`w%08d`); a missing row plays cue 299, and a shoot id ≤ 0 is silent.

use acvd_data::generated::ac_unit::{
    AcAssemblyDesignSt, PARAM_ACMOTION_BIN, PARAM_ARMWEAPONAIMINFO_BIN,
};
use acvd_data::generated::bullet::{
    BullethitParamSt, BULLET_BULLETARISE_BIN, BULLET_BULLETBLADE_BIN, BULLET_BULLETENERGY_BIN,
    BULLET_BULLETEXPLOSION_BIN, BULLET_BULLETMISSILE_BIN, BULLET_BULLETRIGID_BIN,
    BULLET_BULLETSTATUSERROR_BIN, PARAM_BULLETHITSEPARAM_BIN, PARAM_BULLETHITSFXPARAM_BIN,
    PARAM_ENEMY_BULLET_ENEMYBULLETENERGY_BIN, PARAM_ENEMY_BULLET_ENEMYBULLETMISSILE_BIN,
    PARAM_ENEMY_BULLET_ENEMYBULLETRIGID_BIN,
};
use acvd_data::generated::ctrl::AcCtrlParam;
use acvd_data::generated::sfx::{PARAM_ACWEAPONSFXPARAM_BIN, PARAM_ENEMYWEAPONSFXPARAM_BIN};
use acvd_data::generated::sound::{
    PARAM_ACSOUNDPARAM_BIN, PARAM_ACWEAPONSOUNDPARAM_BIN, PARAM_ENEMYWEAPONSOUNDPARAM_BIN,
};
use acvd_data::generated::tuning::NEW_AC_BEHAVIOR;
use acvd_data::{ac_state, find, part_field};
use acvd_formats::reader::Be;
use acvd_formats::vfs::{self, Disc};
use acvd_formats::{acv_parts, ani, jcon, tae};
use acvd_render::Rig;
use acvd_sim::weapons as simw;
use bevy::audio::AudioSource;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;

use crate::assemble::Placement;
use crate::collision::{Collision, GroundSurface, HmdMaterial, RayFilter, RAY_HALF};
use crate::control::{BladeLaunch, BladePhase, Held, Pilot, Piloting, ReadyCamera};
use crate::damage::{self, DamageType, PlayerHealth, SpeedWeightScale};
use crate::hud::Status;
use crate::pose::{self, Driven, Motion};
use crate::sfx::{BladeSegment, EffectPoint, Sfx};
use crate::sound::{self, Cues};
use crate::targets::{Target, TargetHealth};

/// Hand-weapon muzzle effect point (FLVER dummy colour byte 1 on the arm weapons, 360 `0x8288f280`).
const MUZZLE_POINT: u8 = 101;
/// Hand-weapon cartridge ejection port dummy (`0x6f` = 111, registered in `0x8288f280` at `+0xfc`;
/// spawned by `0x829bee70` -> `0x82892df0` -> `0x82b88a78` at scale 1.0, `private/xenia/fx_polish.jsonl`).
const CARTRIDGE_POINT: u8 = 111;
/// Uniform scale the muzzle effect plays at on the 360 (`0x829c0160` -> `0x829bf848` ->
/// `0x829bfb48` -> `0x829bef38` -> `AcSfxCtrl` vtable `+0x08` = `0x82891f08` -> `0x82b88a78`).
/// `SfxRequest` (`0x82b88e88`, `DAT_82000fc4`) initializes `+0x30` scale = `1.0` and `0x82891f08`
/// never rescales it (verified `[r4+0x30]:f32 = 1.0` on all shots in `private/xenia/fx_polish.jsonl`
/// and `fx_polish2.jsonl`; f0001218's oversized 20 m card was action 107
/// `FXParticleAppearance_RadialBlur`, `0x835b3658`, not a world-space billboard).
const MUZZLE_SCALE: f32 = 1.0;

/// Game ticks per second (`DAT_82004408` = 1/60):
/// - `reload_time` (`+344`, `0x8247cb80`) is in 60 Hz ticks (`0x8286bd00` multiplies by `1/60`).
/// - `init_speed` (`+328`, `0x8247cbf8`) is in m/s (`0x8247dfc8`, `0x828a3294`, `0x829c0764`
///   multiply by `1/60` for m/tick).
/// - `BulletRigidSt.gravity` (`+0x2c`, `0x8247ce08`) is in m/s per 60 Hz tick (`0x8247dfc8` and
///   `0x828dd580` multiply by `1/60` for m/tick²).
const TICK_RATE: f32 = 60.0;
/// `BulletRigidSt` / `BulletEnergySt` `max_speed_km_h` (`+0x1a`) and `min_speed_km_h` (`+0x1c`)
/// are in km/h (`0x828dd460` / `0x828dd49c` multiply by `DAT_8200d118` = `1 / 216` = `1 / (3.6 * 60)`).
const KMH_PER_MS: f32 = 3.6;
/// Range beyond `damp_range` where damage decay reaches `min_power_rate`
/// (`0x820466cc` = 2000.0 m, passed by `0x8298be98` to `0x827ca448`).
const MAX_DECAY_RANGE: f32 = 2000.0;
/// Tracer lifetime in seconds; not game data.
const MAX_LIFE: f32 = 5.0;
/// Shoot id `FUN_82891e18` writes when the weapon has no `acweaponsoundparam` row.
const DEFAULT_SHOOT: i16 = 0x12B;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hand {
    Right,
    Left,
}

/// The two hand weapons, two bay weapons, shoulder unit, and optional Overed Weapon (`back_r`)
/// of the shown design.
/// `hands` / `bays` are `[right, left]`. When `weapon_arm` is true (`acvparts` cat-2 byte
/// `+0x13c == 1`, `0x824793c8`), the normal hand weapons stay equipped: while the arm is
/// stowed they are the active guns, and while it deploys they fold on their own `a00_003`
/// clip (no rack exists). Only `bays`, `shoulder`, and the Overed Weapon are suppressed.
/// Verification only: inject one real Weapon Switch edge so a `--shot` run can capture the
/// deploy in progress without holding the R modifier (which would suppress fire for the whole
/// run). With `--shot`, the edge fires half a deploy before the screenshot, so the capture lands
/// in `Deploying`; `--test-weapon-switch-stow` instead starts at readiness and adds the reverse
/// edge once the arm reaches a deployed phase. Neither hook alters state directly.
#[derive(Resource, Default)]
pub struct TestWeaponSwitch {
    pub deploy: bool,
    pub stow_after_deploy: bool,
}

#[derive(Component)]
pub struct Armament {
    pub hands: [Gun; 2],
    /// Unified built-in category-10 weapon-arm record (`0x82479668` -> `0x8247e090`).
    pub weapon_arm_gun: Gun,
    /// Cat-2 arms part ID (`am7020`..`am7620`), selecting the model's FFX dummy sockets.
    pub weapon_arm_part: u16,
    pub bays: [Gun; 2],
    pub shoulder: Gun,
    /// Equipped Overed Weapon (`AC_ASSEMBLY_DESIGN_ST.back_r`, category 11, slot 12) and its
    /// live 360 state machine (`0x82885c40..0x82886948`).
    pub overed: Option<OveredWeaponState>,
    /// True when the equipped arms are weapon arms (`0x824793c8`).
    pub weapon_arm: bool,
    /// Authoritative 360 unfold/ready/fire lockout state (same type the server simulates).
    pub weapon_arm_state: acvd_sim::weapons::WeaponArmState,
    /// Rising-edge latch for the Weapon Switch / Bay Swap input.
    pub prev_weapon_switch: bool,
    /// Fractional 60 Hz accumulator so a high-refresh render loop does not run the arm
    /// transform clips at 120/144 Hz.
    pub weapon_arm_accum: f32,
    /// Queued shoulder salvo rounds (`Some(target)` for locked missiles, `None` for dumbfire/rockets).
    pub salvo: Vec<Option<Entity>>,
    /// Remaining 60 Hz ticks before the next missile/round leaves the shoulder pod.
    pub salvo_timer: f32,
    /// Counter within the current salvo for alternating left/right launch fan-out.
    pub salvo_index: u32,
    /// Queued missile/rocket salvo rounds for missile weapon arms (`am7210`/`7220`/`7230`).
    pub arm_salvo: Vec<Option<Entity>>,
    /// Remaining 60 Hz ticks before the next weapon-arm salvo round leaves the pod.
    pub arm_salvo_timer: f32,
    /// Counter within the current weapon-arm salvo for alternating right/left barrel muzzles.
    pub arm_salvo_index: u32,
}

/// Hand-weapon firing mode derived from `acvparts.bin` category-10 sub-record fields
/// (`0x823c7260`, `0x82475b00` / `0x8247d6e0` `charge_time` at `+0x3e`, `0x82475c98` `fire_mode`
/// at `+0x03`, `burst_count` at `+0x1d`, `burst_wait` at `+0x20`, `burst_interval` at `+0x22`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FireMode {
    /// Continuous automatic fire while trigger is held (rifles, gatlings, autocannons, etc.).
    #[default]
    Auto,
    /// Simultaneous multi-pellet cone spread per shot (shotguns, pulse guns/cannons, scatter cannons).
    PelletSpread,
    /// Multi-round sequential burst per trigger pull (burst rifles kind 6 `710..6520`, burst handguns).
    Burst,
    /// Hold trigger to charge up to `charge_time` ticks (`sub +0x3e`), release to fire
    /// (all 26 charge weapons: kind 11 laser rifles, kind 17 rail cannons, kind 22 laser cannons).
    Charge,
}

/// Result of stepping one weapon's trigger state for a frame (`Gun::step_trigger`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TriggerAction {
    None,
    /// Rising edge of a charge hold (plays `acweaponsoundparam.charge`).
    StartCharge,
    /// Fire `pellets` projectile(s) with damage/speed multiplier `power_scale`.
    Fire {
        power_scale: f32,
        pellets: usize,
    },
}

/// Secondary AoE explosion blast spawned on projectile/missile impact (`BULLET_ARISE_ST` ->
/// `BULLET_EXPLOSION_ST` / `BULLET_STATUS_ERROR_ST`; e.g. Huge Cannon `99615` 50 m,
/// Multiple Pulse `99815` 30 m TE sphere, Giga Missile `101010` 100 m mega-blast).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImpactBlast {
    /// `BulletExplosionSt.MaxRadius` (+0x24).
    pub radius: f32,
    /// `BulletExplosionSt.InitRadius` (+0x20).
    pub init_radius: f32,
    /// `BulletExplosionSt.DamageFrame` (+0x28), 60 Hz frames.
    pub damage_frame: f32,
    /// `BulletExplosionSt.DamageHitCount` (+0x3c); 0 = one initial hit.
    pub damage_hit_count: u8,
    /// `BulletExplosionSt.MinEffectRate` (+0x3d), percent.
    pub min_effect_rate: u8,
    /// `BulletExplosionSt.FlashRange` (+0x30), metres.
    pub flash_range: f32,
    /// `BulletExplosionSt.FlashTime` (+0x34), seconds.
    pub flash_time: f32,
    /// `BulletExplosionSt.bWireThrough` (+0x6).
    pub wire_through: bool,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    pub hit_fx: i32,
    pub hit_se: i16,
}

/// Static specification of an equipped Overed Weapon (`param/acvparts.bin` category 11, slot 12,
/// initialized by 360 `0x82858948` -> `0x82886418` -> `0x82885bf0`).
#[derive(Clone, Copy, Debug)]
pub struct OveredWeaponSpec {
    pub part_id: u16,
    /// Category-11 `+0x1a0`: `1` Grind Blade, `3` Mass Blade, `6` Huge Cannon,
    /// `8` Multiple Pulse, `10` Giga Missile, `60` Mega Blade.
    pub ow_type: u32,
    pub gun: Gun,
    /// Secondary AoE blast from category-11 `+0x144` (`arise_id`).
    pub blast: Option<ImpactBlast>,
    /// Target EN required for full charge (`AcCtrlParam::ow_charge_en`, `OwCtrl +0x08`).
    pub charge_en: f32,
    /// Generator OW EN/s output while active (`AcCtrlParam::ow_en_output`, `0x82868798` -> `0x8287ef68`).
    pub ow_en_output: f32,
    /// Post-fire reload cooldown in seconds (`AcCtrlParam::ow_reload`, `OwCtrl +0x0c`).
    pub ow_reload_secs: f32,
    /// Post-purge EN & FCS lockout duration in seconds (`cat-11 +0x28`, `OwCtrl +0x04`).
    pub lockout_secs: f32,
    /// Limit gauge passive drain per second (`owCalorificBaseVal * 60`, `OwCtrl +0x20`).
    pub calorific_per_sec: f32,
    /// Charge heat divisor (`heatValue_OwCharge = 500`, `OwCtrl +0x24` in `0x82885e08`).
    pub charge_heat_base: f32,
    /// Initial limit gauge capacity (`cat-11 +0xfe`, default `9000` in `0x82885bf0`, `OwCtrl +0x28`).
    pub limit_capacity: f32,
    /// AP self-damage per overload tick (`AcCtrlParam::ow_overload_dmg`, `0x828861d0`).
    pub overload_dmg: f32,
    /// Random self-damage interval bounds in seconds (`OwCtrl +0x14`/`+0x18`, `0x828861d0`).
    pub dmgtime_min: f32,
    pub dmgtime_max: f32,
    /// Activation hold duration in seconds (`NewAcBehavior` field 309 `ow_mode_hold_frames / 60`).
    pub activate_hold_secs: f32,
}

impl OveredWeaponSpec {
    pub fn is_melee(&self) -> bool {
        matches!(self.ow_type, 1 | 3 | 60)
    }

    pub fn from_design(design: &AcAssemblyDesignSt, ctrl: &AcCtrlParam) -> Option<Self> {
        let id = design.back_r as i64;
        if id <= 0 {
            return None;
        }
        let ow_type = part_field(id, 11, "ow_type") as u32;
        let gun = ow_gun(id);
        let arise_id = part_field(id, 11, "arise_id") as u32;
        let blast = impact_blast_from_arise(arise_id);
        let raw_cap = part_field(id, 11, "limit_capacity");
        let limit_capacity = if raw_cap > 0.0 { raw_cap } else { 9000.0 };
        let lockout_secs = part_field(id, 11, "lockout_secs").max(1.0);
        let charge_en = ctrl.ow_charge_en.max(1.0);
        let ow_en_output = if ctrl.ow_en_output > 0.0 {
            ctrl.ow_en_output
        } else {
            ctrl.en_output.max(10000.0)
        };
        Some(Self {
            part_id: design.back_r as u16,
            ow_type,
            gun,
            blast,
            charge_en,
            ow_en_output,
            ow_reload_secs: ctrl.ow_reload.max(0.5),
            lockout_secs,
            calorific_per_sec: (ctrl.ow_calorific_base * TICK_RATE).max(60.0),
            charge_heat_base: ctrl.ow_charge_heat_base.max(1.0),
            limit_capacity,
            overload_dmg: ctrl.ow_overload_dmg.max(0.0),
            dmgtime_min: ctrl.ow_dmgtime_min.max(0.5),
            dmgtime_max: ctrl.ow_dmgtime_max.max(ctrl.ow_dmgtime_min.max(0.5)),
            activate_hold_secs: (NEW_AC_BEHAVIOR.ow_mode_hold_frames / TICK_RATE).max(0.25),
        })
    }
}

/// 360 `OwCtrl` phase (`OwCtrl +0x44`, switched in `0x828865f8`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OwPhase {
    /// Phase 0: stowed on the core back pack; hold activate button to arm.
    #[default]
    Disarmed,
    /// Phase 1: deploying OW & purging/stowing the left-arm weapon.
    Arming,
    /// Phase 4: armed & overloading (`0x82885c40 == 1`); hold fire to charge.
    Armed,
    /// Phases 5/6: accumulating `charge_en` at `ow_en_output` (`0x82886468`).
    Charging,
    /// Phase 7: full charge reached (`0x82885d28`); release fire to unleash OW attack (`0x82886528`).
    Charged,
    /// Phase 9: executing OW attack & recoil/dash window (`0x828865f8` case 9).
    Attacking,
    /// Phases 2/3 + overload state 2 (`0x828861d0`): auto-purged, EN depleted & FCS disabled for `lockout_secs`.
    Lockout,
    /// Overload state 3 (`0x828861d0`): lockout expired, OW spent for the rest of the sortie.
    Spent,
}

/// Discrete event emitted by `OveredWeaponState::step`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwEvent {
    Armed,
    ChargeComplete,
    Fired,
    Purged,
    LockoutEnded,
}

/// Per-frame output of `OveredWeaponState::step`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OwStepResult {
    pub event: Option<OwEvent>,
    /// Unmitigated overload AP self-damage triggered this step (`0x828861d0` slot `+0x44`).
    pub overload_damage: f32,
}

/// Live Overed Weapon controller matching 360 `OwCtrl` (`0x82885c40..0x82886948`).
#[derive(Clone, Copy, Debug)]
pub struct OveredWeaponState {
    pub spec: OveredWeaponSpec,
    pub phase: OwPhase,
    /// Seconds the activation button has been continuously held while `Disarmed`.
    pub activate_hold: f32,
    /// Remaining seconds in `Arming` or `Attacking`.
    pub phase_timer: f32,
    /// Accumulated charge EN (`OwCtrl +0x34`, `0..=spec.charge_en`).
    pub charge_en_cur: f32,
    /// Remaining reload cooldown after an attack (`OwCtrl +0x38`, `0x82886150`).
    pub reload_remaining: f32,
    /// Remaining limit gauge pool (`OwCtrl +0x3c`, `0..=spec.limit_capacity`, `0x828860a0`).
    pub limit_remaining: f32,
    /// Remaining seconds until the next overload AP self-damage tick (`OwCtrl +0x4c`, `0x828861d0`).
    pub dmg_timer: f32,
    /// Elapsed seconds in post-purge `Lockout` (`OwCtrl +0x50`, `0x828861d0` state 2).
    pub lockout_elapsed: f32,
    /// 360 LCG PRNG state (`OwCtrl +0x40`, `0x41c64e6d * s + 0x3039` in `0x828861d0`).
    rng_state: u32,
    /// Number of OW attacks fired this sortie.
    pub attacks_fired: u32,
}

impl OveredWeaponState {
    pub fn new(spec: OveredWeaponSpec) -> Self {
        Self {
            limit_remaining: spec.limit_capacity,
            spec,
            phase: OwPhase::Disarmed,
            activate_hold: 0.0,
            phase_timer: 0.0,
            charge_en_cur: 0.0,
            reload_remaining: 0.0,
            dmg_timer: 0.0,
            lockout_elapsed: 0.0,
            rng_state: 1,
            attacks_fired: 0,
        }
    }

    /// True while OW mode is active (`0x82885c40`: phases 1/4/5/6/7/9).
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            OwPhase::Arming
                | OwPhase::Armed
                | OwPhase::Charging
                | OwPhase::Charged
                | OwPhase::Attacking
        )
    }

    /// True when normal hand/shoulder fire is suppressed in favor of OW controls.
    pub fn blocks_normal_fire(&self) -> bool {
        self.is_active()
    }

    /// Charge gauge fraction in `0..=1` (`0x82885f10`).
    pub fn charge_fraction(&self) -> f32 {
        if self.spec.charge_en > 0.0 {
            (self.charge_en_cur / self.spec.charge_en).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Limit gauge fraction in `0..=1` (`0x82885fa8`).
    pub fn limit_fraction(&self) -> f32 {
        if self.spec.limit_capacity > 0.0 {
            (self.limit_remaining / self.spec.limit_capacity).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// 360 LCG roll (`0x828861d0`: `seed = seed * 0x41c64e6d + 0x3039`, `((seed >> 16) & 0x7fff) / 32767.0`).
    fn roll_dmg_interval(&mut self) -> f32 {
        self.rng_state = self
            .rng_state
            .wrapping_mul(0x41c6_4e6d)
            .wrapping_add(0x3039);
        let u = ((self.rng_state >> 16) & 0x7fff) as f32 / 32767.0;
        self.spec.dmgtime_min + (self.spec.dmgtime_max - self.spec.dmgtime_min) * u
    }

    /// `0x82885da8`: decays charge EN by `0.8` (`0x83713e4c`) per 60 Hz frame, zeroing below `10.0` (`0x83713e48`).
    fn decay_charge(&mut self, dt: f32) {
        let frames = (dt * TICK_RATE).max(0.0);
        self.charge_en_cur *= 0.8_f32.powf(frames);
        if self.charge_en_cur < 10.0 {
            self.charge_en_cur = 0.0;
        }
    }

    /// Steps the OW state machine by `dt` seconds (`0x828868c0` -> `0x82886050`, `0x82886150`,
    /// `0x828865f8`, `0x828861d0`).
    pub fn step(&mut self, dt: f32, activate_held: bool, fire_held: bool) -> OwStepResult {
        let mut out = OwStepResult::default();
        if dt <= 0.0 {
            return out;
        }

        // `0x82886150`: tick reload cooldown while not in Attacking (phase 9).
        if self.phase != OwPhase::Attacking && self.reload_remaining > 0.0 {
            self.reload_remaining = (self.reload_remaining - dt).max(0.0);
        }

        match self.phase {
            OwPhase::Disarmed => {
                if activate_held {
                    self.activate_hold += dt;
                    if self.activate_hold >= self.spec.activate_hold_secs {
                        self.activate_hold = 0.0;
                        self.phase = OwPhase::Arming;
                        self.phase_timer = 0.45;
                        self.dmg_timer = self.roll_dmg_interval();
                    }
                } else {
                    self.activate_hold = 0.0;
                }
                self.decay_charge(dt);
            }
            OwPhase::Arming => {
                self.phase_timer -= dt;
                self.decay_charge(dt);
                if self.phase_timer <= 0.0 {
                    self.phase = OwPhase::Armed;
                    out.event = Some(OwEvent::Armed);
                }
            }
            OwPhase::Armed => {
                if self.limit_remaining <= 0.0 {
                    self.phase = OwPhase::Lockout;
                    self.lockout_elapsed = 0.0;
                    self.charge_en_cur = 0.0;
                    out.event = Some(OwEvent::Purged);
                } else if fire_held && self.reload_remaining <= 0.0 {
                    // `0x828865f8` case 5 -> 6 immediately calls `0x82886468` on the same tick.
                    self.phase = OwPhase::Charging;
                    let en_step = self.spec.ow_en_output * dt;
                    let extra_heat = en_step / self.spec.charge_heat_base;
                    self.limit_remaining = (self.limit_remaining - extra_heat).max(0.0);
                    self.charge_en_cur = (self.charge_en_cur + en_step).min(self.spec.charge_en);
                    if self.charge_en_cur >= self.spec.charge_en {
                        self.phase = OwPhase::Charged;
                        out.event = Some(OwEvent::ChargeComplete);
                    }
                } else {
                    self.decay_charge(dt);
                }
            }
            OwPhase::Charging => {
                // `0x82886468` + `0x82885e08`: charge accumulates by `ow_en_output * dt`,
                // draining extra limit gauge `en_step / charge_heat_base` (`(ow_en_output/60 / 500) * 60 * dt`).
                let en_step = self.spec.ow_en_output * dt;
                let extra_heat = en_step / self.spec.charge_heat_base;
                self.limit_remaining = (self.limit_remaining - extra_heat).max(0.0);
                if fire_held && self.limit_remaining > 0.0 && self.reload_remaining <= 0.0 {
                    self.charge_en_cur = (self.charge_en_cur + en_step).min(self.spec.charge_en);
                    if self.charge_en_cur >= self.spec.charge_en {
                        self.phase = OwPhase::Charged;
                        out.event = Some(OwEvent::ChargeComplete);
                    }
                } else {
                    // `0x828860f0`: early release or limit exhausted cancels charge.
                    self.decay_charge(dt);
                    self.phase = OwPhase::Armed;
                }
            }
            OwPhase::Charged => {
                // `0x82886528`: continues charge heat drain; releasing trigger fires OW!
                let en_step = self.spec.ow_en_output * dt;
                let extra_heat = en_step / self.spec.charge_heat_base;
                self.limit_remaining = (self.limit_remaining - extra_heat).max(0.0);
                if self.limit_remaining <= 0.0 {
                    self.decay_charge(dt);
                    self.phase = OwPhase::Armed;
                } else if !fire_held {
                    // Trigger released at full charge -> unleash OW attack (`0x82886594..0x828865c4`)!
                    self.charge_en_cur = 0.0;
                    self.reload_remaining = self.spec.ow_reload_secs;
                    self.phase = OwPhase::Attacking;
                    self.phase_timer =
                        (NEW_AC_BEHAVIOR.ow_attack_dash_frames as f32 / TICK_RATE).max(0.35);
                    self.attacks_fired += 1;
                    out.event = Some(OwEvent::Fired);
                }
            }
            OwPhase::Attacking => {
                self.phase_timer -= dt;
                if self.phase_timer <= 0.0 {
                    // Single-use ranged/massive OWs (`Huge Cannon`, `Giga Missile`) or depleted
                    // limit gauge purge right after the attack finishes; multi-hit/blade OWs
                    // can swing again while limit remains!
                    if matches!(self.spec.ow_type, 6 | 10) {
                        self.limit_remaining = 0.0;
                    }
                    self.phase = OwPhase::Armed;
                }
            }
            OwPhase::Lockout => {
                // `0x828861d0` state 2: count up to `lockout_secs` (`OwCtrl +0x04`).
                self.lockout_elapsed += dt;
                if self.lockout_elapsed >= self.spec.lockout_secs {
                    self.phase = OwPhase::Spent;
                    out.event = Some(OwEvent::LockoutEnded);
                }
            }
            OwPhase::Spent => {}
        }

        // `0x828861d0` state 1: while OW mode is active, drain limit gauge by `calorific_per_sec * dt`
        // and roll overload AP self-damage ticks in `[dmgtime_min, dmgtime_max]`.
        if self.is_active() {
            self.limit_remaining =
                (self.limit_remaining - self.spec.calorific_per_sec * dt).max(0.0);
            if self.dmg_timer <= 0.0 {
                out.overload_damage = self.spec.overload_dmg;
                self.dmg_timer = self.roll_dmg_interval();
            }
            self.dmg_timer = (self.dmg_timer - dt).max(0.0);
        }

        out
    }
}

/// Root joint of an equipped Overed Weapon (`back_r`, root `"50"`).
#[derive(Component)]
pub struct OwHardpoint;

/// Skinned mesh belonging to an equipped Overed Weapon (`back_r`), hidden on auto-purge.
#[derive(Component)]
pub struct OwMesh;

/// Dynamic re-attachment state for an Overed Weapon's secondary root `"60"` (`ow0110`, `ow0310`,
/// `ow0610`, `ow6010`): stowed under root `"50"` (`acattachinfo` record 0: `(12, 60, 12, 1, "60")`),
/// and dynamically re-attached onto arm dummy `60` (`acattachinfo` record 1: `(2, 60, 12, 0, "60")`)
/// during OW deployment so the weapon swings into firing position.
#[derive(Resource, Clone, Copy, Debug)]
pub struct OwArmAttach {
    pub root_60: Entity,
    pub stowed_parent: Entity,
    pub stowed_local: Transform,
    pub deployed_parent: Entity,
    pub deployed_local: Transform,
    pub deployed: bool,
}

impl OwArmAttach {
    /// Switches root `"60"` between stowed and arm-deployed mounting when `want_deployed`
    /// differs from `self.deployed`. Returns `true` if a reparent occurred.
    pub fn set_deployed(&mut self, commands: &mut Commands, want_deployed: bool) -> bool {
        if self.deployed == want_deployed {
            return false;
        }
        self.deployed = want_deployed;
        let (parent, local) = if want_deployed {
            (self.deployed_parent, self.deployed_local)
        } else {
            (self.stowed_parent, self.stowed_local)
        };
        commands
            .entity(self.root_60)
            .insert((ChildOf(parent), local));
        true
    }
}

/// One arm's active bay shift or bay purge (`sheets/ac_states.csv` `bay_shift_*` / `bay_purge_*`,
/// 360 `0x82876f48` + `0x828487b8` / `0x82848cc8`, TAE `2000..2003` / `2010..2013`).
#[derive(Clone, Copy)]
pub(crate) struct HandShift {
    pub hand: Hand,
    pub purge: bool,
    /// Rack carousel phase at the start of this shift (`0`: `a00_011` / TAE `2000`/`2001`;
    /// `1`: `a00_021` / TAE `2002`/`2003`).
    pub phase: u8,
    /// Fallback frame where the equipped weapon is seated on the rack (`40`) or purged (`10`).
    pub swap_at: f32,
    /// Fallback frame where the hand takes the spun rack weapon (`150`).
    pub grab_at: f32,
    pub swapped: bool,
    pub grabbed: bool,
    /// Current 60 Hz frame of the rack carousel clip (`a00_011` or `a00_021`, `0..=180`).
    pub rack_frame: f32,
    /// The weapon that started on the rack. It stays there until `grab`.
    pub racked: Option<Entity>,
    /// `hanger_pose` byte (`acvparts` cat-10 `+0x0a`) of the weapon moving onto the rack.
    pub incoming_pose: u8,
}

/// Per-hand bay shift state (`[0]` Right, `[1]` Left). While a hand is shifting, that hand's
/// fire button does not shoot, while the other hand stays free (360 arm layers `0x0a` / `0x0b`).
#[derive(Resource, Default)]
pub(crate) struct Shift {
    pub hands: [Option<HandShift>; 2],
    /// Current rack carousel phase per hand (`0` = front prong `*_hg_f` holds the stowed weapon,
    /// `1` = back prong `*_hg_b` holds it; toggled on each shift per 360 `0x82876f48`).
    pub phase: [u8; 2],
}

impl Shift {
    pub fn is_active(&self, hand: Hand) -> bool {
        self.hands[hand as usize].is_some()
    }
}

/// Range-decay curve packed by `0x8247d350` and evaluated by `0x8298be98` -> `0x827ca448`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RangeDecay {
    pub no_decay_range: f32,
    pub damp_range: f32,
    pub guarantee_rate: f32,
    pub min_power_rate: f32,
}

impl RangeDecay {
    /// Power/recoil multiplier at flight distance `dist` in metres (`0x8298be98` -> `0x827ca448`).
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

/// Ballistic parameters from `bullet/bulletrigid.bin` (`0x828dd528`) or
/// `bullet/bulletenergy.bin` (`0x828dd708`), stepped by `0x828dd2e0` -> `0x828dd218`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flight {
    pub min_speed: f32,
    pub max_speed: f32,
    pub air_cp: f32,
    pub stalled_air_cp_h: f32,
    pub stalled_air_cp_v: f32,
    /// `BulletRigidSt.gravity`: m/s per 60 Hz tick (`0x8247dfc8`, `0x828dd580`).
    pub gravity: f32,
    /// `brake`: m/s per 60 Hz tick after `damp_range` (`0x828dd5bc`, `0x828dd758`).
    pub brake: f32,
    /// `BulletEnergySt.stall_to_vanish_frame` (`None` for rigid bullets).
    pub stall_to_vanish_frame: Option<f32>,
}

/// Sub-munition split specification from `BulletMissileSt` (`0x828ec1a0`, `0x828eaac0`,
/// `0x828e9f48`, `0x828de278` -> `0x828de0c8` -> `0x828dded8` -> `0x828ddca8`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MissileSplit {
    /// Minimum 60 Hz flight frames before `close_act` can trigger (`BulletMissileSt.force_trace_frame`, `0x828eaac0`).
    pub force_trace_frame: f32,
    /// Split trigger flight frame at 60 Hz (`BulletMissileSt.close_act_start_frame`; `<= 0` disables timer trigger).
    pub start_frame: f32,
    /// Split trigger target distance in m (`BulletMissileSt.close_act_start_dist`, `0x828eaac0`).
    pub start_dist: f32,
    /// `BULLET_BULLETARISE_BIN` row id (`BulletMissileSt.shoot_bullet_id`, `+0x7c`).
    pub arise_id: u32,
    /// Number of sub-munitions spawned (`BulletMissileSt.once_shoot_count`, `+0x80`).
    pub count: u8,
    /// Additional child launch speed in m/s (`BulletMissileSt.shoot_speed`, `+0x82`, `0x828ddca8`).
    pub shoot_speed: f32,
}

/// Missile flight parameters from `bullet/bulletmissile.bin` (`0x828ec898` -> `0x828e98c0`,
/// `0x828e9b50`, `0x828ea520`, `0x828eb9c8` -> `0x828eaf88`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MissileFlight {
    /// Booster acceleration in m/s per 60 Hz tick (`+0x28`, `0x828e98c0`).
    pub accel: f32,
    /// Aerodynamic drag coefficient (`+0x24`, `0x828e9b50`).
    pub air_cp: f32,
    /// Pre-ignition gravity in m/s per 60 Hz tick (`+0x8c`).
    pub before_accel_gravity: f32,
    /// Post-burnout gravity in m/s per 60 Hz tick (`+0x2c`, `0x828ec8e4`).
    pub after_accel_gravity: f32,
    /// Post-burnout brake in m/s per 60 Hz tick (`+0x88`, `0x828ec8f0`).
    pub brake: f32,
    /// Booster ignition start frame at 60 Hz (`+0x30`).
    pub accel_start_frame: f32,
    /// Booster burnout frame at 60 Hz (`+0x34`, `0x828eca04`).
    pub accel_end_frame: f32,
    /// Homing activation frame at 60 Hz (`+0x38`).
    pub act_start_frame: f32,
    /// Maximum homing turn rate in deg/s (`+0x48` `trace_trun_angle`).
    pub trace_turn_deg_s: f32,
    /// Minimum speed in m/s (`+0x86` `min_speed_km_h / 3.6`, `0x828eaf88`).
    pub min_speed: f32,
    /// Maximum speed in m/s (`+0x84` `max_speed_km_h / 3.6`, `0x828eaf88`).
    pub max_speed: f32,
    /// Missile collision radius in m (`+0x0c`).
    pub hit_radius: f32,
    /// Proximity fuse detonation distance in m (`+0x10`; 0 = direct impact only).
    pub proximity_fuse_range: f32,
    /// Sub-munition split specification (`close_act_id == 8 && shoot_bullet_id > 0 && once_shoot_count > 0`).
    pub split: Option<MissileSplit>,
}

/// Melee blade parameters from `bullet/bulletblade.bin` (`BulletBladeSt`, `0x828a4928`) and
/// `acvparts.bin` (`0x8247f170`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BladeSpec {
    /// Blade reach / hit length in m (`BulletBladeSt.hit_radius`).
    pub hit_radius: f32,
    /// Blade capsule thickness radius in m (`BulletBladeSt.blade_radius`).
    pub blade_radius: f32,
    /// Max targets struck per swing (`BulletBladeSt.damage_hit_count_chara`).
    pub max_hits: u8,
    /// Max map objects struck per swing (`BulletBladeSt.damage_hit_count_map`, `+0x22`).
    /// `0x8298fd00` behavior 5 reads `+0x22` into `0x8298fea0` `+0x35`; `0x829a8a28`
    /// gates each map victim at that limit.
    pub max_map_hits: u8,
    /// Multi-target cleave power multiplier (`BulletBladeSt.decay_power`).
    pub decay_power: f32,
    /// Multi-target cleave recoil multiplier (`BulletBladeSt.decay_recoil`).
    pub decay_recoil: f32,
    /// `BulletBladeSt.b_near_hit_only` (`+0x21`): only targets within the 2.0 m near gate.
    pub near_hit_only: bool,
    /// True for KE physical blades & CE heat piles (`0x8247f170`: `damage_type != TE`), which
    /// scale power & recoil by speed × weight (`0x828a43e8`). False for TE laser blades.
    pub physical: bool,
    /// True when `magazine == 0` (infinite swings: laser blades & physical blades; Heat Piles use ammo).
    pub infinite_ammo: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Gun {
    pub remaining: u16,
    pub magazine: u16,
    pub reload_time: f32,
    /// Base lock-on time in 60 Hz ticks (`sub +0x06`, `0x8247cf48`, scaled by
    /// `AcCtrlParam::lock_effective_rate` / `missile_lock_effective_rate` `/ 60.0` in `0x82857688`).
    pub lock_time_ticks: f32,
    pub cooldown: f32,
    pub init_speed: f32,
    pub kind: Kind,
    pub flight: Flight,
    pub missile_flight: Option<MissileFlight>,
    pub blade: Option<BladeSpec>,
    /// `BULLET__GLUE_ST` controller spec when the shot row is `bullet/bulletglue.bin`
    /// (`0x828e7f38` glue controller, update `0x828e8848`).
    pub glue: Option<simw::GlueSpec>,
    /// True when `sub +0x00 == 1` (`0x82478850`): enables multi-lock missile acquisition.
    pub is_missile: bool,
    /// Weapon's own max simultaneous missile locks (`0x82478cd0`: `burst_count` if `lock_use_burst != 0`, else `lock_once.max(1)`).
    pub weapon_lock_max: u8,
    /// Rounds per burst/salvo (`0x82478980`, multiplied by `arms.shoulder_mount_count` for shoulder units in `0x82858638`).
    pub burst_count: u8,
    /// Interval between salvo rounds in 60 Hz ticks (`0x82478a48`).
    pub burst_interval: f32,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    /// Per-shot EN drain (`sub +0x18`, `0x8247cec0`, drained via `0x828a1820` ->
    /// `0x82830910`; 0 on kinetic weapons).
    pub en_drain: f32,
    pub decay: RangeDecay,
    pub fx: Fx,
    /// `acweaponsoundparam.shoot`. `≤ 0` plays nothing.
    pub shoot: i16,
    /// `acweaponsoundparam.reload` (+0x2): reload `w%08d` cue, played `reload_frame` ticks in.
    pub reload: i16,
    /// `acweaponsoundparam.magazine_reload` (+0x4): empty-magazine reload cue fallback.
    pub magazine_reload: i16,
    /// `acweaponsoundparam.reload_frame` (+0x6): 60 Hz frames before the reload cue.
    pub reload_frame: i16,
    /// `acweaponsoundparam.charged` (+0xA): one-shot when charge reaches full.
    pub charged: i16,
    /// `acweaponsoundparam.fly_loop` (+0xC): projectile/missile flight loop cue.
    pub fly_loop: i16,
    /// `acweaponsoundparam.after_accel_follow` (+0x10): missile boost-ignition cue.
    pub after_accel_follow: i16,
    /// `acweaponsoundparam.se_range_type` (+0x12): CCM audible-range class (1..=4).
    pub se_range_type: u8,
    /// 60 Hz ticks left before the scheduled reload cue; negative means none.
    pub reload_cue_delay: f32,
    /// Cue id chosen for the current reload (`reload` or `magazine_reload`).
    pub reload_cue: i16,
    /// Latch so `charged` fires once per full charge.
    pub charged_played: bool,
    /// `bullethitseparam` ricochet / effective hit sound cue ids (`w%08d` in `acv2_se_bombs.fev`).
    pub hit_se: HitSe,
    /// Ready weapon (`ready_position`). Holding fire plays the body stance before the shot.
    /// A sniper rifle (`weapon_kind` 5) is not one of these.
    pub stance: bool,
    /// Sniper rifle (`weapon_kind` 5): shots kick with `sniper_$(LR)` instead of `gun_$(LR)`.
    pub sniper: bool,
    /// Category-10 record byte +0x115: 1 `武器小`, 2 `武器中`, 3 `武器大`. This is the
    /// `ARM_AIM_COLLATE.WeaponSize` key (`0x823313b0` compares row +1).
    pub weapon_size: u8,
    /// `ARM_AIM_COLLATE` match for this gun (`0x823313b0`); its `AimDataID` (+0x20) is the
    /// `param/armweaponaiminfo.bin` row id (`0x82331708`). 0 when no row matches.
    pub aim_data_id: u16,
    /// Ready-position zoom vertical FOV in degrees (`cat-10 +0x168`, `0x8247b550` -> `0x8285e418`).
    pub snipe_fov: f32,
    /// Ready-position aim turn speed multiplier (`cat-10 +0x16c`, `0x82478e00` -> `0x8287b658`).
    pub snipe_turn_scale: f32,
    /// Weapon reload stability interpolation factor (`sub +0x2c`, `0x82478b90`, used by `0x8286adf8`).
    pub reload_stab_factor: f32,
    /// Firing mode (`Auto`, `PelletSpread`, `Burst`, or `Charge`).
    pub fire_mode: FireMode,
    /// Charge hold duration in 60 Hz ticks (`sub +0x3e`, `0x8247d6e0` -> `0x8247ea28`; 0 = non-charge).
    pub charge_time: f32,
    /// Live charge accumulation in 60 Hz ticks (`0..=charge_time`).
    pub charge_ticks: f32,
    /// Charge sound cue id (`acweaponsoundparam.charge`; `<= 0` silent).
    pub charge_se: i16,
    /// Per-round sequential burst delay in 60 Hz ticks (`sub +0x20`, burst rifles `710..6520`).
    pub burst_wait: f32,
    /// Remaining rounds queued in the current sequential burst.
    pub burst_remaining: u8,
    /// Remaining 60 Hz ticks before the next sequential burst round fires.
    pub burst_timer: f32,
    /// Previous-frame trigger state for charge release edge detection.
    pub trigger_held: bool,
}

/// Exact 360 arm firing-stability & attack-balance reload multiplier (`0x8286adf8`, called by
/// `0x8286bd00` from `0x82858638` for every weapon slot):
/// - `balance = snipe_attack_balance` if `ready_position`, else `attack_balance` (`0x8286a0b0`).
/// - `t = (reload_stab_factor - 1.0) / (attack_stab_max_rate - 1.0)`.
/// - `factor = (1.0 - t) + t * balance`.
/// - When `!ready_position`, multiplies by `ctrl.arm_shoot_stability` (`AcCtrlParam +0x18c`).
pub fn reload_multiplier(ctrl: &AcCtrlParam, reload_stab_factor: f32, ready_position: bool) -> f32 {
    let balance = if ready_position {
        ctrl.snipe_attack_balance
    } else {
        ctrl.attack_balance
    };
    let denom = ctrl.attack_stab_max_rate - 1.0;
    let mut factor = if denom.abs() > 1.0e-6 {
        let t = (reload_stab_factor - 1.0) / denom;
        (1.0 - t) + t * balance
    } else {
        1.0
    };
    if !ready_position {
        factor *= ctrl.arm_shoot_stability;
    }
    factor.max(0.05)
}

impl Gun {
    /// Applies the 360 firing-stability & attack-balance reload multiplier (`0x8286bd00` / `0x8286adf8`).
    pub fn apply_reload_stability(&mut self, ctrl: &AcCtrlParam) {
        if self.kind != Kind::Skip && self.reload_time > 0.0 {
            self.reload_time *= reload_multiplier(ctrl, self.reload_stab_factor, self.stance);
        }
    }

    /// Starts the post-shot reload and schedules `reload` / `magazine_reload` at
    /// `reload_frame` 60 Hz ticks (`0x82893ec0` reads the cue block; `0x82893624` loads
    /// `se_range_type` from +0x752 and forwards it to the CCM event).
    pub fn start_reload(&mut self) {
        self.cooldown = self.reload_time.max(1.0);
        let empty = self.remaining == 0;
        self.reload_cue = if empty && self.magazine_reload > 0 {
            self.magazine_reload
        } else {
            self.reload
        };
        self.reload_cue_delay = if self.reload_cue > 0 {
            self.reload_frame.max(0) as f32
        } else {
            -1.0
        };
    }

    /// Ticks the scheduled reload cue. Returns the cue id on the frame it is due.
    pub fn tick_reload_cue(&mut self, frames: f32) -> Option<i16> {
        if self.reload_cue_delay < 0.0 {
            return None;
        }
        self.reload_cue_delay -= frames;
        if self.reload_cue_delay > 0.0 {
            return None;
        }
        self.reload_cue_delay = -1.0;
        (self.reload_cue > 0).then_some(self.reload_cue)
    }

    /// Emits `charged` once when a charge weapon reaches full charge.
    pub fn tick_charged_cue(&mut self) -> Option<i16> {
        if self.fire_mode != FireMode::Charge
            || self.charge_time <= 0.0
            || self.charged_played
            || self.charge_ticks < self.charge_time
        {
            return None;
        }
        self.charged_played = true;
        (self.charged > 0).then_some(self.charged)
    }

    /// Effective `(damage_power, damage_recoil)` at flight distance `dist` in metres
    /// (`0x827cf1c0` -> `0x827cee08` / `0x827cee18`).
    #[cfg(test)]
    pub fn damage_at(&self, dist: f32) -> (f32, f32) {
        let mult = self.decay.multiplier(dist);
        (self.damage_power * mult, self.damage_recoil * mult)
    }

    /// Charge progress fraction in `0..=1` for charge weapons (`sub +0x3e > 0`).
    pub fn charge_fraction(&self) -> f32 {
        if self.charge_time > 0.0 {
            (self.charge_ticks / self.charge_time).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Steps this hand weapon's firing mode (`Auto`, `PelletSpread`, `Burst`, `Charge`) by
    /// `frames` (60 Hz ticks) and returns whether to start charging or fire this frame.
    pub fn step_trigger(
        &mut self,
        want: bool,
        can: bool,
        stance_ready: bool,
        frames: f32,
    ) -> TriggerAction {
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
                // Active sequential burst finishes even if the trigger is released mid-burst.
                if self.burst_remaining > 0 {
                    self.burst_timer = (self.burst_timer - frames).max(0.0);
                    if self.burst_timer <= 0.0 && self.remaining > 0 {
                        self.burst_remaining -= 1;
                        let step_delay = self.burst_wait.max(self.burst_interval).max(2.0);
                        self.burst_timer = step_delay;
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
                // `0x82475b00` / `0x8247d6e0` -> `0x8247ea28`: hold to charge up to `charge_time`,
                // release to fire (partial charge scales 0.5..1.0, full charge = 1.0).
                if want && can && stance_ready {
                    let started = self.charge_ticks <= 0.0;
                    self.charge_ticks = (self.charge_ticks + frames).min(self.charge_time.max(1.0));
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
}

/// FFX effect ids of a weapon; 0 plays nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fx {
    pub bullet: i32,
    pub muzzle: i32,
    /// `acweaponsfxparam.cartridge_sfx_id` (`+0x04`, spawned by `0x829bee70` -> `0x82892df0` on
    /// dummy `111` at scale `1.0`, `private/xenia/fx_polish.jsonl`).
    pub cartridge: i32,
    pub hit: i32,
    /// `bullethitsfxparam.dry_ac_low_damage` (ricochet hit VFX).
    pub hit_low: i32,
    /// `bullethitsfxparam.ac_hi_damage` (effective hit VFX).
    pub hit_hi: i32,
    /// `acweaponsfxparam.after_accel_follow_sfx_id` (missile booster trail after ignition).
    pub after_accel: i32,
    /// `acweaponsfxparam.delete_sfx_id` (missile detonation fallback VFX).
    pub delete_fx: i32,
    /// `acweaponsfxparam.charge_sfx_id` (`+0x0c`): muzzle FFX while a charge weapon holds.
    pub charge_sfx_id: i32,
    /// `acweaponsfxparam.charged_sfx_id` (`+0x0e`): muzzle FFX when the charge completes.
    pub charged_sfx_id: i32,
    /// `bullethitsfxparam` row for this weapon's `hit_sfx_type`; its per-surface pairs are
    /// selected by the 360 map-hit switch `0x829ee2c8`.
    pub hit_row: Option<&'static BullethitParamSt>,
}

/// Target hit sound cue ids (`param/bullethitseparam.bin`, `acv2_se_bombs.fev` `w%08d`).
#[derive(Clone, Copy, Debug, Default)]
pub struct HitSe {
    pub low: i16,
    pub hi: i16,
    /// Full row for the per-material `(弾, マップ)` pair (`0x829ee2c8`); `None` keeps the
    /// legacy low/high selection.
    pub row: Option<&'static BullethitParamSt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rigid,
    Energy,
    Missile,
    Blade,
    /// `bullet/bulletglue.bin` mine/trap row; stepped by [`step_glue`].
    Glue,
    Skip,
}

/// Weapon-root joint the shot leaves from.
#[derive(Component)]
pub struct Hardpoint {
    pub hand: Hand,
}

/// Shoulder-unit root joint (`core` dummy 50) that shoulder missiles/rockets launch from.
#[derive(Component)]
pub struct ShoulderHardpoint;

/// Live laser/pile trail FFX. Its transform is re-driven every 60 Hz melee tick from the
/// animated weapon hardpoint and the blade reach, matching the 360 4-point blade transform
/// (`0x828a3988`) instead of freezing the effect at the hand at swing start.
#[derive(Component)]
pub(crate) struct BladeTrail {
    pub(crate) reach: f32,
}

/// Animated hilt/tip pose used by [`BladeTrail`]: the tip follows the weapon root's rotation and
/// the current reach. `0x828a3988` builds the same hilt..tip span from the animated weapon.
pub(crate) fn blade_trail_transform(hardpoint: &GlobalTransform, reach: f32) -> Transform {
    let dir = (hardpoint.rotation() * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
    Transform::from_translation(hardpoint.translation() + dir * reach).looking_to(dir, Vec3::Y)
}

/// FLVER dummy ids on the weapon-arm `*_armwepunit_07` blade hinge (am7020 dummies 3/4/5
/// are 105/107/101 on the left and 10/11/106/108 on the right; 102 is the right unit_06).
pub(crate) fn is_blade_socket(id: u8, hand: Hand) -> bool {
    match hand {
        Hand::Right => matches!(id, 102 | 106 | 108),
        Hand::Left => matches!(id, 101 | 105 | 107),
    }
}

/// The animated hilt..tip span supplied to the blade FFX. A weapon-arm has no hand
/// [`Hardpoint`], so its blade socket is a FLVER [`EffectPoint`] dummy on `*_armwepunit_07`.
pub(crate) fn blade_segment(hilt: &GlobalTransform, reach: f32) -> BladeSegment {
    let dir = (hilt.rotation() * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
    let hilt = hilt.translation();
    BladeSegment {
        hilt,
        tip: hilt + dir * reach,
    }
}

/// A weapon-clip joint. Body-driven joints keep the locomotion pose.
#[derive(Component)]
pub struct ClipJoint;

/// Weapon-clip players for the shown AC. Replaced when the design changes.
#[derive(Resource, Default)]
pub struct WeaponAnims {
    rigs: Vec<WeaponRig>,
    /// Arm `a00` clips, posed over locomotion while the weapon on that side is deployed.
    arms: Vec<WeaponRig>,
    /// Weapon-arm `am*_a.bnd.dcx` player (`0x824793c8`, `0x82882d28`, `0x8284cecc`), driving the
    /// folded `*_armwepunit_*` bones while stowed and the whole non-root chain
    /// (`*_armwepunit_*`, `*_armroot`, `*_arm01..*_armhand`) while deploying/deployed/ready/
    /// firing/stowing.
    weapon_arm: Option<WeaponArmRig>,
    recoil_bones: Vec<RecoilBone>,
    /// Right, left.
    aim: [ArmAim; 2],
    sniper: SniperStance,
    /// The hand weapons are playing their authored `a00_003` fold because a weapon arm is out.
    hand_stowed: bool,
}

/// Raise blend of the weapon-arm aim: `f1` of every `0x8287f448` call from `0x8289e468`.
const AIM_RAISE: f32 = 10.0;
/// Lower blend: `f1` of the per-frame release `0x82853660` -> `0x8287f5a8` on slots 0x0a/0x0b.
const AIM_LOWER: f32 = 60.0;
/// Frames the aim stays requested after fire is let go. The probe shows `AimArm` re-sent each
/// frame from the trigger press until about 1 s after the last shot; the timer is not traced.
const AIM_HOLD: f32 = 60.0;

/// The ordinary hand-weapon arm raise/aim/recoil is only valid while the built-in weapon arm is
/// fully stowed. During Deploying/Stowing the `am*_a` clip owns the main arm chain, and while
/// Deployed/Ready/Firing that chain is the weapon arm itself.
fn hand_aim_enabled(phase: acvd_sim::weapons::WeaponArmPhase) -> bool {
    phase == acvd_sim::weapons::WeaponArmPhase::Stowed
}

/// The weapon-arm aim (AC vtable `0x82044fc0` +0x90 `0x8284a570`, sent every frame from the
/// weapon method `0x828a2488` while firing, weight 1.0). It turns `*_arm01` so the barrel
/// points along the pilot's aim, within the joint's LockMin/MaxX. Probe file
/// `private/xenia/armraise.txt`.
#[derive(Clone, Copy, Debug, Default)]
struct ArmAim {
    shoulder: Option<Entity>,
    limit: f32,
    /// The hand weapon is a sniper rifle, so the `sniper_$(LR)` bone carries the turn.
    sniper: bool,
    /// `ARM_AIM_COLLATE` `AimDataID` for the gun in this hand (`0x823313b0`), naming the
    /// `armweaponaiminfo` pose row (`0x82331708`). 0 when the design has no collate row.
    aim_data_id: u16,
    hold: f32,
    weight: f32,
    frame: Option<AimFrame>,
    /// Degrees the barrel still misses the aim by after the limit and weight (for `SHOT aim`).
    err: f32,
    /// Degrees the shoulder is turned this frame (0 when no aim is applied), for `SHOT aim`.
    turn_deg: f32,
}

/// Last frame's world rotation of the shoulder's parent, the barrel in shoulder space, and the
/// aim direction.
#[derive(Clone, Copy, Debug)]
struct AimFrame {
    parent: Quat,
    barrel: Vec3,
    aim: Vec3,
}

/// Frames the arm takes to settle after a kick: the `f2` the AC's shot handler `0x82847f18`
/// passes to the kick start (`0x8210a498` = 30.0), applied when the kick ends (`0x82beeb30`).
const KICK_RETURN: f32 = 30.0;

struct RecoilBone {
    entity: Entity,
    hand: Hand,
    /// From a `sniper_$(LR)` control rather than `gun_$(LR)`.
    sniper: bool,
    kick: Kick,
    /// Rotation before the kick, and the kicked rotation last written. Joints the clip does
    /// not key keep the written value, so the kick must not stack on it.
    base: Quat,
    written: Option<Quat>,
}

/// One `jcondata.bin` object's shot reaction, stepped like the 360 per-object update
/// `0x82beea90`. A shot (`0x82bee808`, weight 1.0 from `0x82cf8110`) restarts the clock. After
/// ReactDelay frames the weight ramps 0 → 1 over ReactTime frames, then drops to 0; the solver
/// `0x82cb4d98` turns ReactAng × weight into the extra rotation. The joint eases toward that
/// target over ReactTime frames while kicking and `KICK_RETURN` frames after
/// (`0x82c42048` with ReactTime, then 30): read as a linear blend from where the joint was.
#[derive(Clone, Copy, Debug)]
struct Kick {
    angle: f32,
    delay: f32,
    time: f32,
    clock: Option<f32>,
    ramping: bool,
    shown: f32,
    from: f32,
    blend: f32,
    progress: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SniperPhase {
    #[default]
    Off,
    Engage,
    Hold,
    Release,
}

struct SniperStance {
    phase: SniperPhase,
    hand: Hand,
}

impl Default for SniperStance {
    fn default() -> Self {
        Self {
            phase: SniperPhase::Off,
            hand: Hand::Right,
        }
    }
}

/// Raw `param/enemy/parts/acvenemyparts.bin` loaded once from the 360 disc (`0x824a14e4`).
#[derive(Resource, Default, Clone)]
pub struct EnemyParts {
    pub bytes: Vec<u8>,
}

impl EnemyParts {
    pub fn load(disc: &Disc) -> Self {
        let bytes = disc
            .read("param/enemy/parts/acvenemyparts.bin")
            .unwrap_or_default();
        Self { bytes }
    }

    /// Resolves one enemy weapon (`EnemyWeaponSt.weapon_id`, category 10 in `acvenemyparts.bin`)
    /// into a `Gun` with real `enemybullet*`, `enemyweaponsfxparam`, and `enemyweaponsoundparam`
    /// stats.
    pub fn weapon(&self, weapon_id: u16) -> Gun {
        if weapon_id == 0 || self.bytes.is_empty() {
            return silent();
        }
        let Ok(parsed) = acv_parts::read(&self.bytes, acv_parts::record_size) else {
            return silent();
        };
        let Some(rec) = parsed
            .records
            .iter()
            .find(|r| r.category == 10 && r.id == weapon_id)
        else {
            return silent();
        };
        enemy_gun_from_record(rec.data)
    }
}

/// Which side fired a `Projectile` or `Missile`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Owner {
    #[default]
    Player,
    Enemy,
}

#[derive(Component, Clone, Copy, Debug)]
pub struct Projectile {
    pub owner: Owner,
    velocity: Vec3,
    flight: Flight,
    decay: RangeDecay,
    damage_type: DamageType,
    damage_power: f32,
    damage_recoil: f32,
    distance: f32,
    stall_drop: f32,
    stall_frames: f32,
    life: f32,
    hit: i32,
    map_hit: Option<&'static BullethitParamSt>,
    hit_se: HitSe,
    /// `acweaponsoundparam.fly_loop` (+0xC): looping flight cue started on spawn.
    pub fly_loop: i16,
    /// `acweaponsoundparam.se_range_type` (+0x12): CCM audible-range class.
    pub se_range_type: u8,
    pub blast: Option<ImpactBlast>,
}

impl Projectile {
    /// Creates a player projectile fired from `gun` along `aim` (`0x828a3138` -> `0x829c0160`).
    pub fn from_gun(gun: &Gun, aim: Vec3) -> Self {
        Self::from_gun_owned(gun, aim, Owner::Player)
    }

    /// Creates a projectile fired by `owner` from `gun` along `aim`.
    pub fn from_gun_owned(gun: &Gun, aim: Vec3, owner: Owner) -> Self {
        Self {
            owner,
            velocity: aim * gun.init_speed.max(1.0),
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
            map_hit: gun.fx.hit_row,
            hit_se: gun.hit_se,
            fly_loop: gun.fly_loop,
            se_range_type: gun.se_range_type,
            blast: None,
        }
    }

    pub fn with_power_scale(mut self, scale: f32) -> Self {
        let s = scale.clamp(0.1, 2.0);
        self.damage_power *= s;
        self.damage_recoil *= s;
        self
    }

    pub fn with_blast(mut self, blast: Option<ImpactBlast>) -> Self {
        self.blast = blast;
        self
    }

    /// Steps bullet velocity and returns the world displacement `delta` for `dt` seconds,
    /// or `None` when the round vanishes (`0x828dd528`, `0x828dd708`, `0x828dd2e0` -> `0x828dd218`).
    pub fn step(&mut self, dt: f32) -> Option<Vec3> {
        self.life -= dt;
        if self.life <= 0.0 {
            return None;
        }
        let frames = dt * TICK_RATE;
        // `0x8298bdf8`: compares distance traveled (`bullet + 0x2a0`) against `damp_range` (`bullet + 0x294`).
        let stalled = self.distance > self.decay.damp_range;
        let (cp, brake) = if stalled {
            (self.flight.stalled_air_cp_h, self.flight.brake)
        } else {
            (self.flight.air_cp, 0.0)
        };
        // `0x828dd218`: drag `(speed * cp + brake)` along velocity, gravity along -Y, speed clamp.
        let speed = self.velocity.length();
        if speed > 0.0 {
            let dir = self.velocity / speed;
            let drag = (speed * cp + brake) * frames;
            self.velocity -= dir * drag.min(speed);
        }
        self.velocity.y -= self.flight.gravity * frames;
        let new_speed = self.velocity.length();
        if new_speed > 0.0 && self.flight.max_speed > 0.0 {
            let clamped = new_speed.clamp(self.flight.min_speed, self.flight.max_speed);
            self.velocity *= clamped / new_speed;
        }
        if stalled {
            if self.flight.gravity > 0.0 || self.flight.stalled_air_cp_v > 0.0 {
                // `0x828dd528`: extra vertical drop velocity (`controller + 0x0c`) after `damp_range`.
                self.stall_drop = (self.stall_drop + self.flight.gravity * frames)
                    - self.stall_drop * self.flight.stalled_air_cp_v * frames;
            }
            if let Some(vanish) = self.flight.stall_to_vanish_frame {
                // `0x828dd708`: energy bullet stall timer (`controller + 0x08`).
                self.stall_frames += frames;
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
        let delta = step_vel * dt;
        self.distance += delta.length();
        Some(delta)
    }

    /// Effective `(damage_power, damage_recoil)` at the bullet's current flight distance
    /// (`0x827cf1c0` -> `0x827cee08` / `0x827cee18`).
    pub fn effective_damage(&self) -> (f32, f32) {
        let mult = self.decay.multiplier(self.distance);
        (self.damage_power * mult, self.damage_recoil * mult)
    }
}

/// Homing missile projectile (`BULLET_BULLETMISSILE_BIN`, `0x828ec898` -> `0x828e98c0`,
/// `0x828e9b50`, `0x828ea520`, `0x828eb9c8` -> `0x828eaf88`).
#[derive(Component, Clone, Copy, Debug)]
pub struct Missile {
    pub owner: Owner,
    pub velocity: Vec3,
    pub flight: MissileFlight,
    pub decay: RangeDecay,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    pub target: Option<Entity>,
    pub age_frames: f32,
    pub ignited: bool,
    pub distance: f32,
    pub life: f32,
    pub bullet_fx: i32,
    pub hit: i32,
    pub map_hit: Option<&'static BullethitParamSt>,
    pub delete_fx: i32,
    pub after_accel_fx: i32,
    pub hit_se: HitSe,
    /// `acweaponsoundparam.fly_loop` (+0xC): looping flight cue started on spawn.
    pub fly_loop: i16,
    /// `acweaponsoundparam.after_accel_follow` (+0x10): played at boost ignition.
    pub after_accel_follow: i16,
    /// `acweaponsoundparam.se_range_type` (+0x12): CCM audible-range class.
    pub se_range_type: u8,
    /// Recursion depth for sub-munition splitting (`0` for parent, `1` for spawned children).
    pub split_depth: u8,
    pub blast: Option<ImpactBlast>,
}

/// `bullet/bulletglue.bin` mine/trap controller (`0x828e7f38`; state update `0x828e8848`).
#[derive(Component, Clone, Copy, Debug)]
pub struct GlueProjectile {
    pub owner: Owner,
    pub sim: simw::Glue,
    pub damage_type: DamageType,
    pub damage_power: f32,
    pub damage_recoil: f32,
    pub hit: i32,
    pub map_hit: Option<&'static BullethitParamSt>,
    pub hit_se: HitSe,
    /// Payload nesting guard: a self-referential test row (`4150000`) may not re-attach.
    pub depth: u8,
}

/// One sub-munition spawned when a split missile executes `close_act_id == 8` (`0x828de0c8`).
#[derive(Clone, Copy, Debug)]
pub enum SplitChild {
    Missile(Missile),
    Projectile {
        projectile: Projectile,
        kind: Kind,
        bullet_fx: i32,
    },
}

/// Complete sub-munition burst generated by `Missile::build_split_burst`.
#[derive(Clone, Debug)]
pub struct SplitBurst {
    pub children: Vec<(Vec3, SplitChild)>,
    pub split_fx: i32,
    pub split_se: i16,
}

impl Missile {
    /// Creates a player homing missile launched from `gun` along `launch_dir` toward `target`.
    pub fn from_gun(gun: &Gun, launch_dir: Vec3, target: Option<Entity>) -> Self {
        Self::from_gun_owned(gun, launch_dir, target, Owner::Player)
    }

    /// Creates a homing missile owned by `owner`.
    pub fn from_gun_owned(
        gun: &Gun,
        launch_dir: Vec3,
        target: Option<Entity>,
        owner: Owner,
    ) -> Self {
        let flight = gun.missile_flight.unwrap_or_default();
        let dir = launch_dir.normalize_or_zero();
        let dir = if dir == Vec3::ZERO { Vec3::NEG_Z } else { dir };
        let init_speed = gun.init_speed.max(flight.min_speed).max(10.0);
        let max_life = ((flight.accel_end_frame + 120.0) / TICK_RATE).clamp(5.0, 14.0);
        Self {
            owner,
            velocity: dir * init_speed,
            flight,
            decay: gun.decay,
            damage_type: gun.damage_type,
            damage_power: gun.damage_power,
            damage_recoil: gun.damage_recoil,
            target,
            age_frames: 0.0,
            ignited: false,
            distance: 0.0,
            life: max_life,
            bullet_fx: gun.fx.bullet,
            hit: gun.fx.hit,
            map_hit: gun.fx.hit_row,
            delete_fx: gun.fx.delete_fx,
            after_accel_fx: gun.fx.after_accel,
            hit_se: gun.hit_se,
            fly_loop: gun.fly_loop,
            after_accel_follow: gun.after_accel_follow,
            se_range_type: gun.se_range_type,
            split_depth: 0,
            blast: None,
        }
    }

    pub fn with_blast(mut self, blast: Option<ImpactBlast>) -> Self {
        self.blast = blast;
        self
    }

    /// Returns `Some(split)` when `close_act_id == 8` triggers (`0x828eaac0`):
    /// 1. `age_frames >= force_trace_frame` (when `force_trace_frame > 0`).
    /// 2. Either `start_frame > 0 && age_frames >= start_frame`, OR `target_pos` is within
    ///    `start_dist` metres.
    pub fn should_split(&self, pos: Vec3, target_pos: Option<Vec3>) -> Option<MissileSplit> {
        if self.split_depth >= 2 {
            return None;
        }
        let split = self.flight.split?;
        if split.count == 0 || split.arise_id == 0 {
            return None;
        }
        if split.force_trace_frame > 0.0 && self.age_frames < split.force_trace_frame {
            return None;
        }
        let by_frame = split.start_frame > 0.0 && self.age_frames >= split.start_frame;
        let by_dist = split.start_dist > 0.0
            && target_pos
                .is_some_and(|t| pos.distance_squared(t) < split.start_dist * split.start_dist);
        if by_frame || by_dist {
            Some(split)
        } else {
            None
        }
    }

    /// Builds the `once_shoot_count` sub-munition children from `BULLET_BULLETARISE_BIN`
    /// (`0x828de0c8` -> `0x828dded8` -> `0x828ddca8`).
    pub fn build_split_burst(
        &self,
        pos: Vec3,
        target_pos: Option<Vec3>,
        split: MissileSplit,
    ) -> SplitBurst {
        let Some(arise_row) = find(BULLET_BULLETARISE_BIN, split.arise_id) else {
            return SplitBurst {
                children: Vec::new(),
                split_fx: self.delete_fx,
                split_se: self.hit_se.low,
            };
        };
        let arise = &arise_row.data;
        let count = split.count.max(1) as usize;
        let (kind, child_flight, child_mf, child_spd) = match self.owner {
            Owner::Player => flight(arise.bullet_id, split.shoot_speed),
            Owner::Enemy => enemy_flight(arise.bullet_id, split.shoot_speed),
        };
        let sfx_id = u32::try_from(arise.sfx_type).unwrap_or(0);
        let (mut child_fx, mut child_hit_se) = match self.owner {
            Owner::Player => fx_and_hit_se_for(sfx_id),
            Owner::Enemy => enemy_fx_and_hit_se_for(sfx_id),
        };
        if arise.hit_effect_id > 0 {
            if let Some(h) = find(PARAM_BULLETHITSFXPARAM_BIN, arise.hit_effect_id) {
                child_fx.hit = h.data.default2.into();
                child_fx.hit_low = h.data.dry_ac_low_damage.into();
                child_fx.hit_hi = h.data.ac_hi_damage.into();
                child_fx.hit_row = Some(&h.data);
            }
            if let Some(s) = find(PARAM_BULLETHITSEPARAM_BIN, arise.hit_effect_id) {
                child_hit_se.low = s.data.dry_ac_low_damage;
                child_hit_se.hi = s.data.ac_hi_damage;
                child_hit_se.row = Some(&s.data);
            }
        }
        let (damage_type, damage_power, damage_recoil) = if arise.damage_power > 0.0 {
            (
                DamageType::from_raw(arise.damage_type),
                arise.damage_power,
                arise.damage_recoil,
            )
        } else {
            (
                self.damage_type,
                self.damage_power / count as f32,
                self.damage_recoil / count as f32,
            )
        };
        let fwd = target_pos
            .map(|t| (t - pos).normalize_or_zero())
            .filter(|&d| d != Vec3::ZERO)
            .unwrap_or_else(|| self.velocity.normalize_or(Vec3::NEG_Z));
        let up_hint = if fwd.y.abs() > 0.98 { Vec3::X } else { Vec3::Y };
        let right = fwd.cross(up_hint).normalize_or(Vec3::X);
        let up = right.cross(fwd).normalize_or(Vec3::Y);
        let cone = if count <= 4 {
            20.0_f32.to_radians()
        } else {
            28.0_f32.to_radians()
        };

        let mut children = Vec::with_capacity(count);
        for k in 0..count {
            let fan_dir = if count == 1 {
                fwd
            } else {
                let az = std::f32::consts::TAU * (k as f32) / (count as f32) + 0.35;
                let radial = right * az.cos() + up * az.sin();
                (fwd * cone.cos() + radial * cone.sin()).normalize_or(fwd)
            };
            let spawn_pos = pos + fan_dir * 1.2;
            match kind {
                Kind::Missile => {
                    let mf = child_mf.unwrap_or_default();
                    // `0x828ddca8`: child_vel = parent_vel + launch_dir * shoot_speed.
                    let vel = if split.shoot_speed > 0.0 {
                        self.velocity + fan_dir * split.shoot_speed
                    } else {
                        fan_dir * self.velocity.length().max(mf.min_speed).max(40.0)
                    };
                    let max_life = ((mf.accel_end_frame + 120.0) / TICK_RATE).clamp(5.0, 14.0);
                    children.push((
                        spawn_pos,
                        SplitChild::Missile(Missile {
                            owner: self.owner,
                            velocity: vel,
                            flight: mf,
                            decay: self.decay,
                            damage_type,
                            damage_power,
                            damage_recoil,
                            target: self.target,
                            age_frames: 0.0,
                            ignited: false,
                            distance: 0.0,
                            life: max_life,
                            bullet_fx: child_fx.bullet,
                            hit: child_fx.hit,
                            map_hit: child_fx.hit_row,
                            delete_fx: child_fx.delete_fx,
                            after_accel_fx: child_fx.after_accel,
                            hit_se: child_hit_se,
                            fly_loop: self.fly_loop,
                            after_accel_follow: self.after_accel_follow,
                            se_range_type: self.se_range_type,
                            split_depth: self.split_depth + 1,
                            blast: None,
                        }),
                    ));
                }
                Kind::Rigid | Kind::Energy => {
                    let vel = if split.shoot_speed > 0.0 {
                        self.velocity + fan_dir * split.shoot_speed
                    } else {
                        fan_dir * child_spd.max(self.velocity.length()).max(40.0)
                    };
                    children.push((
                        spawn_pos,
                        SplitChild::Projectile {
                            projectile: Projectile {
                                owner: self.owner,
                                velocity: vel,
                                flight: child_flight,
                                decay: self.decay,
                                damage_type,
                                damage_power,
                                damage_recoil,
                                distance: 0.0,
                                stall_drop: 0.0,
                                stall_frames: 0.0,
                                life: MAX_LIFE,
                                hit: child_fx.hit,
                                map_hit: child_fx.hit_row,
                                hit_se: child_hit_se,
                                fly_loop: self.fly_loop,
                                se_range_type: self.se_range_type,
                                blast: None,
                            },
                            kind,
                            bullet_fx: child_fx.bullet,
                        },
                    ));
                }
                _ => {}
            }
        }
        let split_fx = if self.delete_fx > 0 {
            self.delete_fx
        } else if child_fx.muzzle > 0 {
            child_fx.muzzle
        } else {
            self.hit
        };
        let split_se = match self.owner {
            Owner::Player => find(PARAM_ACWEAPONSOUNDPARAM_BIN, sfx_id)
                .map(|r| r.data.shoot)
                .filter(|&s| s > 0)
                .unwrap_or(self.hit_se.low),
            Owner::Enemy => find(PARAM_ENEMYWEAPONSOUNDPARAM_BIN, sfx_id)
                .map(|r| r.data.shoot)
                .filter(|&s| s > 0)
                .unwrap_or(self.hit_se.low),
        };
        SplitBurst {
            children,
            split_fx,
            split_se,
        }
    }

    /// Steps missile flight & homing for `dt` seconds (`0x828ec898` -> `0x828eaf88`).
    /// Returns `Some((world_delta, just_ignited))` or `None` when expired.
    pub fn step(&mut self, pos: Vec3, target_pos: Option<Vec3>, dt: f32) -> Option<(Vec3, bool)> {
        self.life -= dt;
        if self.life <= 0.0 {
            return None;
        }
        let frames = dt * TICK_RATE;
        self.age_frames += frames;

        let in_launch = self.age_frames < self.flight.accel_start_frame;
        let in_boost = self.age_frames >= self.flight.accel_start_frame
            && self.age_frames <= self.flight.accel_end_frame;
        let just_ignited = in_boost && !self.ignited;
        if just_ignited {
            self.ignited = true;
        }

        // Homing steering (`0x828ec300` -> `0x828ea520`): active from `act_start_frame` through `accel_end_frame`.
        let homing = self.age_frames >= self.flight.act_start_frame
            && self.age_frames <= self.flight.accel_end_frame;
        let mut speed = self.velocity.length();
        let mut dir = if speed > 1.0e-4 {
            self.velocity / speed
        } else {
            Vec3::NEG_Z
        };
        if homing {
            if let Some(tpos) = target_pos {
                let to_target = (tpos - pos).normalize_or_zero();
                if to_target != Vec3::ZERO {
                    let dot = dir.dot(to_target).clamp(-1.0, 1.0);
                    let ang = dot.acos();
                    let max_turn = self.flight.trace_turn_deg_s.max(30.0).to_radians() * dt;
                    if ang > 1.0e-4 {
                        let frac = (max_turn / ang).min(1.0);
                        let rot = Quat::from_rotation_arc(dir, to_target);
                        dir = (Quat::IDENTITY.slerp(rot, frac) * dir).normalize_or_zero();
                    }
                }
            }
        }

        // Speed & gravity integration (`0x828e98c0`, `0x828e9b50`, `0x828eaf88`).
        if in_boost {
            let drag = speed * self.flight.air_cp * frames;
            speed = (speed + self.flight.accel * frames - drag).max(0.0);
            if self.flight.max_speed > 0.0 {
                speed = speed.clamp(self.flight.min_speed, self.flight.max_speed);
            }
            self.velocity = dir * speed;
        } else if in_launch {
            self.velocity = dir * speed;
            self.velocity.y -= self.flight.before_accel_gravity * frames;
        } else {
            // Post-burnout coast (`0x828ec8dc..0x828ec8f8`): brake + after_accel_gravity.
            let drag = (speed * self.flight.air_cp + self.flight.brake) * frames;
            speed = (speed - drag).max(0.0);
            self.velocity = dir * speed;
            self.velocity.y -= self.flight.after_accel_gravity * frames;
        }

        let delta = self.velocity * dt;
        self.distance += delta.length();
        Some((delta, just_ignited))
    }

    pub fn effective_damage(&self) -> (f32, f32) {
        let mult = self.decay.multiplier(self.distance);
        (self.damage_power * mult, self.damage_recoil * mult)
    }
}

#[derive(Resource)]
pub(crate) struct Tracers {
    mesh: Handle<Mesh>,
    rigid: Handle<StandardMaterial>,
    energy: Handle<StandardMaterial>,
    missile: Handle<StandardMaterial>,
    enemy_rigid: Handle<StandardMaterial>,
    enemy_energy: Handle<StandardMaterial>,
    enemy_missile: Handle<StandardMaterial>,
}

impl Armament {
    /// First-use melee cues: the 360 `acweaponsoundparam.shoot` swing/ignition/ram cue plus
    /// `bullethitseparam` low/high contact cues for every equipped blade/pile (hands and the
    /// built-in weapon arm). `sound::shot` formats them as category-4 `w%08d` events.
    pub fn melee_preload_cues(&self) -> Vec<String> {
        let mut cues = Vec::new();
        let mut add = |gun: &Gun| {
            if gun.kind != Kind::Blade {
                return;
            }
            for id in [gun.shoot, gun.hit_se.low, gun.hit_se.hi] {
                if id > 0 {
                    cues.push(format!("w{id:08}"));
                }
            }
        };
        add(&self.hands[0]);
        add(&self.hands[1]);
        if self.weapon_arm {
            add(&self.weapon_arm_gun);
        }
        cues
    }

    /// Laser/pile trail FFX id of the first equipped blade (hands, then the built-in weapon
    /// arm): `acweaponsfxparam.bullet_sfx_id` 4104/4211/4216.
    pub fn blade_trail_fx(&self) -> i32 {
        self.hands
            .iter()
            .chain(std::iter::once(&self.weapon_arm_gun))
            .find(|gun| gun.kind == Kind::Blade)
            .map_or(0, |gun| gun.fx.bullet)
    }

    pub fn from_design(design: &AcAssemblyDesignSt) -> Self {
        let ctrl = AcCtrlParam::calculate(design);
        let weapon_arm = part_field(design.arms as i64, 2, "is_weapon_arm") != 0.0;
        let overed = if weapon_arm {
            None
        } else {
            OveredWeaponSpec::from_design(design, &ctrl).map(OveredWeaponState::new)
        };
        // `0x824793c8` -> `0x82479668` -> `0x8247e090`: weapon arms embed one built-in
        // category-10 weapon (9020..9620), but ACVD keeps the ordinary L/R hand weapons.
        // Only hanger bays, shoulder units, and Overed Weapons are disabled.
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
            weapon_arm_gun = gun(wid);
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
            g.aim_data_id = simw::arm_aim_data_id(
                legs_motion_id,
                simw::arm_aim_stance(g.sniper, g.stance),
                g.weapon_size,
            )
            .unwrap_or(0);
        }
        Self {
            hands,
            weapon_arm_gun,
            weapon_arm_part: design.arms as u16,
            bays,
            shoulder,
            overed,
            weapon_arm,
            weapon_arm_state: acvd_sim::weapons::WeaponArmState::for_part(design.arms as u16),
            prev_weapon_switch: false,
            weapon_arm_accum: 0.0,
            salvo: Vec::new(),
            salvo_timer: 0.0,
            salvo_index: 0,
            arm_salvo: Vec::new(),
            arm_salvo_timer: 0.0,
            arm_salvo_index: 0,
        }
    }
}

const WEAPON_ARM_MUZZLES_2: &[u8] = &[101, 102];
const WEAPON_ARM_MUZZLES_101_108: &[u8] = &[101, 102, 103, 104, 105, 106, 107, 108];
const WEAPON_ARM_MUZZLES_101_116: &[u8] = &[
    101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116,
];
const WEAPON_ARM_MUZZLES_101_106: &[u8] = &[101, 102, 103, 104, 105, 106];
const WEAPON_ARM_MUZZLES_101_107: &[u8] = &[101, 107];
const WEAPON_ARM_MUZZLES_101_108_SINGLE: &[u8] = &[101, 108];
const WEAPON_ARM_CARTRIDGE_101_110: &[u8] = &[105, 106, 107, 108, 109, 110];
const WEAPON_ARM_CARTRIDGE_108: &[u8] = &[108];
const WEAPON_ARM_CARTRIDGE_109_110: &[u8] = &[109, 110];
const WEAPON_ARM_CARTRIDGE_105_108: &[u8] = &[105, 106, 107, 108];
const WEAPON_ARM_CARTRIDGE_111_116: &[u8] = &[111, 112, 113, 114, 115, 116];

/// Primary muzzle dummies present on each weapon-arm FLVER (`flvdummies` on all 18
/// `am7020..am7620` models). These are the sockets the muzzle FFX table uses; the secondary
/// casing/vent and missile-tube sockets are [`weapon_arm_cartridge_ids`].
fn weapon_arm_muzzle_ids(part: u16) -> &'static [u8] {
    match part {
        7020 => WEAPON_ARM_MUZZLES_2,
        7110..=7140 => WEAPON_ARM_MUZZLES_101_108_SINGLE,
        7210 => WEAPON_ARM_MUZZLES_101_108,
        7220 | 7230 => WEAPON_ARM_MUZZLES_101_116,
        7310 | 7320 | 7410 | 7420 => WEAPON_ARM_MUZZLES_2,
        7510..=7540 => WEAPON_ARM_MUZZLES_101_107,
        7610 => WEAPON_ARM_MUZZLES_101_106,
        7620 => WEAPON_ARM_MUZZLES_101_108,
        _ => WEAPON_ARM_MUZZLES_101_116,
    }
}

/// Casing/vent/missile-tube dummies used by the cartridge and auxiliary FFX fields. When a
/// model has no dedicated port the muzzle socket is the fallback.
fn weapon_arm_cartridge_ids(part: u16) -> &'static [u8] {
    match part {
        7020 => WEAPON_ARM_CARTRIDGE_101_110,
        7110..=7140 => WEAPON_ARM_CARTRIDGE_108,
        7210 => WEAPON_ARM_CARTRIDGE_105_108,
        7510..=7540 => WEAPON_ARM_CARTRIDGE_109_110,
        7220 | 7230 => WEAPON_ARM_CARTRIDGE_111_116,
        7610 => WEAPON_ARM_CARTRIDGE_105_108,
        7620 => WEAPON_ARM_CARTRIDGE_105_108,
        _ => &[],
    }
}

pub fn hardpoint(placement: &Placement) -> Option<Hardpoint> {
    Some(Hardpoint {
        hand: match placement.column {
            "armwep_r" => Hand::Right,
            "armwep_l" => Hand::Left,
            _ => return None,
        },
    })
}

pub fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands.insert_resource(Tracers {
        mesh: meshes.add(Cuboid::new(0.2, 0.2, 1.6)),
        rigid: materials.add(StandardMaterial {
            base_color: Color::srgb(1.0, 0.85, 0.35),
            emissive: LinearRgba::rgb(8.0, 5.0, 1.0),
            unlit: true,
            ..default()
        }),
        energy: materials.add(StandardMaterial {
            base_color: Color::srgb(0.4, 0.85, 1.0),
            emissive: LinearRgba::rgb(1.0, 4.0, 10.0),
            unlit: true,
            ..default()
        }),
        missile: materials.add(StandardMaterial {
            base_color: Color::srgb(1.0, 0.55, 0.15),
            emissive: LinearRgba::rgb(10.0, 4.0, 0.6),
            unlit: true,
            ..default()
        }),
        enemy_rigid: materials.add(StandardMaterial {
            base_color: Color::srgb(1.0, 0.35, 0.15),
            emissive: LinearRgba::rgb(12.0, 3.0, 0.8),
            unlit: true,
            ..default()
        }),
        enemy_energy: materials.add(StandardMaterial {
            base_color: Color::srgb(0.45, 0.95, 1.0),
            emissive: LinearRgba::rgb(1.5, 6.0, 12.0),
            unlit: true,
            ..default()
        }),
        enemy_missile: materials.add(StandardMaterial {
            base_color: Color::srgb(1.0, 0.25, 0.25),
            emissive: LinearRgba::rgb(12.0, 2.5, 1.0),
            unlit: true,
            ..default()
        }),
    });
}

/// Spawns one enemy projectile or homing missile (`Owner::Enemy`) from `origin` along `aim`,
/// with muzzle flash FFX, bullet FFX + glowing tracer mesh, and sound cue.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_enemy_shot(
    commands: &mut Commands,
    assets: &Tracers,
    cues: &mut Cues,
    sources: &mut Assets<AudioSource>,
    gun: &Gun,
    origin: Vec3,
    aim: Vec3,
    target_entity: Option<Entity>,
) {
    let dir = aim.normalize_or_zero();
    if dir == Vec3::ZERO || gun.kind == Kind::Skip {
        return;
    }
    if let Some(spec) = gun.glue {
        let glue = simw::Glue::new(spec, origin, dir, gun.init_speed.max(1.0));
        commands.spawn((
            Transform::from_translation(origin).looking_to(dir, Vec3::Y),
            GlueProjectile {
                owner: Owner::Enemy,
                sim: glue,
                damage_type: gun.damage_type,
                damage_power: gun.damage_power,
                damage_recoil: gun.damage_recoil,
                hit: gun.fx.hit,
                map_hit: gun.fx.hit_row,
                hit_se: gun.hit_se,
                depth: 0,
            },
            Mesh3d(assets.mesh.clone()),
            MeshMaterial3d(assets.enemy_rigid.clone()),
        ));
        return;
    }
    if gun.shoot > 0 {
        sound::shot(commands, cues, sources, gun.shoot, origin);
    }
    if gun.fx.muzzle > 0 {
        commands.spawn((
            Sfx::new(gun.fx.muzzle),
            Transform::from_translation(origin)
                .looking_to(-dir, Vec3::Y)
                .with_scale(Vec3::splat(MUZZLE_SCALE)),
        ));
    }
    if gun.fx.cartridge > 0 {
        commands.spawn((
            Sfx::new(gun.fx.cartridge),
            Transform::from_translation(origin).looking_to(-dir, Vec3::Y),
        ));
    }
    let tf = Transform::from_translation(origin).looking_to(dir, Vec3::Y);
    if gun.kind == Kind::Missile {
        let missile = Missile::from_gun_owned(gun, dir, target_entity, Owner::Enemy);
        if gun.fx.bullet > 0 {
            commands
                .spawn((
                    tf,
                    missile,
                    Visibility::default(),
                    Mesh3d(assets.mesh.clone()),
                    MeshMaterial3d(assets.enemy_missile.clone()),
                ))
                .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
        } else {
            commands.spawn((
                Mesh3d(assets.mesh.clone()),
                MeshMaterial3d(assets.enemy_missile.clone()),
                tf,
                missile,
            ));
        }
    } else {
        let shot = Projectile::from_gun_owned(gun, dir, Owner::Enemy);
        let material = match gun.kind {
            Kind::Energy => assets.enemy_energy.clone(),
            _ => assets.enemy_rigid.clone(),
        };
        if gun.fx.bullet > 0 {
            commands
                .spawn((
                    tf,
                    shot,
                    Visibility::default(),
                    Mesh3d(assets.mesh.clone()),
                    MeshMaterial3d(material),
                ))
                .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
        } else {
            commands.spawn((
                Mesh3d(assets.mesh.clone()),
                MeshMaterial3d(material),
                tf,
                shot,
            ));
        }
    }
}

/// One system parameter, so `fire` stays inside Bevy's 16-parameter limit.
#[derive(SystemParam)]
pub(crate) struct Speaker<'w> {
    cues: ResMut<'w, Cues>,
    sources: ResMut<'w, Assets<AudioSource>>,
}

/// Starts `acweaponsoundparam.fly_loop` (+0xC) for each new projectile/missile. The 360
/// `0x82891ce8` selects +0xC (fly), +0xE (after accel) or +0x10 (after accel follow) from the
/// thrust sign; the follow cue is played at `just_ignited` and this loop covers the flight.
/// Voices are parented to the round, so `despawn` removes them with it.
pub(crate) fn start_flight_loops(
    mut commands: Commands,
    mut speaker: Speaker,
    projectiles: Query<(Entity, &Projectile, &Transform), Added<Projectile>>,
    missiles: Query<(Entity, &Missile, &Transform), Added<Missile>>,
) {
    for (entity, projectile, transform) in &projectiles {
        attach_flight_loop(
            &mut commands,
            &mut speaker,
            entity,
            projectile.fly_loop,
            transform.translation,
            projectile.se_range_type,
        );
    }
    for (entity, missile, transform) in &missiles {
        attach_flight_loop(
            &mut commands,
            &mut speaker,
            entity,
            missile.fly_loop,
            transform.translation,
            missile.se_range_type,
        );
    }
}

fn attach_flight_loop(
    commands: &mut Commands,
    speaker: &mut Speaker,
    owner: Entity,
    cue: i16,
    at: Vec3,
    range_type: u8,
) {
    let voices = sound::loop_shot(
        commands,
        &mut speaker.cues,
        &mut speaker.sources,
        cue,
        at,
        range_type,
    );
    for voice in voices {
        commands.entity(voice).insert(ChildOf(owner));
    }
}

/// The body clip and the weapon players. Grouped so `fire` stays within Bevy's parameter limit.
#[derive(SystemParam)]
pub(crate) struct Body<'w> {
    anims: Option<ResMut<'w, WeaponAnims>>,
    garage: Res<'w, crate::Garage>,
    motion: Option<ResMut<'w, Motion>>,
    shift: Option<Res<'w, Shift>>,
}

/// World transforms of the weapon roots and of any joint (last frame's propagation).
#[derive(SystemParam)]
pub(crate) struct Rigging<'w, 's> {
    hardpoints: Query<'w, 's, (&'static Hardpoint, &'static GlobalTransform)>,
    shoulder: Query<'w, 's, &'static GlobalTransform, With<ShoulderHardpoint>>,
    globals: Query<'w, 's, (&'static GlobalTransform, Option<&'static ChildOf>)>,
}

impl Rigging<'_, '_> {
    fn aim_frame(
        &self,
        shoulder: Entity,
        hand: Hand,
        muzzle: Option<Entity>,
        aim: Vec3,
    ) -> Option<AimFrame> {
        let (joint, child_of) = self.globals.get(shoulder).ok()?;
        let (parent, _) = self.globals.get(child_of?.parent()).ok()?;
        let (_, root) = self.hardpoints.iter().find(|(h, _)| h.hand == hand)?;
        let barrel = muzzle
            .and_then(|m| self.globals.get(m).ok())
            .map(|(m, _)| m.translation() - root.translation())
            .filter(|b| b.length_squared() > 1.0e-4)
            .unwrap_or_else(|| root.forward().into());
        Some(AimFrame {
            parent: parent.rotation(),
            barrel: joint.rotation().inverse() * barrel.normalize(),
            aim,
        })
    }
}

pub fn fire(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    held: Res<Held>,
    piloting: Res<Piloting>,
    assets: Res<Tracers>,
    pads: Query<&Gamepad>,
    mut test_switch: Option<ResMut<TestWeaponSwitch>>,
    mut speaker: Speaker,
    mut commands: Commands,
    mut acs: Query<
        (
            &mut Pilot,
            &mut Armament,
            &Transform,
            Option<&mut Status>,
            Option<&mut crate::fcs::Fcs>,
            Option<&PlayerHealth>,
        ),
        Without<ClipJoint>,
    >,
    rigging: Rigging,
    points: Query<(Entity, &EffectPoint, &GlobalTransform)>,
    shot: Option<Res<acvd_render::app::Shot>>,
    mut body: Body,
    mut posed: Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
) {
    if !piloting.0 {
        return;
    }
    let dt = time.delta_secs();
    let Ok((mut pilot, mut arms, ac_tf, mut status, mut fcs, player_health)) = acs.single_mut()
    else {
        return;
    };
    if player_health.is_some_and(|h| h.destroyed) {
        return;
    }
    let down = |k: KeyCode| keys.pressed(k) || held.0.contains(&k);
    let mut want = [
        down(KeyCode::KeyF) || mouse.pressed(MouseButton::Right),
        down(KeyCode::KeyC) || mouse.pressed(MouseButton::Left),
    ];
    let mut want_shoulder = down(KeyCode::KeyG) || down(KeyCode::KeyX) || down(KeyCode::Tab);
    // Manual (lang/en/text/menu/manual.fmg): R2 right arm weapon, L2 left, R1 shoulder weapon.
    for pad in &pads {
        want[0] |= pad.pressed(GamepadButton::RightTrigger2);
        want[1] |= pad.pressed(GamepadButton::LeftTrigger2);
        want_shoulder |= pad.pressed(GamepadButton::RightTrigger);
    }
    // Bay shift (manual 20403): while the modifier is held, the fire buttons exchange that
    // arm with its bay weapon instead of shooting. Once started, only the shifting arm is
    // blocked from firing (360 independent arm layers 0x0a/0x0b).
    // Scan Mode (`AC + 0xdb0 != 0`, `0x828b51e0` -> `0x82879d58(_, 0)`, `manual.fmg` 20407):
    // weapon fire is disabled while in Scan Mode (R2 becomes Target Scan).
    // Kick / Blade active (`AcActRestrictionParamSt` rows 2, 3, 9: `b_shoot == 0`): block fire.
    let shift_mod = keys.pressed(KeyCode::KeyR)
        || held.0.contains(&KeyCode::KeyR)
        || pads.iter().any(|pad| pad.pressed(GamepadButton::North));
    // Weapon Switch / Bay Swap is an edge on the shift modifier + either hand trigger.
    // For a weapon-arm design it toggles hands-active (stowed) <-> arm-active (deployed).
    let switch_down = shift_mod && (want[0] || want[1]);
    let mut switch_request = arms.weapon_arm && switch_down && !arms.prev_weapon_switch;
    arms.prev_weapon_switch = switch_down;
    // A `--shot` verification hook must start relative to the capture frame, not the much
    // earlier `Shot::ready` flip: deploy completes during `SHOT_DELAY`, so starting at
    // readiness always captures `Deployed`. Start half a deploy before capture instead.
    if let Some(test) = test_switch.as_deref_mut() {
        if arms.weapon_arm {
            let deploy_seconds = acvd_sim::weapons::WEAPON_ARM_CLIP_FRAMES
                / acvd_sim::weapons::WEAPON_ARM_DEPLOY_SPEED
                / acvd_sim::tick::TICK_HZ as f32;
            // The stow verification needs the deploy to finish before the shot, so it keeps the
            // old readiness gate and then folds once the arm reaches a deployed phase.
            let deploy_lead = if test.stow_after_deploy {
                f32::INFINITY
            } else {
                deploy_seconds * 0.5
            };
            let test_switch_ready = shot
                .as_ref()
                .is_none_or(|s| s.ready && s.seconds_until_capture() <= deploy_lead);
            if test_switch_ready {
                if test.deploy {
                    test.deploy = false;
                    switch_request = true;
                } else if test.stow_after_deploy
                    && matches!(
                        arms.weapon_arm_state.phase,
                        acvd_sim::weapons::WeaponArmPhase::Deployed
                            | acvd_sim::weapons::WeaponArmPhase::Ready
                            | acvd_sim::weapons::WeaponArmPhase::Firing
                    )
                {
                    test.stow_after_deploy = false;
                    switch_request = true;
                }
            }
        }
    }
    let ow_blocks = arms
        .overed
        .as_ref()
        .is_some_and(OveredWeaponState::blocks_normal_fire);
    if shift_mod || pilot.scan_mode || pilot.in_kick() || pilot.in_blade() || ow_blocks {
        want = [false, false];
        want_shoulder = false;
    } else if let Some(shift) = body.shift.as_deref() {
        if shift.is_active(Hand::Right) {
            want[0] = false;
        }
        if shift.is_active(Hand::Left) {
            want[1] = false;
        }
    }
    let aim = pilot.aim_direction();
    let frames = dt * TICK_RATE;
    // A shifting hand's weapon is on the rack: its arm overlay owns the bones, and the other
    // hand keeps aiming normally. `Shift` is a persistent resource, so test the hands, not the
    // resource's presence.
    let shifting = body.shift.as_ref().map_or([false, false], |s| {
        [s.is_active(Hand::Right), s.is_active(Hand::Left)]
    });
    // A deployed/transforming weapon arm owns the arm chain; only while stowed do the
    // ordinary hand weapons select their ready/sniper body stance.
    let sniper_hand = if arms.weapon_arm
        && arms.weapon_arm_state.phase != acvd_sim::weapons::WeaponArmPhase::Stowed
    {
        None
    } else {
        (0..2).find(|&i| arms.hands[i].stance && want[i]).map(|i| {
            if i == 0 {
                Hand::Right
            } else {
                Hand::Left
            }
        })
    };
    let disc = body.garage.disc.clone();
    if body.shift.is_none() {
        if let Some(motion) = body.motion.as_mut() {
            if let Some(anims) = body.anims.as_mut() {
                anims.sniper.update(sniper_hand, motion, &disc, &mut *pilot);
            }
        }
    }
    // Ready-position camera stance (`0x8285db68` row 40 -> 49 + `0x8285e418` zoom FOV override).
    pilot.ready_cam = if let Some(hand) = sniper_hand {
        let gun = &arms.hands[usize::from(hand == Hand::Left)];
        let deployed = body.anims.as_ref().is_none_or(|a| a.sniper.allows(hand));
        if deployed && gun.snipe_fov > 0.0 {
            ReadyCamera::Zoomed {
                fov_deg: gun.snipe_fov,
                turn_scale: gun.snipe_turn_scale,
            }
        } else {
            ReadyCamera::Deploying
        }
    } else if arms.weapon_arm
        && arms.weapon_arm_state.phase != acvd_sim::weapons::WeaponArmPhase::Stowed
        && arms.weapon_arm_gun.stance
        && (want[0] || want[1])
    {
        let gun = &arms.weapon_arm_gun;
        if gun.snipe_fov > 0.0 {
            ReadyCamera::Zoomed {
                fov_deg: gun.snipe_fov,
                turn_scale: gun.snipe_turn_scale,
            }
        } else {
            ReadyCamera::Deploying
        }
    } else {
        ReadyCamera::Off
    };
    if arms.weapon_arm {
        let want_wa = want[0] || want[1];
        // One cat-10 blade in `hands[0]`; the pressed trigger selects the active Vendetta
        // blade chain and hit socket (left-only = left, right/both = right).
        let wa_side = usize::from(want[1] && !want[0]);
        let arm_stance = arms.weapon_arm_gun.stance;
        // One clock for the whole sim: 60 Hz fixed steps driven from wall-clock seconds, so
        // 60/144/240 FPS all reach the same clip frame at the same time.
        let mut accum = arms.weapon_arm_accum;
        acvd_sim::weapons::advance_weapon_arm_clock(
            &mut arms.weapon_arm_state,
            &mut accum,
            dt,
            !pilot.scan_mode,
            switch_request,
            want_wa,
            arm_stance,
        );
        arms.weapon_arm_accum = accum;
        let arm_engaged = !hand_aim_enabled(arms.weapon_arm_state.phase);
        let arm_can_fire = arms.weapon_arm_state.can_fire(arm_stance);
        let mut wa_fired = false;
        // Collect weapon-arm muzzle effect points (even IDs 102/104/.../116 = right arm,
        // odd IDs 101/103/.../115 = left arm), interleaved right-then-left.
        let mut right_muzzles: Vec<(u8, Entity, Vec3)> = Vec::new();
        let mut left_muzzles: Vec<(u8, Entity, Vec3)> = Vec::new();
        let muzzle_ids = weapon_arm_muzzle_ids(arms.weapon_arm_part);
        for (ent, pt, gt) in points.iter() {
            if pt.column == "arms" && muzzle_ids.contains(&pt.id) {
                if pt.id % 2 == 0 {
                    right_muzzles.push((pt.id, ent, gt.translation()));
                } else {
                    left_muzzles.push((pt.id, ent, gt.translation()));
                }
            }
        }
        right_muzzles.sort_by_key(|m| m.0);
        left_muzzles.sort_by_key(|m| m.0);
        let mut muzzles: Vec<(Entity, Vec3)> = Vec::new();
        let max_len = right_muzzles.len().max(left_muzzles.len());
        for k in 0..max_len {
            if let Some(&(_, e, p)) = right_muzzles.get(k) {
                muzzles.push((e, p));
            }
            if let Some(&(_, e, p)) = left_muzzles.get(k) {
                muzzles.push((e, p));
            }
        }
        let fallback_origin = rigging
            .hardpoints
            .iter()
            .next()
            .map_or(ac_tf.translation + Vec3::Y * 4.5, |(_, t)| t.translation());

        if arm_engaged {
            arms.weapon_arm_gun.cooldown = (arms.weapon_arm_gun.cooldown - frames).max(0.0);
            if let Some(cue) = arms.weapon_arm_gun.tick_reload_cue(frames) {
                sound::shot_ranged(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    cue,
                    fallback_origin,
                    arms.weapon_arm_gun.se_range_type,
                );
            }
            if arms.weapon_arm_gun.kind == Kind::Blade {
                let gun = &mut arms.weapon_arm_gun;
                if let Some(blade) = gun.blade {
                    let has_ammo = blade.infinite_ammo || gun.remaining > 0;
                    if want_wa
                        && arm_can_fire
                        && has_ammo
                        && gun.cooldown <= 0.0
                        && !pilot.in_blade()
                        && !pilot.in_kick()
                        && pilot.en >= gun.en_drain
                    {
                        let target = fcs
                            .as_deref()
                            .and_then(|f| f.locked.as_ref())
                            .map(|l| (l.entity.to_bits(), l.world_pos));
                        let launch = BladeLaunch {
                            hand_idx: wa_side,
                            // am7020/am7610 family body action 221 (`0xdd`, 0x82883370);
                            // the 40-frame `a00_006` arm clip runs from BladePhase::Swing.
                            body_action: 221,
                            physical: blade.physical,
                            target,
                            target_valid: target.is_some(),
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
                        if pilot.start_blade(launch) {
                            wa_fired = true;
                            let _ = pilot.try_drain_en(gun.en_drain);
                            if !blade.infinite_ammo {
                                gun.remaining = gun.remaining.saturating_sub(1);
                            }
                            gun.start_reload();
                            if let Some(status) = status.as_deref_mut() {
                                status.en = pilot.en;
                                status.en_max = pilot.en_max;
                            }
                            sound::shot(
                                &mut commands,
                                &mut speaker.cues,
                                &mut speaker.sources,
                                gun.shoot,
                                fallback_origin,
                            );
                        }
                    }
                }
            } else if arms.weapon_arm_gun.kind == Kind::Missile {
                if arms.arm_salvo.is_empty()
                    && want_wa
                    && arm_can_fire
                    && arms.weapon_arm_gun.remaining > 0
                    && arms.weapon_arm_gun.cooldown <= 0.0
                    && pilot.en >= arms.weapon_arm_gun.en_drain
                {
                    let burst = arms.weapon_arm_gun.burst_count.max(1) as usize;
                    let rem = arms.weapon_arm_gun.remaining as usize;
                    if arms.weapon_arm_gun.is_missile {
                        let locks = fcs
                            .as_deref_mut()
                            .map_or_else(Vec::new, crate::fcs::Fcs::take_missile_locks);
                        if locks.is_empty() {
                            for _ in 0..burst.min(rem) {
                                arms.arm_salvo.push(None);
                            }
                        } else {
                            for target in locks {
                                for _ in 0..burst {
                                    if arms.arm_salvo.len() >= rem {
                                        break;
                                    }
                                    arms.arm_salvo.push(Some(target));
                                }
                            }
                        }
                    } else {
                        // Rocket / dumbfire weapon arm (e.g. am7230 wep 9230: burst_count=2, lock_once=8).
                        let salvo_count =
                            (burst * arms.weapon_arm_gun.weapon_lock_max.max(1) as usize).min(rem);
                        for _ in 0..salvo_count {
                            arms.arm_salvo.push(None);
                        }
                    }
                    if !arms.arm_salvo.is_empty() {
                        wa_fired = true;
                        arms.arm_salvo_timer = 0.0;
                        arms.arm_salvo_index = 0;
                        arms.weapon_arm_gun.start_reload();
                    }
                }
                if !arms.arm_salvo.is_empty() {
                    arms.arm_salvo_timer = (arms.arm_salvo_timer - frames).max(0.0);
                    if arms.arm_salvo_timer <= 0.0 {
                        let target_opt = arms.arm_salvo.remove(0);
                        if arms.weapon_arm_gun.remaining > 0
                            && pilot.try_drain_en(arms.weapon_arm_gun.en_drain)
                        {
                            if let Some(status) = status.as_deref_mut() {
                                status.en = pilot.en;
                                status.en_max = pilot.en_max;
                            }
                            let (muzzle_ent, origin) = if muzzles.is_empty() {
                                (None, fallback_origin)
                            } else {
                                let (e, p) =
                                    muzzles[(arms.arm_salvo_index as usize) % muzzles.len()];
                                (Some(e), p)
                            };
                            arms.weapon_arm_gun.remaining =
                                arms.weapon_arm_gun.remaining.saturating_sub(1);
                            sound::shot(
                                &mut commands,
                                &mut speaker.cues,
                                &mut speaker.sources,
                                arms.weapon_arm_gun.shoot,
                                origin,
                            );
                            if arms.weapon_arm_gun.fx.muzzle > 0 {
                                if let Some(point) = muzzle_ent {
                                    commands.spawn((
                                        Sfx::new(arms.weapon_arm_gun.fx.muzzle),
                                        Transform::from_scale(Vec3::splat(MUZZLE_SCALE)),
                                        Visibility::default(),
                                        ChildOf(point),
                                    ));
                                } else {
                                    commands.spawn((
                                        Sfx::new(arms.weapon_arm_gun.fx.muzzle),
                                        Transform::from_translation(origin)
                                            .looking_to(-aim, Vec3::Y)
                                            .with_scale(Vec3::splat(MUZZLE_SCALE)),
                                    ));
                                }
                            }
                            let wa_aim = if target_opt.is_none() {
                                fcs.as_deref()
                                    .and_then(|f| f.locked.as_ref())
                                    .map(|l| (l.world_pos - origin).normalize_or_zero())
                                    .filter(|&d| d != Vec3::ZERO)
                                    .unwrap_or(aim)
                            } else {
                                aim
                            };
                            let right = wa_aim.cross(Vec3::Y).normalize_or_zero();
                            let side = if arms.arm_salvo_index % 2 == 0 {
                                1.0
                            } else {
                                -1.0
                            };
                            let launch_dir = if target_opt.is_some() {
                                (wa_aim + Vec3::Y * 0.25 + right * (0.22 * side))
                                    .normalize_or(wa_aim)
                            } else {
                                wa_aim
                            };
                            arms.arm_salvo_index = arms.arm_salvo_index.wrapping_add(1);
                            let missile =
                                Missile::from_gun(&arms.weapon_arm_gun, launch_dir, target_opt);
                            let tf =
                                Transform::from_translation(origin).looking_to(launch_dir, Vec3::Y);
                            if arms.weapon_arm_gun.fx.bullet > 0 {
                                commands
                                    .spawn((
                                        tf,
                                        missile,
                                        Visibility::default(),
                                        Mesh3d(assets.mesh.clone()),
                                        MeshMaterial3d(assets.missile.clone()),
                                    ))
                                    .with_child((
                                        Sfx::new(arms.weapon_arm_gun.fx.bullet),
                                        Transform::default(),
                                    ));
                            } else {
                                commands.spawn((
                                    Mesh3d(assets.mesh.clone()),
                                    MeshMaterial3d(assets.missile.clone()),
                                    tf,
                                    missile,
                                ));
                            }
                        }
                        arms.arm_salvo_timer = arms.weapon_arm_gun.burst_interval.max(3.0);
                    }
                }
            } else {
                let weapon_arm_part = arms.weapon_arm_part;
                let gun = &mut arms.weapon_arm_gun;
                let can = gun.kind != Kind::Skip
                    && gun.remaining > 0
                    && gun.cooldown <= 0.0
                    && pilot.en >= gun.en_drain;
                if want_wa && arm_can_fire && can && pilot.try_drain_en(gun.en_drain) {
                    wa_fired = true;
                    if gun.stance {
                        pilot.trigger_impact_shake(220.0);
                        pilot.trigger_rumble_shake(
                            0.14,
                            Vec2::new(0.06, 0.12),
                            Vec2::new(0.02, 0.02),
                        );
                    }
                    if let Some(anims) = body.anims.as_mut() {
                        anims.kick(Hand::Right, gun.sniper);
                        anims.kick(Hand::Left, gun.sniper);
                    }
                    if let Some(status) = status.as_deref_mut() {
                        status.en = pilot.en;
                        status.en_max = pilot.en_max;
                    }
                    let shots = (gun.burst_count.max(1) as usize).min(gun.remaining as usize);
                    gun.remaining = gun.remaining.saturating_sub(shots as u16);
                    gun.start_reload();
                    sound::shot(
                        &mut commands,
                        &mut speaker.cues,
                        &mut speaker.sources,
                        gun.shoot,
                        muzzles.first().map_or(fallback_origin, |&(_, p)| p),
                    );
                    // Spawn muzzle flash once per active barrel (up to `shots`).
                    let barrel_count = muzzles.len().min(shots);
                    if gun.fx.muzzle > 0 {
                        if barrel_count > 0 {
                            for &(point, _) in muzzles.iter().take(barrel_count) {
                                commands.spawn((
                                    Sfx::new(gun.fx.muzzle),
                                    Transform::from_scale(Vec3::splat(MUZZLE_SCALE)),
                                    Visibility::default(),
                                    ChildOf(point),
                                ));
                            }
                        } else {
                            commands.spawn((
                                Sfx::new(gun.fx.muzzle),
                                Transform::from_translation(fallback_origin)
                                    .looking_to(-aim, Vec3::Y)
                                    .with_scale(Vec3::splat(MUZZLE_SCALE)),
                            ));
                        }
                    }
                    if gun.fx.cartridge > 0 {
                        let cartridge_ids = weapon_arm_cartridge_ids(weapon_arm_part);
                        let carts: Vec<Entity> = points
                            .iter()
                            .filter(|(_, p, _)| p.column == "arms" && cartridge_ids.contains(&p.id))
                            .map(|(e, _, _)| e)
                            .collect();
                        if !carts.is_empty() {
                            for &point in carts.iter().take(barrel_count.max(1)) {
                                commands.spawn((
                                    Sfx::new(gun.fx.cartridge),
                                    Transform::default(),
                                    Visibility::default(),
                                    ChildOf(point),
                                ));
                            }
                        } else if barrel_count > 0 {
                            for &(point, _) in muzzles.iter().take(barrel_count) {
                                commands.spawn((
                                    Sfx::new(gun.fx.cartridge),
                                    Transform::default(),
                                    Visibility::default(),
                                    ChildOf(point),
                                ));
                            }
                        } else {
                            commands.spawn((
                                Sfx::new(gun.fx.cartridge),
                                Transform::from_translation(fallback_origin)
                                    .looking_to(-aim, Vec3::Y),
                            ));
                        }
                    }
                    let pellets_per_barrel = if muzzles.is_empty() {
                        shots
                    } else {
                        shots.div_ceil(muzzles.len())
                    };
                    for k in 0..shots {
                        let origin = if muzzles.is_empty() {
                            fallback_origin
                        } else {
                            muzzles[k % muzzles.len()].1
                        };
                        let base_aim = fcs
                            .as_deref()
                            .map_or(aim, |f| f.aim_for_hand(0, origin, gun.init_speed, aim));
                        let shot_aim = if pellets_per_barrel > 1 {
                            // Scatter/shotgun weapon arm (e.g. am7410/7420): slight deterministic pellet cone.
                            let right = base_aim.cross(Vec3::Y).normalize_or(Vec3::X);
                            let up = right.cross(base_aim).normalize_or(Vec3::Y);
                            let az = std::f32::consts::TAU * (k as f32) / (shots as f32);
                            let spread = 0.035;
                            (base_aim + (right * az.cos() + up * az.sin()) * spread)
                                .normalize_or(base_aim)
                        } else {
                            base_aim
                        };
                        let shot = (
                            Transform::from_translation(origin).looking_to(shot_aim, Vec3::Y),
                            Projectile::from_gun(gun, shot_aim),
                        );
                        if gun.fx.bullet > 0 {
                            commands
                                .spawn((shot, Visibility::default()))
                                .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
                        } else {
                            let material = match gun.kind {
                                Kind::Energy => assets.energy.clone(),
                                _ => assets.rigid.clone(),
                            };
                            commands.spawn((
                                Mesh3d(assets.mesh.clone()),
                                MeshMaterial3d(material),
                                shot,
                            ));
                        }
                    }
                }
            }
            // A blade's arm attack is presentation-driven from `BladePhase::Swing`
            // (`sync_state_blade`), not the ranged Firing phase.
            if wa_fired && arms.weapon_arm_gun.kind != Kind::Blade {
                arms.weapon_arm_state.on_fired();
            }
        }
        if let Some(anims) = body.anims.as_mut() {
            anims.sync_weapon_arm_hand_weapons(arm_engaged, frames);
            // Weapon-arm blade rows 309-312 select body clips `a01_120/121`; only that shared
            // clip carries the `l/r_arm01..arm02` sweep. Do not sample a locomotion clip that
            // would feed a bogus shoulder delta, and keep the last sweep through the body
            // clip's follow-through after `BladeState` ends.
            let body_sweep = body.motion.as_ref().and_then(|m| {
                matches!(m.current_anim_id, 120 | 121)
                    .then(|| WeaponArmRig::body_arm_sweep(&m.clip, &m.skeleton, m.frame))
            });
            if let Some(wa) = anims.weapon_arm.as_mut() {
                let tae_events = wa.sync_state_blade(
                    &arms.weapon_arm_state,
                    pilot.blade.as_ref(),
                    body_sweep,
                    frames,
                );
                wa.apply(&mut posed);
                play_weapon_arm_tae(
                    &tae_events,
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    &points,
                );
            }
            // The built-in weapon arm owns the arm chain only while deployed/transforming.
            // The ordinary hand weapons (and their arm-raise IK) stay off until Stowed again;
            // clear any held aim/recoil so stowing cannot resume a stale raised pose.
            if arm_engaged {
                anims.clear_hand_aim();
            }
        }
        if arm_engaged {
            return;
        }
    }

    let mut hand_deploy = [false; 2];
    for (i, gun) in arms.hands.iter_mut().enumerate() {
        gun.cooldown = (gun.cooldown - dt * TICK_RATE).max(0.0);
        let hand = if i == 0 { Hand::Right } else { Hand::Left };
        let origin = rigging
            .hardpoints
            .iter()
            .find(|(h, _)| h.hand == hand)
            .map_or(ac_tf.translation, |(_, t)| t.translation());
        if let Some(cue) = gun.tick_reload_cue(dt * TICK_RATE) {
            sound::shot_ranged(
                &mut commands,
                &mut speaker.cues,
                &mut speaker.sources,
                cue,
                origin,
                gun.se_range_type,
            );
        }
        if gun.kind == Kind::Blade {
            let Some(blade) = gun.blade else { continue };
            let has_ammo = blade.infinite_ammo || gun.remaining > 0;
            if want[i]
                && has_ammo
                && gun.cooldown <= 0.0
                && !pilot.in_blade()
                && !pilot.in_kick()
                && pilot.en >= gun.en_drain
            {
                let target = fcs
                    .as_deref()
                    .and_then(|f| f.locked.as_ref())
                    .map(|l| (l.entity.to_bits(), l.world_pos));
                let launch = BladeLaunch {
                    hand_idx: i,
                    body_action: 0,
                    physical: blade.physical,
                    target,
                    target_valid: target.is_some(),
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
                if pilot.start_blade(launch) {
                    let _ = pilot.try_drain_en(gun.en_drain);
                    if !blade.infinite_ammo {
                        gun.remaining = gun.remaining.saturating_sub(1);
                    }
                    gun.start_reload();
                    if let Some(status) = status.as_deref_mut() {
                        status.en = pilot.en;
                        status.en_max = pilot.en_max;
                    }
                    sound::shot(
                        &mut commands,
                        &mut speaker.cues,
                        &mut speaker.sources,
                        gun.shoot,
                        origin,
                    );
                }
            }
            // Hand-blade extension clips (`tae/ac/weapon/armunit/own<part>.tae` anim 4):
            // the kind-109 events select `a00_010/011` (hr0150) or `a00_020/021` (hr2810) at
            // the authored f5/f105 and f0/f120. Drive them from the body blade action clock.
            if let Some(anims) = body.anims.as_mut() {
                match pilot.blade.as_ref() {
                    Some(blade) if blade.launch.hand_idx == i && blade.launch.body_action == 0 => {
                        anims.play_hand_blade(hand, blade.anim_timer * 60.0, frames);
                    }
                    _ => anims.finish_hand_blade(hand, frames),
                }
                if let Some(rig) = anims
                    .rigs
                    .iter()
                    .find(|r| r.hand == hand && !r.bay && !r.retired)
                {
                    rig.apply(&mut posed);
                }
            }
            continue;
        }
        let can = gun.kind != Kind::Skip
            && gun.remaining > 0
            && gun.cooldown <= 0.0
            && pilot.en >= gun.en_drain;
        // Ready weapons wait out the body stance. A sniper rifle does not take one.
        let stance_ready = !gun.stance
            || body.motion.is_none()
            || body.anims.as_ref().is_none_or(|a| a.sniper.allows(hand));
        // Weapon deploy / fire clip playback. For charge weapons, deploy holds while charging.
        let clip_ready = if let Some(anims) = body.anims.as_mut() {
            let (clip_ok, deploy) = match anims
                .rigs
                .iter_mut()
                .find(|r| r.hand == hand && !r.bay && !r.retired)
            {
                Some(rig) => {
                    let clip_ok = rig.playback.tick(want[i], can, frames);
                    let deploy = rig.playback.deploys();
                    rig.apply(&mut posed);
                    (clip_ok, deploy)
                }
                None => (want[i] && can, false),
            };
            hand_deploy[i] = deploy;
            if gun.fire_mode == FireMode::Charge || gun.fire_mode == FireMode::Burst {
                stance_ready
            } else {
                clip_ok && stance_ready
            }
        } else {
            stance_ready
        };
        let action = gun.step_trigger(want[i], can, clip_ready, frames);
        let charged_before = gun.charged_played;
        if let Some(cue) = gun.tick_charged_cue() {
            sound::shot_ranged(
                &mut commands,
                &mut speaker.cues,
                &mut speaker.sources,
                cue,
                origin,
                gun.se_range_type,
            );
        }
        if !charged_before && gun.charged_played && gun.fx.charged_sfx_id > 0 {
            commands.spawn((
                Sfx::new(gun.fx.charged_sfx_id),
                Transform::from_translation(origin),
            ));
        }
        if matches!(
            action,
            TriggerAction::StartCharge | TriggerAction::Fire { .. }
        ) {
            gun.charged_played = false;
        }
        let (power_scale, pellets) = match action {
            TriggerAction::None => continue,
            TriggerAction::StartCharge => {
                if gun.charge_se > 0 {
                    sound::shot(
                        &mut commands,
                        &mut speaker.cues,
                        &mut speaker.sources,
                        gun.charge_se,
                        origin,
                    );
                }
                if gun.fx.charge_sfx_id > 0 {
                    commands.spawn((
                        Sfx::new(gun.fx.charge_sfx_id),
                        Transform::from_translation(origin),
                    ));
                }
                continue;
            }
            TriggerAction::Fire {
                power_scale,
                pellets,
            } => (power_scale, pellets),
        };
        if !pilot.try_drain_en(gun.en_drain) {
            continue;
        }
        if gun.stance {
            pilot.trigger_impact_shake(220.0);
            pilot.trigger_rumble_shake(0.14, Vec2::new(0.06, 0.12), Vec2::new(0.02, 0.02));
        }
        if let Some(anims) = body.anims.as_mut() {
            anims.kick(hand, gun.sniper);
        }
        if let Some(status) = status.as_deref_mut() {
            status.en = pilot.en;
            status.en_max = pilot.en_max;
        }
        let hand_aim = fcs
            .as_deref()
            .map_or(aim, |f| f.aim_for_hand(i, origin, gun.init_speed, aim));
        gun.remaining = gun.remaining.saturating_sub(1);
        // Sequential bursts set full `reload_time` after the final round in the burst.
        if gun.burst_remaining == 0 {
            gun.start_reload();
        }
        sound::shot(
            &mut commands,
            &mut speaker.cues,
            &mut speaker.sources,
            gun.shoot,
            origin,
        );
        let column = if hand == Hand::Right {
            "armwep_r"
        } else {
            "armwep_l"
        };
        if gun.fx.muzzle > 0 {
            match points
                .iter()
                .find(|(_, p, _)| p.column == column && p.id == MUZZLE_POINT)
            {
                Some((point, _, _)) => commands.spawn((
                    Sfx::new(gun.fx.muzzle),
                    Transform::from_scale(Vec3::splat(MUZZLE_SCALE)),
                    Visibility::default(),
                    ChildOf(point),
                )),
                None => commands.spawn((
                    Sfx::new(gun.fx.muzzle),
                    Transform::from_translation(origin)
                        .looking_to(-hand_aim, Vec3::Y)
                        .with_scale(Vec3::splat(MUZZLE_SCALE)),
                )),
            };
        }
        // Ejected shell cartridge (`0x829bee70` -> `0x82892df0` -> `0x82b88a78` at scale 1.0 on
        // dummy 111 registered in `0x8288f280`; falls back to muzzle dummy 101 if absent).
        if gun.fx.cartridge > 0 {
            let port = points
                .iter()
                .find(|(_, p, _)| p.column == column && p.id == CARTRIDGE_POINT)
                .or_else(|| {
                    points
                        .iter()
                        .find(|(_, p, _)| p.column == column && p.id == MUZZLE_POINT)
                });
            match port {
                Some((point, _, _)) => commands.spawn((
                    Sfx::new(gun.fx.cartridge),
                    Transform::default(),
                    Visibility::default(),
                    ChildOf(point),
                )),
                None => commands.spawn((
                    Sfx::new(gun.fx.cartridge),
                    Transform::from_translation(origin).looking_to(-hand_aim, Vec3::Y),
                )),
            };
        }
        let pellets = pellets.max(1);
        let right_axis = hand_aim.cross(Vec3::Y).normalize_or(Vec3::X);
        let up_axis = right_axis.cross(hand_aim).normalize_or(Vec3::Y);
        for p in 0..pellets {
            let shot_aim = if pellets > 1 {
                let az = std::f32::consts::TAU * (p as f32) / (pellets as f32);
                let ring = if p == 0 && pellets >= 6 { 0.0 } else { 0.04 };
                (hand_aim + (right_axis * az.cos() + up_axis * az.sin()) * ring)
                    .normalize_or(hand_aim)
            } else {
                hand_aim
            };
            let proj = Projectile::from_gun(gun, shot_aim).with_power_scale(power_scale);
            let shot = (
                Transform::from_translation(origin).looking_to(shot_aim, Vec3::Y),
                proj,
            );
            if gun.fx.bullet > 0 {
                commands
                    .spawn((shot, Visibility::default()))
                    .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
            } else {
                let material = match gun.kind {
                    Kind::Energy => assets.energy.clone(),
                    _ => assets.rigid.clone(),
                };
                commands.spawn((Mesh3d(assets.mesh.clone()), MeshMaterial3d(material), shot));
            }
        }
    }

    // Shoulder pods: the arm `a00_001` / `a00_003` shoulder-piece clips open while the shoulder
    // trigger is held and stow on release, the same playback the Garage View Mode action test
    // drives. 360: the shoulder slot (`0xe`) branch of the part shoot handler `0x8289de30`
    // requests the arm motion (`0x82882b58`) every frame the trigger is down.
    let pods = want_shoulder && arms.shoulder.kind != Kind::Skip;
    if let Some(anims) = body.anims.as_mut() {
        for arm in &mut anims.arms {
            let i = if arm.hand == Hand::Left { 1 } else { 0 };
            if !shifting[i] {
                arm.playback.tick(pods || hand_deploy[i], false, frames);
            }
            arm.apply_animated(&mut posed, frames);
        }
    }

    // Shoulder unit firing & multi-lock missile salvo (`0x82858638`, manual.fmg R1).
    arms.shoulder.cooldown = (arms.shoulder.cooldown - frames).max(0.0);
    if let Some(cue) = arms.shoulder.tick_reload_cue(frames) {
        sound::shot_ranged(
            &mut commands,
            &mut speaker.cues,
            &mut speaker.sources,
            cue,
            ac_tf.translation + Vec3::Y * 4.5,
            arms.shoulder.se_range_type,
        );
    }
    if arms.salvo.is_empty()
        && want_shoulder
        && arms.shoulder.kind != Kind::Skip
        && arms.shoulder.remaining > 0
        && arms.shoulder.cooldown <= 0.0
        && pilot.en >= arms.shoulder.en_drain
    {
        let burst = arms.shoulder.burst_count.max(1) as usize;
        if arms.shoulder.is_missile {
            let locks = fcs
                .as_deref_mut()
                .map_or_else(Vec::new, crate::fcs::Fcs::take_missile_locks);
            if locks.is_empty() {
                for _ in 0..burst.min(arms.shoulder.remaining as usize) {
                    arms.salvo.push(None);
                }
            } else {
                for target in locks {
                    for _ in 0..burst {
                        if arms.salvo.len() >= arms.shoulder.remaining as usize {
                            break;
                        }
                        arms.salvo.push(Some(target));
                    }
                }
            }
        } else {
            for _ in 0..burst.min(arms.shoulder.remaining as usize) {
                arms.salvo.push(None);
            }
        }
        if !arms.salvo.is_empty() {
            arms.salvo_timer = 0.0;
            arms.salvo_index = 0;
            arms.shoulder.start_reload();
        }
    }
    if !arms.salvo.is_empty() {
        arms.salvo_timer = (arms.salvo_timer - frames).max(0.0);
        if arms.salvo_timer <= 0.0 {
            let target_opt = arms.salvo.remove(0);
            if arms.shoulder.remaining > 0 && pilot.try_drain_en(arms.shoulder.en_drain) {
                if let Some(status) = status.as_deref_mut() {
                    status.en = pilot.en;
                    status.en_max = pilot.en_max;
                }
                let origins: Vec<Vec3> = rigging
                    .shoulder
                    .iter()
                    .map(GlobalTransform::translation)
                    .collect();
                let origin = if origins.is_empty() {
                    ac_tf.translation + Vec3::Y * 5.0
                } else {
                    origins[(arms.salvo_index as usize) % origins.len()]
                };
                arms.shoulder.remaining = arms.shoulder.remaining.saturating_sub(1);
                sound::shot(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    arms.shoulder.shoot,
                    origin,
                );
                if arms.shoulder.fx.muzzle > 0 {
                    commands.spawn((
                        Sfx::new(arms.shoulder.fx.muzzle),
                        Transform::from_translation(origin)
                            .looking_to(-aim, Vec3::Y)
                            .with_scale(Vec3::splat(MUZZLE_SCALE)),
                    ));
                }
                let shoulder_aim = if target_opt.is_none() {
                    fcs.as_deref()
                        .and_then(|f| f.locked.as_ref())
                        .map(|l| (l.world_pos - origin).normalize_or_zero())
                        .filter(|&d| d != Vec3::ZERO)
                        .unwrap_or(aim)
                } else {
                    aim
                };
                let right = shoulder_aim.cross(Vec3::Y).normalize_or_zero();
                let side = if arms.salvo_index % 2 == 0 { 1.0 } else { -1.0 };
                let launch_dir = if arms.shoulder.kind == Kind::Missile && target_opt.is_some() {
                    (shoulder_aim + Vec3::Y * 0.35 + right * (0.28 * side)).normalize_or_zero()
                } else {
                    shoulder_aim
                };
                arms.salvo_index = arms.salvo_index.wrapping_add(1);
                let spawn_pos = origin + right * (0.6 * side) + Vec3::Y * 0.4;
                if arms.shoulder.kind == Kind::Missile {
                    let missile = Missile::from_gun(&arms.shoulder, launch_dir, target_opt);
                    let tf = Transform::from_translation(spawn_pos).looking_to(launch_dir, Vec3::Y);
                    if arms.shoulder.fx.bullet > 0 {
                        commands
                            .spawn((
                                tf,
                                missile,
                                Visibility::default(),
                                Mesh3d(assets.mesh.clone()),
                                MeshMaterial3d(assets.missile.clone()),
                            ))
                            .with_child((Sfx::new(arms.shoulder.fx.bullet), Transform::default()));
                    } else {
                        commands.spawn((
                            Mesh3d(assets.mesh.clone()),
                            MeshMaterial3d(assets.missile.clone()),
                            tf,
                            missile,
                        ));
                    }
                } else {
                    let shot = (
                        Transform::from_translation(spawn_pos).looking_to(launch_dir, Vec3::Y),
                        Projectile::from_gun(&arms.shoulder, launch_dir),
                    );
                    if arms.shoulder.fx.bullet > 0 {
                        commands
                            .spawn((shot, Visibility::default()))
                            .with_child((Sfx::new(arms.shoulder.fx.bullet), Transform::default()));
                    } else {
                        let material = match arms.shoulder.kind {
                            Kind::Energy => assets.energy.clone(),
                            _ => assets.rigid.clone(),
                        };
                        commands.spawn((
                            Mesh3d(assets.mesh.clone()),
                            MeshMaterial3d(material),
                            shot,
                        ));
                    }
                }
            }
            arms.salvo_timer = arms.shoulder.burst_interval.max(3.0);
        }
    }
    if let Some(anims) = body.anims.as_mut() {
        for (i, gun) in arms.hands.iter().enumerate() {
            let (hand, column) = if i == 0 {
                (Hand::Right, "armwep_r")
            } else {
                (Hand::Left, "armwep_l")
            };
            let muzzle = points
                .iter()
                .find(|(_, p, _)| p.column == column && p.id == MUZZLE_POINT)
                .map(|(e, _, _)| e);
            let origin = rigging
                .hardpoints
                .iter()
                .find(|(h, _)| h.hand == hand)
                .map_or(ac_tf.translation, |(_, t)| t.translation());
            let hand_aim = fcs
                .as_deref()
                .map_or(aim, |f| f.aim_for_hand(i, origin, gun.init_speed, aim));
            if shifting[i] {
                continue;
            }
            let arm = &mut anims.aim[i];
            arm.sniper = gun.sniper;
            arm.aim_data_id = gun.aim_data_id;
            arm.step(want[i] && gun.kind != Kind::Skip && !gun.stance, frames);
            arm.frame = arm
                .shoulder
                .and_then(|s| rigging.aim_frame(s, hand, muzzle, hand_aim));
        }
        anims.apply_recoil(frames, shifting, &mut posed);
    }
}

/// Applies a secondary AoE explosion blast (`ImpactBlast` from `BULLET_ARISE_ST` ->
/// `BULLET_EXPLOSION_ST` / `BULLET_STATUS_ERROR_ST`) to all living targets within `blast.radius`.
fn apply_impact_blast(
    blast: ImpactBlast,
    center: Vec3,
    direct_entity: Option<Entity>,
    commands: &mut Commands,
    speaker: &mut Speaker,
    targets: &mut Query<
        (Entity, &Target, &mut TargetHealth, &Transform),
        (Without<Projectile>, Without<PlayerHealth>),
    >,
) {
    if blast.hit_fx > 0 {
        commands.spawn((Sfx::new(blast.hit_fx), Transform::from_translation(center)));
    }
    let flare_range = if blast.flash_range > 0.0 {
        blast.flash_range
    } else {
        blast.radius
    };
    let flare_scale = (flare_range / 25.0).clamp(0.7, 2.4);
    crate::lens_flare::spawn_point_flare(
        commands,
        center,
        Vec3::new(1.0, 0.72, 0.35),
        1.1,
        flare_scale,
        if blast.flash_time > 0.0 {
            blast.flash_time
        } else {
            0.38
        },
    );
    if blast.hit_se > 0 {
        sound::cue_at(
            commands,
            &mut speaker.cues,
            &mut speaker.sources,
            &format!("w{:08}", blast.hit_se),
            center,
        );
    }
    let schedule = simw::explosion_hits(
        blast.damage_frame,
        blast.damage_hit_count,
        blast.min_effect_rate,
    );
    let scale: f32 = schedule.iter().map(|(_, scale)| *scale).sum();
    let power = blast.damage_power * scale;
    let recoil = blast.damage_recoil * scale;
    let r2 = blast.radius * blast.radius;
    for (t_ent, target, mut health, t_tf) in targets.iter_mut() {
        if health.destroyed || Some(t_ent) == direct_entity {
            continue;
        }
        let tpos = t_tf.translation + Vec3::Y * 4.0;
        if tpos.distance_squared(center) <= r2 {
            let (res, lethal) = health.apply_hit(blast.damage_type, power, recoil);
            health.record_hit_from(center);
            info!(
                "OW blast hit {} ({}) -{:.0} AP ({:.0}/{:.0}){}",
                target.name,
                target.model,
                res.damage,
                health.ap,
                health.ap_max,
                if lethal { " DESTROYED" } else { "" },
            );
        }
    }
}

/// Same secondary AoE explosion helper for missile impacts (`Without<Missile>` query filter).
fn apply_missile_impact_blast(
    blast: ImpactBlast,
    center: Vec3,
    direct_entity: Option<Entity>,
    commands: &mut Commands,
    speaker: &mut Speaker,
    targets: &mut Query<
        (Entity, &Target, &mut TargetHealth, &Transform),
        (Without<Missile>, Without<PlayerHealth>),
    >,
) {
    if blast.hit_fx > 0 {
        commands.spawn((Sfx::new(blast.hit_fx), Transform::from_translation(center)));
    }
    let flare_range = if blast.flash_range > 0.0 {
        blast.flash_range
    } else {
        blast.radius
    };
    let flare_scale = (flare_range / 25.0).clamp(0.7, 2.4);
    crate::lens_flare::spawn_point_flare(
        commands,
        center,
        Vec3::new(1.0, 0.72, 0.35),
        1.1,
        flare_scale,
        if blast.flash_time > 0.0 {
            blast.flash_time
        } else {
            0.38
        },
    );
    if blast.hit_se > 0 {
        sound::cue_at(
            commands,
            &mut speaker.cues,
            &mut speaker.sources,
            &format!("w{:08}", blast.hit_se),
            center,
        );
    }
    let schedule = simw::explosion_hits(
        blast.damage_frame,
        blast.damage_hit_count,
        blast.min_effect_rate,
    );
    let scale: f32 = schedule.iter().map(|(_, scale)| *scale).sum();
    let power = blast.damage_power * scale;
    let recoil = blast.damage_recoil * scale;
    let r2 = blast.radius * blast.radius;
    for (t_ent, target, mut health, t_tf) in targets.iter_mut() {
        if health.destroyed || Some(t_ent) == direct_entity {
            continue;
        }
        let tpos = t_tf.translation + Vec3::Y * 4.0;
        if tpos.distance_squared(center) <= r2 {
            let (res, lethal) = health.apply_hit(blast.damage_type, power, recoil);
            health.record_hit_from(center);
            info!(
                "OW missile blast hit {} ({}) -{:.0} AP ({:.0}/{:.0}){}",
                target.name,
                target.model,
                res.damage,
                health.ap,
                health.ap_max,
                if lethal { " DESTROYED" } else { "" },
            );
        }
    }
}

/// Drives an equipped Overed Weapon (`AC_ASSEMBLY_DESIGN_ST.back_r`, category 11, slot 12)
/// through its 360 state machine (`0x82885c40..0x82886948`):
/// - Hold `U` (or hold `R` / `△` with no fire button held for `ow_mode_hold_frames` = 60 ticks,
///   `manual.fmg` 20405) to arm OW and purge/stow the left-arm weapon.
/// - Hold `F` / RMB / `R2` to charge `charge_en` at `ow_en_output`; release at full charge to fire.
/// - Drains limit gauge and applies periodic overload AP self-damage (`ow_overload_dmg`,
///   `ow_dmgtime_min..max`) while armed; auto-purges OW meshes and enters `lockout_secs` EN/FCS
///   lockout when limit hits zero (`0x828861d0`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[derive(bevy::ecs::system::SystemParam)]
pub struct OwInput<'w, 's> {
    keys: Res<'w, ButtonInput<KeyCode>>,
    mouse: Res<'w, ButtonInput<MouseButton>>,
    held: Res<'w, Held>,
    pads: Query<'w, 's, &'static Gamepad>,
}

#[derive(bevy::ecs::system::SystemParam)]
pub struct OwAnimCtx<'w> {
    garage: Res<'w, crate::Garage>,
    motion: Option<ResMut<'w, Motion>>,
    ow_attach: Option<ResMut<'w, OwArmAttach>>,
    loadout: Option<Res<'w, crate::bay::Loadout>>,
}

pub fn step_overed_weapon(
    time: Res<Time>,
    input: OwInput,
    piloting: Res<Piloting>,
    assets: Res<Tracers>,
    mut speaker: Speaker,
    mut commands: Commands,
    mut anim: OwAnimCtx,
    mut acs: Query<(
        &mut Pilot,
        &mut Armament,
        &Transform,
        Option<&mut PlayerHealth>,
        Option<&mut Status>,
        Option<&crate::fcs::Fcs>,
    )>,
    ow_hp: Query<&GlobalTransform, With<OwHardpoint>>,
    mut ow_meshes: Query<&mut Visibility, (With<OwMesh>, Without<crate::bay::WeaponMesh>)>,
    mut wep_meshes: Query<(&crate::bay::WeaponMesh, &mut Visibility), Without<OwMesh>>,
    points: Query<(&EffectPoint, &GlobalTransform)>,
) {
    let keys = &input.keys;
    let mouse = &input.mouse;
    let held = &input.held;
    let pads = &input.pads;
    let garage = &anim.garage;
    let motion = &mut anim.motion;
    let ow_attach = &mut anim.ow_attach;
    let loadout = &anim.loadout;
    if !piloting.0 {
        return;
    }
    let dt = time.delta_secs();
    let Ok((mut pilot, mut arms, ac_tf, mut player_health, mut status, fcs)) = acs.single_mut()
    else {
        return;
    };
    if player_health.as_ref().is_some_and(|h| h.destroyed) {
        pilot.ow_active = false;
        pilot.ow_lockout = false;
        return;
    }
    let Some(mut ow) = arms.overed else {
        pilot.ow_active = false;
        pilot.ow_lockout = false;
        if let Some(s) = status.as_deref_mut() {
            s.ow_phase = OwPhase::Disarmed;
            s.ow_charge = 0.0;
            s.ow_limit = 0.0;
        }
        return;
    };

    let down = |k: KeyCode| keys.pressed(k) || held.0.contains(&k);
    let mut fire_held = down(KeyCode::KeyF) || mouse.pressed(MouseButton::Right);
    let mut left_fire = down(KeyCode::KeyC) || mouse.pressed(MouseButton::Left);
    let mut tri_held = down(KeyCode::KeyR);
    for pad in pads {
        fire_held |= pad.pressed(GamepadButton::RightTrigger2);
        left_fire |= pad.pressed(GamepadButton::LeftTrigger2);
        tri_held |= pad.pressed(GamepadButton::North);
    }
    // `manual.fmg` 20405: hold `△` (or dedicated `U` key) without pressing fire buttons to arm OW.
    let activate_held =
        !pilot.scan_mode && (down(KeyCode::KeyU) || (tri_held && !fire_held && !left_fire));
    let trigger_for_ow = !pilot.scan_mode && fire_held;

    let res = ow.step(dt, activate_held, trigger_for_ow);

    pilot.ow_active = ow.is_active();
    pilot.ow_lockout = ow.phase == OwPhase::Lockout;

    // Switch body animation bank (`motion_ow_equip`, 360 `0x8284e9d8`) and dynamically re-attach
    // OW root `"60"` onto arm dummy `60` (`acattachinfo` record 1) while OW is active.
    if let Some(m) = motion.as_deref_mut() {
        m.set_ow_bank(ow.is_active());
    }
    if let Some(att) = ow_attach.as_deref_mut() {
        if att.set_deployed(&mut commands, ow.is_active()) {
            info!(
                "OW root 60 {} arm dummy 60",
                if ow.is_active() {
                    "re-attached to"
                } else {
                    "stowed from"
                }
            );
        }
    }
    if matches!(ow.phase, OwPhase::Charging | OwPhase::Charged) {
        if let Some(m) = motion.as_deref_mut() {
            if m.upper.as_ref().map(|u| u.anim_id) != Some(209) && m.has_ow_clip(209) {
                let _ = m.play_upper(&garage.disc, 209, true, 1.0, [0.15; 8], 8);
            }
        }
    }

    if res.overload_damage > 0.0 {
        if let Some(health) = player_health.as_deref_mut() {
            let (hit, _) = health.apply_hit(DamageType::Unmitigated, res.overload_damage, 0.0);
            if let Some(s) = status.as_deref_mut() {
                s.ap = health.ap_u32();
            }
            info!(
                "OW overload self-damage -{:.0} AP ({:.0}/{:.0})",
                hit.damage, health.ap, health.ap_max
            );
        }
    }

    if let Some(event) = res.event {
        match event {
            OwEvent::Armed => {
                // Purge/stow left-arm weapon so the left arm can interface with the Overed Weapon.
                arms.hands[1] = silent();
                if let Some(l) = loadout.as_deref() {
                    if let Some(left_root) = l.slots[1].as_ref().and_then(|m| m.weapon) {
                        for (wm, mut vis) in &mut wep_meshes {
                            if wm.root == left_root {
                                *vis = Visibility::Hidden;
                            }
                        }
                    }
                }
                sound::cue_at(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    "b00000000",
                    ac_tf.translation,
                );
                if let Some(m) = motion.as_deref_mut() {
                    if m.has_ow_clip(200) {
                        let _ = m.play_upper(&garage.disc, 200, false, 1.0, [0.15; 8], 9);
                    }
                }
                info!(
                    "OW {} (type {}) ARMED: limit {:.0}, charge_en {:.0}, ow_en_out {:.0}/s",
                    ow.spec.part_id,
                    ow.spec.ow_type,
                    ow.spec.limit_capacity,
                    ow.spec.charge_en,
                    ow.spec.ow_en_output
                );
            }
            OwEvent::ChargeComplete => {
                sound::cue_at(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    "c00000024",
                    ac_tf.translation,
                );
                if ow.spec.gun.charged > 0 {
                    sound::shot_ranged(
                        &mut commands,
                        &mut speaker.cues,
                        &mut speaker.sources,
                        ow.spec.gun.charged,
                        ac_tf.translation,
                        ow.spec.gun.se_range_type,
                    );
                }
                if ow.spec.gun.fx.charged_sfx_id > 0 {
                    commands.spawn((
                        Sfx::new(ow.spec.gun.fx.charged_sfx_id),
                        Transform::from_translation(ac_tf.translation),
                    ));
                }
                info!(
                    "OW {} CHARGE COMPLETE — release trigger to unleash!",
                    ow.spec.part_id
                );
            }
            OwEvent::Fired => {
                pilot.trigger_impact_shake(250.0);
                pilot.trigger_rumble_shake(0.35, Vec2::new(0.20, 0.30), Vec2::new(0.025, 0.025));
                let aim = pilot.aim_direction();
                let ow_muzzle = points
                    .iter()
                    .find(|(p, _)| p.column == "back_r" && (101..=112).contains(&p.id))
                    .map(|(_, gt)| gt.translation())
                    .or_else(|| ow_hp.iter().next().map(GlobalTransform::translation))
                    .unwrap_or(ac_tf.translation + Vec3::Y * 5.0);
                let gun = &ow.spec.gun;
                if gun.shoot > 0 {
                    sound::shot(
                        &mut commands,
                        &mut speaker.cues,
                        &mut speaker.sources,
                        gun.shoot,
                        ow_muzzle,
                    );
                }
                if let Some(m) = motion.as_deref_mut() {
                    if m.has_ow_clip(202) {
                        let _ = m.play_upper(&garage.disc, 202, false, 1.0, [0.1; 8], 10);
                    }
                }
                if gun.fx.muzzle > 0 {
                    commands.spawn((
                        Sfx::new(gun.fx.muzzle),
                        Transform::from_translation(ow_muzzle)
                            .looking_to(-aim, Vec3::Y)
                            .with_scale(Vec3::splat(MUZZLE_SCALE)),
                    ));
                }
                crate::lens_flare::spawn_point_flare(
                    &mut commands,
                    ow_muzzle,
                    Vec3::new(1.0, 0.85, 0.55),
                    1.4,
                    2.2,
                    0.55,
                );
                let locked = fcs.and_then(|f| f.locked.as_ref());
                let fire_aim = locked
                    .map(|l| (l.world_pos - ow_muzzle).normalize_or_zero())
                    .filter(|&d| d != Vec3::ZERO)
                    .unwrap_or(aim);

                if ow.spec.is_melee() {
                    // Grind Blade (1), Mass Blade (3), Mega Blade (60): OW dash lunge + giant melee sweep.
                    pilot.start_ow_dash(fire_aim);
                    if let Some(blade) = gun.blade {
                        let launch = BladeLaunch {
                            hand_idx: 0,
                            body_action: 0,
                            physical: blade.physical,
                            target: locked.map(|l| (l.entity.to_bits(), l.world_pos)),
                            target_valid: locked.is_some(),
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
                        pilot.start_blade(launch);
                    }
                } else if ow.spec.ow_type == 10 || gun.kind == Kind::Missile {
                    // Giga Missile (1010, bullet 59010 + 100 m mega-blast 101010 -> 70010).
                    let target_ent = locked.map(|l| l.entity);
                    let launch_dir = (fire_aim + Vec3::Y * 0.25).normalize_or(fire_aim);
                    let missile =
                        Missile::from_gun(gun, launch_dir, target_ent).with_blast(ow.spec.blast);
                    let tf = Transform::from_translation(ow_muzzle).looking_to(launch_dir, Vec3::Y);
                    if gun.fx.bullet > 0 {
                        commands
                            .spawn((
                                tf,
                                missile,
                                Visibility::default(),
                                Mesh3d(assets.mesh.clone()),
                                MeshMaterial3d(assets.missile.clone()),
                            ))
                            .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
                    } else {
                        commands.spawn((
                            Mesh3d(assets.mesh.clone()),
                            MeshMaterial3d(assets.missile.clone()),
                            tf,
                            missile,
                        ));
                    }
                } else if ow.spec.ow_type == 8 {
                    // Multiple Pulse (810, 扇キャノン): 7-beam fan volley with TE sphere blast (99815 -> 69810).
                    let right = fire_aim.cross(Vec3::Y).normalize_or(Vec3::X);
                    for k in -3..=3_i32 {
                        let yaw_off = (k as f32) * 5.0_f32.to_radians();
                        let dir = (fire_aim * yaw_off.cos() + right * yaw_off.sin())
                            .normalize_or(fire_aim);
                        let proj = Projectile::from_gun(gun, dir).with_blast(ow.spec.blast);
                        let tf = Transform::from_translation(ow_muzzle).looking_to(dir, Vec3::Y);
                        if gun.fx.bullet > 0 {
                            commands
                                .spawn((tf, proj, Visibility::default()))
                                .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
                        } else {
                            commands.spawn((
                                Mesh3d(assets.mesh.clone()),
                                MeshMaterial3d(assets.energy.clone()),
                                tf,
                                proj,
                            ));
                        }
                    }
                } else {
                    // Huge Cannon (610, bullet 10050, 1800 m/s + 50 m nuclear blast 99615).
                    let proj = Projectile::from_gun(gun, fire_aim).with_blast(ow.spec.blast);
                    let tf = Transform::from_translation(ow_muzzle).looking_to(fire_aim, Vec3::Y);
                    if gun.fx.bullet > 0 {
                        commands
                            .spawn((tf, proj, Visibility::default()))
                            .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
                    } else {
                        commands.spawn((
                            Mesh3d(assets.mesh.clone()),
                            MeshMaterial3d(assets.rigid.clone()),
                            tf,
                            proj,
                        ));
                    }
                }
                info!(
                    "OW {} (type {}) FIRED (power {:.0}, recoil {:.0})",
                    ow.spec.part_id, ow.spec.ow_type, gun.damage_power, gun.damage_recoil
                );
            }
            OwEvent::Purged => {
                // Auto-purge OW meshes (`0x828865f8` case 2 -> 3) and enter post-OW EN/FCS lockout.
                for mut vis in &mut ow_meshes {
                    *vis = Visibility::Hidden;
                }
                pilot.en = 0.0;
                if let Some(m) = motion.as_deref_mut() {
                    if m.has_ow_clip(205) {
                        let _ = m.play_upper(&garage.disc, 205, false, 1.0, [0.15; 8], 10);
                    }
                }
                sound::cue_at(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    "c00000024",
                    ac_tf.translation,
                );
                info!(
                    "OW {} AUTO-PURGED — entering {:.0}s EN/FCS lockout",
                    ow.spec.part_id, ow.spec.lockout_secs
                );
            }
            OwEvent::LockoutEnded => {
                info!(
                    "OW {} lockout ended — EN/FCS systems restored",
                    ow.spec.part_id
                );
            }
        }
    }

    if let Some(s) = status.as_deref_mut() {
        s.en = pilot.en;
        s.en_max = pilot.en_max;
        s.ow_phase = ow.phase;
        s.ow_charge = ow.charge_fraction();
        s.ow_limit = ow.limit_fraction();
    }
    arms.overed = Some(ow);
}

/// Steps in-flight projectiles against target hit spheres (for `Owner::Player`), the player AC's
/// hit spheres (for `Owner::Enemy`), and map ground collision, applying the 360 damage formula
/// (`0x827d0b50`) and spawning hit VFX/SFX.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn step_projectiles(
    time: Res<Time>,
    piloting: Res<Piloting>,
    collision: Res<Collision>,
    mut speaker: Speaker,
    mut commands: Commands,
    mut targets: Query<
        (Entity, &Target, &mut TargetHealth, &Transform),
        (Without<Projectile>, Without<PlayerHealth>),
    >,
    mut player: Query<
        (&mut PlayerHealth, Option<&mut Status>, &Transform),
        (Without<Projectile>, Without<Target>),
    >,
    mut props: Query<&mut crate::map::DestructibleProp>,
    mut shots: Query<(Entity, &mut Projectile, &mut Transform)>,
) {
    if !piloting.0 {
        return;
    }
    let dt = time.delta_secs();
    for (e, mut shot, mut transform) in &mut shots {
        let Some(delta) = shot.step(dt) else {
            commands.entity(e).despawn();
            continue;
        };
        let prev = transform.translation;
        let next = prev + delta;

        let terrain = collision.raycast_with_surface(prev, next, RayFilter::Bullet);

        match shot.owner {
            Owner::Player => {
                // Test against all living target hit spheres, keeping the earliest intersection.
                let mut best_target: Option<(f32, Vec3, Vec3, Entity)> = None;
                for (t_entity, _, health, t_tf) in &targets {
                    if health.destroyed {
                        continue;
                    }
                    for sphere in &health.spheres {
                        let center = t_tf.translation + Vec3::Y * sphere.offset_y;
                        if let Some((t, pos, normal)) =
                            damage::segment_hits_sphere(prev, next, center, sphere.radius)
                        {
                            if best_target.is_none_or(|(best_t, _, _, _)| t < best_t) {
                                best_target = Some((t, pos, normal, t_entity));
                            }
                        }
                    }
                }
                if let Some((t_hit, pos, normal, t_entity)) = best_target {
                    if terrain.is_none_or(|(t_g, _, _, _, _)| t_hit <= t_g) {
                        if let Ok((_, target, mut health, _)) = targets.get_mut(t_entity) {
                            let (power, recoil) = shot.effective_damage();
                            let (res, lethal) = health.apply_hit(shot.damage_type, power, recoil);
                            health.record_hit_from(prev);
                            let material = target_hit_material(res.effective);
                            let ffx = target_hit_fx(shot.map_hit, material, shot.hit);
                            if ffx > 0 {
                                let rot = Quat::from_rotation_arc(Vec3::Z, normal);
                                commands.spawn((
                                    Sfx::new(ffx),
                                    Transform::from_translation(pos).with_rotation(rot),
                                ));
                            }
                            let se = target_hit_se(shot.hit_se, material, res.effective);
                            if se > 0 {
                                sound::cue_at(
                                    &mut commands,
                                    &mut speaker.cues,
                                    &mut speaker.sources,
                                    &format!("w{se:08}"),
                                    pos,
                                );
                            }
                            info!(
                                "hit {} ({}) [{}] -{:.0} AP ({:.0}/{:.0}){}{}",
                                target.name,
                                target.model,
                                if res.effective {
                                    "EFFECTIVE"
                                } else {
                                    "RICOCHET"
                                },
                                res.damage,
                                health.ap,
                                health.ap_max,
                                if health.is_staggered() {
                                    " STAGGER"
                                } else {
                                    ""
                                },
                                if lethal { " DESTROYED" } else { "" },
                            );
                        }
                        if let Some(blast) = shot.blast {
                            apply_impact_blast(
                                blast,
                                pos,
                                Some(t_entity),
                                &mut commands,
                                &mut speaker,
                                &mut targets,
                            );
                        }
                        commands.entity(e).despawn();
                        continue;
                    }
                }
            }
            Owner::Enemy => {
                // Sweep enemy projectile against the player AC's `ac_hit_spheres()` (`0x82863b60`).
                if let Ok((mut health, mut status, p_tf)) = player.single_mut() {
                    if !health.destroyed {
                        let mut best: Option<(f32, Vec3, Vec3)> = None;
                        for sphere in &health.spheres {
                            let center = p_tf.translation + Vec3::Y * sphere.offset_y;
                            if let Some((t, pos, normal)) =
                                damage::segment_hits_sphere(prev, next, center, sphere.radius)
                            {
                                if best.is_none_or(|(best_t, _, _)| t < best_t) {
                                    best = Some((t, pos, normal));
                                }
                            }
                        }
                        if let Some((t_hit, pos, normal)) = best {
                            if terrain.is_none_or(|(t_g, _, _, _, _)| t_hit <= t_g) {
                                let (power, recoil) = shot.effective_damage();
                                let (res, lethal) =
                                    health.apply_hit(shot.damage_type, power, recoil);
                                if let Some(s) = status.as_deref_mut() {
                                    s.ap = health.ap_u32();
                                }
                                let material = target_hit_material(res.effective);
                                let ffx = target_hit_fx(shot.map_hit, material, shot.hit);
                                if ffx > 0 {
                                    let rot = Quat::from_rotation_arc(Vec3::Z, normal);
                                    commands.spawn((
                                        Sfx::new(ffx),
                                        Transform::from_translation(pos).with_rotation(rot),
                                    ));
                                }
                                let se = target_hit_se(shot.hit_se, material, res.effective);
                                if se > 0 {
                                    sound::cue_at(
                                        &mut commands,
                                        &mut speaker.cues,
                                        &mut speaker.sources,
                                        &format!("w{se:08}"),
                                        pos,
                                    );
                                }
                                info!(
                                    "player hit [{}] -{:.0} AP ({:.0}/{:.0}){}{}",
                                    if res.effective {
                                        "EFFECTIVE"
                                    } else {
                                        "RICOCHET"
                                    },
                                    res.damage,
                                    health.ap,
                                    health.ap_max,
                                    if health.is_staggered() {
                                        " STAGGER"
                                    } else {
                                        ""
                                    },
                                    if lethal { " DESTROYED" } else { "" },
                                );
                                commands.entity(e).despawn();
                                continue;
                            }
                        }
                    }
                }
            }
        }

        if let Some((_, at, normal, prop_id, surface)) = terrain {
            if let Some(pid) = prop_id {
                let (power, _) = shot.effective_damage();
                for mut prop in &mut props {
                    if prop.prop_id.0 == pid {
                        prop.apply_damage(power.max(1.0));
                        break;
                    }
                }
            }
            let ffx = map_hit_fx(shot.map_hit, surface, shot.hit);
            if ffx > 0 {
                commands.spawn((
                    Sfx::new(ffx),
                    Transform::from_translation(at)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Z, normal)),
                ));
            }
            let se = map_hit_se(shot.hit_se, surface);
            if se > 0 {
                sound::cue_at(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    &format!("w{:08}", se),
                    at,
                );
            }
            if shot.owner == Owner::Player {
                if let Some(blast) = shot.blast {
                    apply_impact_blast(blast, at, None, &mut commands, &mut speaker, &mut targets);
                    for mut prop in &mut props {
                        if !prop.broken && prop.center.distance(at) <= blast.radius + prop.radius {
                            prop.apply_damage(blast.damage_power.max(1.0));
                        }
                    }
                }
            }
            commands.entity(e).despawn();
            continue;
        }

        transform.translation = next;
        if delta.length_squared() > 0.0 {
            transform.look_to(delta.normalize(), Vec3::Y);
        }
    }
}

/// Steps in-flight homing missiles (`BulletMissile`, `0x828ec898` -> `0x828eaf88`) toward their
/// locked targets, spawns booster-ignition trail VFX, and resolves hits against target spheres
/// (or player AC spheres for `Owner::Enemy`) and map terrain.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn step_missiles(
    time: Res<Time>,
    piloting: Res<Piloting>,
    collision: Res<Collision>,
    assets: Res<Tracers>,
    mut speaker: Speaker,
    mut commands: Commands,
    mut targets: Query<
        (Entity, &Target, &mut TargetHealth, &Transform),
        (Without<Missile>, Without<PlayerHealth>),
    >,
    mut player: Query<
        (Entity, &mut PlayerHealth, Option<&mut Status>, &Transform),
        (Without<Missile>, Without<Target>),
    >,
    mut props: Query<&mut crate::map::DestructibleProp>,
    mut missiles: Query<(Entity, &mut Missile, &mut Transform)>,
) {
    if !piloting.0 {
        return;
    }
    let dt = time.delta_secs();
    for (e, mut missile, mut transform) in &mut missiles {
        let target_pos = match missile.owner {
            Owner::Player => missile.target.and_then(|t_ent| {
                targets
                    .get(t_ent)
                    .ok()
                    .filter(|(_, _, h, _)| !h.destroyed)
                    .map(|(_, _, h, tf)| tf.translation + Vec3::Y * h.center_offset_y())
            }),
            Owner::Enemy => player
                .single()
                .ok()
                .filter(|(_, h, _, _)| !h.destroyed)
                .map(|(_, _, _, tf)| tf.translation + Vec3::Y * 4.5),
        };
        let prev = transform.translation;
        let Some((delta, just_ignited)) = missile.step(prev, target_pos, dt) else {
            commands.entity(e).despawn();
            continue;
        };
        if just_ignited && missile.after_accel_fx > 0 {
            commands
                .entity(e)
                .with_child((Sfx::new(missile.after_accel_fx), Transform::default()));
        }
        if just_ignited && missile.after_accel_follow > 0 {
            sound::shot_ranged(
                &mut commands,
                &mut speaker.cues,
                &mut speaker.sources,
                missile.after_accel_follow,
                prev,
                missile.se_range_type,
            );
        }
        let next = prev + delta;

        // Sub-munition split detonation (`close_act_id == 8` / `shoot_bullet_id` ->
        // `BULLET_BULLETARISE_BIN`, `0x828eaac0` -> `0x828e9f48` -> `0x828de0c8` -> `0x828ddca8`).
        if let Some(split) = missile.should_split(next, target_pos) {
            let burst = missile.build_split_burst(next, target_pos, split);
            if burst.split_fx > 0 {
                commands.spawn((Sfx::new(burst.split_fx), Transform::from_translation(next)));
            }
            if burst.split_se > 0 {
                sound::cue_at(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    &format!("w{:08}", burst.split_se),
                    next,
                );
            }
            for (spawn_pos, child) in burst.children {
                match child {
                    SplitChild::Missile(cm) => {
                        let dir = cm.velocity.normalize_or(Vec3::NEG_Z);
                        let tf = Transform::from_translation(spawn_pos).looking_to(dir, Vec3::Y);
                        let mat = match cm.owner {
                            Owner::Player => assets.missile.clone(),
                            Owner::Enemy => assets.enemy_missile.clone(),
                        };
                        if cm.bullet_fx > 0 {
                            commands
                                .spawn((
                                    tf,
                                    cm,
                                    Visibility::default(),
                                    Mesh3d(assets.mesh.clone()),
                                    MeshMaterial3d(mat),
                                ))
                                .with_child((Sfx::new(cm.bullet_fx), Transform::default()));
                        } else {
                            commands.spawn((
                                Mesh3d(assets.mesh.clone()),
                                MeshMaterial3d(mat),
                                tf,
                                cm,
                            ));
                        }
                    }
                    SplitChild::Projectile {
                        projectile,
                        kind,
                        bullet_fx,
                    } => {
                        let dir = projectile.velocity.normalize_or(Vec3::NEG_Z);
                        let tf = Transform::from_translation(spawn_pos).looking_to(dir, Vec3::Y);
                        let mat = match (projectile.owner, kind) {
                            (Owner::Player, Kind::Energy) => assets.energy.clone(),
                            (Owner::Player, _) => assets.rigid.clone(),
                            (Owner::Enemy, Kind::Energy) => assets.enemy_energy.clone(),
                            (Owner::Enemy, _) => assets.enemy_rigid.clone(),
                        };
                        if bullet_fx > 0 {
                            commands
                                .spawn((
                                    tf,
                                    projectile,
                                    Visibility::default(),
                                    Mesh3d(assets.mesh.clone()),
                                    MeshMaterial3d(mat),
                                ))
                                .with_child((Sfx::new(bullet_fx), Transform::default()));
                        } else {
                            commands.spawn((
                                Mesh3d(assets.mesh.clone()),
                                MeshMaterial3d(mat),
                                tf,
                                projectile,
                            ));
                        }
                    }
                }
            }
            commands.entity(e).despawn();
            continue;
        }

        let extra_r = missile
            .flight
            .proximity_fuse_range
            .max(missile.flight.hit_radius.min(2.0));

        let terrain = collision.raycast_with_surface(prev, next, RayFilter::Bullet);

        match missile.owner {
            Owner::Player => {
                let mut best_target: Option<(f32, Vec3, Vec3, Entity)> = None;
                for (t_entity, _, health, t_tf) in &targets {
                    if health.destroyed {
                        continue;
                    }
                    for sphere in &health.spheres {
                        let center = t_tf.translation + Vec3::Y * sphere.offset_y;
                        if let Some((t, pos, normal)) =
                            damage::segment_hits_sphere(prev, next, center, sphere.radius + extra_r)
                        {
                            if best_target.is_none_or(|(best_t, _, _, _)| t < best_t) {
                                best_target = Some((t, pos, normal, t_entity));
                            }
                        }
                    }
                }
                if let Some((t_hit, pos, normal, t_entity)) = best_target {
                    if terrain.is_none_or(|(t_g, _, _, _, _)| t_hit <= t_g) {
                        if let Ok((_, target, mut health, _)) = targets.get_mut(t_entity) {
                            let (power, recoil) = missile.effective_damage();
                            let (res, lethal) =
                                health.apply_hit(missile.damage_type, power, recoil);
                            health.record_hit_from(prev);
                            let material = target_hit_material(res.effective);
                            let fallback = if missile.hit > 0 {
                                missile.hit
                            } else {
                                missile.delete_fx
                            };
                            let ffx = target_hit_fx(missile.map_hit, material, fallback);
                            if ffx > 0 {
                                let rot = Quat::from_rotation_arc(Vec3::Z, normal);
                                commands.spawn((
                                    Sfx::new(ffx),
                                    Transform::from_translation(pos).with_rotation(rot),
                                ));
                            }
                            let se = target_hit_se(missile.hit_se, material, res.effective);
                            if se > 0 {
                                sound::cue_at(
                                    &mut commands,
                                    &mut speaker.cues,
                                    &mut speaker.sources,
                                    &format!("w{se:08}"),
                                    pos,
                                );
                            }
                            info!(
                                "missile hit {} ({}) [{}] -{:.0} AP ({:.0}/{:.0}){}{}",
                                target.name,
                                target.model,
                                if res.effective {
                                    "EFFECTIVE"
                                } else {
                                    "RICOCHET"
                                },
                                res.damage,
                                health.ap,
                                health.ap_max,
                                if health.is_staggered() {
                                    " STAGGER"
                                } else {
                                    ""
                                },
                                if lethal { " DESTROYED" } else { "" },
                            );
                        }
                        if let Some(blast) = missile.blast {
                            apply_missile_impact_blast(
                                blast,
                                pos,
                                Some(t_entity),
                                &mut commands,
                                &mut speaker,
                                &mut targets,
                            );
                        }
                        commands.entity(e).despawn();
                        continue;
                    }
                }
            }
            Owner::Enemy => {
                if let Ok((_, mut health, mut status, p_tf)) = player.single_mut() {
                    if !health.destroyed {
                        let mut best: Option<(f32, Vec3, Vec3)> = None;
                        for sphere in &health.spheres {
                            let center = p_tf.translation + Vec3::Y * sphere.offset_y;
                            if let Some((t, pos, normal)) = damage::segment_hits_sphere(
                                prev,
                                next,
                                center,
                                sphere.radius + extra_r,
                            ) {
                                if best.is_none_or(|(best_t, _, _)| t < best_t) {
                                    best = Some((t, pos, normal));
                                }
                            }
                        }
                        if let Some((t_hit, pos, normal)) = best {
                            if terrain.is_none_or(|(t_g, _, _, _, _)| t_hit <= t_g) {
                                let (power, recoil) = missile.effective_damage();
                                let (res, lethal) =
                                    health.apply_hit(missile.damage_type, power, recoil);
                                if let Some(s) = status.as_deref_mut() {
                                    s.ap = health.ap_u32();
                                }
                                let material = target_hit_material(res.effective);
                                let fallback = if missile.hit > 0 {
                                    missile.hit
                                } else {
                                    missile.delete_fx
                                };
                                let ffx = target_hit_fx(missile.map_hit, material, fallback);
                                if ffx > 0 {
                                    let rot = Quat::from_rotation_arc(Vec3::Z, normal);
                                    commands.spawn((
                                        Sfx::new(ffx),
                                        Transform::from_translation(pos).with_rotation(rot),
                                    ));
                                }
                                let se = target_hit_se(missile.hit_se, material, res.effective);
                                if se > 0 {
                                    sound::cue_at(
                                        &mut commands,
                                        &mut speaker.cues,
                                        &mut speaker.sources,
                                        &format!("w{se:08}"),
                                        pos,
                                    );
                                }
                                info!(
                                    "player missile hit [{}] -{:.0} AP ({:.0}/{:.0}){}{}",
                                    if res.effective {
                                        "EFFECTIVE"
                                    } else {
                                        "RICOCHET"
                                    },
                                    res.damage,
                                    health.ap,
                                    health.ap_max,
                                    if health.is_staggered() {
                                        " STAGGER"
                                    } else {
                                        ""
                                    },
                                    if lethal { " DESTROYED" } else { "" },
                                );
                                commands.entity(e).despawn();
                                continue;
                            }
                        }
                    }
                }
            }
        }

        if let Some((_, at, normal, prop_id, surface)) = terrain {
            if let Some(pid) = prop_id {
                let (power, _) = missile.effective_damage();
                for mut prop in &mut props {
                    if prop.prop_id.0 == pid {
                        prop.apply_damage(power.max(1.0));
                        break;
                    }
                }
            }
            let fallback = if missile.hit > 0 {
                missile.hit
            } else {
                missile.delete_fx
            };
            let ffx = map_hit_fx(missile.map_hit, surface, fallback);
            if ffx > 0 {
                commands.spawn((
                    Sfx::new(ffx),
                    Transform::from_translation(at)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Z, normal)),
                ));
            }
            let se = map_hit_se(missile.hit_se, surface);
            if se > 0 {
                sound::cue_at(
                    &mut commands,
                    &mut speaker.cues,
                    &mut speaker.sources,
                    &format!("w{:08}", se),
                    at,
                );
            }
            if missile.owner == Owner::Player {
                if let Some(blast) = missile.blast {
                    apply_missile_impact_blast(
                        blast,
                        at,
                        None,
                        &mut commands,
                        &mut speaker,
                        &mut targets,
                    );
                    for mut prop in &mut props {
                        if !prop.broken && prop.center.distance(at) <= blast.radius + prop.radius {
                            prop.apply_damage(blast.damage_power.max(1.0));
                        }
                    }
                }
            }
            commands.entity(e).despawn();
            continue;
        }

        transform.translation = next;
        if delta.length_squared() > 0.0 {
            transform.look_to(delta.normalize(), Vec3::Y);
        }
    }
}

/// Builds the child-gun used by one glue payload / salvo round. The child resolves its own
/// `bullet/*.bin` row; `glue` is cleared so this path never re-enters the attached controller
/// (a self-referential test row such as 4150000 stops at `GlueProjectile::depth == 1`).
fn glue_child_gun(id: u32, owner: Owner, speed: f32) -> Option<Gun> {
    let (kind, flight, missile_flight, init_speed) = match owner {
        Owner::Player => flight(id, speed),
        Owner::Enemy => enemy_flight(id, speed),
    };
    if kind == Kind::Skip {
        return None;
    }
    let mut gun = silent();
    gun.kind = kind;
    gun.flight = flight;
    gun.missile_flight = missile_flight;
    gun.init_speed = init_speed.max(speed).max(1.0);
    gun.glue = None;
    Some(gun)
}

fn spawn_glue_round(
    commands: &mut Commands,
    parent: &GlueProjectile,
    bullet_id: u32,
    dir: Vec3,
    speed: f32,
) {
    if bullet_id == 0 {
        return;
    }
    let dir = dir.normalize_or_zero();
    if dir == Vec3::ZERO {
        return;
    }
    let at = parent.sim.position + dir * 0.5;
    let tf = Transform::from_translation(at).looking_to(dir, Vec3::Y);
    if let Some(spec) = simw::glue_spec_from_bullet(bullet_id) {
        if parent.depth == 0 {
            let sim = simw::Glue::new(spec, at, dir, speed.max(1.0));
            commands.spawn((
                tf,
                GlueProjectile {
                    owner: parent.owner,
                    sim,
                    damage_type: parent.damage_type,
                    damage_power: parent.damage_power,
                    damage_recoil: parent.damage_recoil,
                    hit: parent.hit,
                    map_hit: parent.map_hit,
                    hit_se: parent.hit_se,
                    depth: 1,
                },
            ));
            return;
        }
    }
    let Some(mut gun) = glue_child_gun(bullet_id, parent.owner, speed) else {
        return;
    };
    gun.damage_type = parent.damage_type;
    gun.damage_power = parent.damage_power;
    gun.damage_recoil = parent.damage_recoil;
    gun.hit_se = parent.hit_se;
    gun.fx.hit = parent.hit;
    gun.fx.hit_row = parent.map_hit;
    gun.shoot = 0;
    if gun.kind == Kind::Missile {
        let missile = Missile::from_gun_owned(&gun, dir, None, parent.owner);
        commands.spawn((tf, missile));
    } else {
        let shot = Projectile::from_gun_owned(&gun, dir, parent.owner);
        commands.spawn((tf, shot));
    }
}

/// Steps `bullet/bulletglue.bin` controllers (`0x828e8848`):
/// state 3 flight (`0x828e8218`), attach on impact, state-0 fuse/payload (`0x828e8038`), and
/// state-1 search/burst (`0x828e8758` / `0x828de278`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn step_glue(
    time: Res<Time>,
    piloting: Res<Piloting>,
    collision: Res<Collision>,
    mut commands: Commands,
    player: Query<&Transform, (With<PlayerHealth>, Without<GlueProjectile>)>,
    targets: Query<&Transform, (With<Target>, Without<GlueProjectile>)>,
    mut glues: Query<
        (Entity, &mut GlueProjectile, &mut Transform),
        (Without<PlayerHealth>, Without<Target>),
    >,
) {
    if !piloting.0 {
        return;
    }
    let dt = time.delta_secs();
    let player_points: Vec<Vec3> = player
        .iter()
        .map(|t| t.translation + Vec3::Y * 2.0)
        .collect();
    let target_points: Vec<Vec3> = targets.iter().map(|t| t.translation).collect();
    for (e, mut glue, mut transform) in &mut glues {
        let points: &[Vec3] = match glue.owner {
            Owner::Enemy => &player_points,
            Owner::Player => &target_points,
        };
        if glue.sim.phase == simw::GluePhase::Flying {
            let prev = transform.translation;
            let Some(delta) = glue.sim.step_flight(dt) else {
                commands.entity(e).despawn();
                continue;
            };
            let next = prev + delta;
            let terrain = collision.raycast_with_surface(prev, next, RayFilter::Bullet);
            let mut best: Option<(f32, Vec3, Vec3)> = None;
            for pos in points {
                if let Some((t, hit, normal)) = damage::segment_hits_sphere(prev, next, *pos, 2.0) {
                    if best.map_or(true, |(best_t, _, _)| t < best_t) {
                        best = Some((t, hit, normal));
                    }
                }
            }
            let hit = best.or_else(|| terrain.map(|(t, pos, normal, _, _)| (t, pos, normal)));
            if let Some((_, pos, normal)) = hit {
                glue.sim.attach(pos, normal);
                transform.translation = pos;
            } else {
                transform.translation = next;
                if delta.length_squared() > 0.0 {
                    transform.look_to(delta.normalize(), Vec3::Y);
                }
            }
            continue;
        }
        match glue.sim.step_attached_pos(dt, points) {
            simw::GlueStep::Payload { bullet_id, dir } => {
                spawn_glue_round(&mut commands, &glue, bullet_id, dir, 0.0);
            }
            simw::GlueStep::Salvo {
                bullet_id,
                dir,
                count,
                speed,
            } => {
                let count = count as usize;
                if count == 0 {
                    continue;
                }
                let up_hint = if dir.y.abs() > 0.98 { Vec3::X } else { Vec3::Y };
                let right = dir.cross(up_hint).normalize_or(Vec3::X);
                let up = right.cross(dir).normalize_or(Vec3::Y);
                for k in 0..count {
                    let child_dir = if count == 1 {
                        dir
                    } else {
                        let az = std::f32::consts::TAU * k as f32 / count as f32 + 0.35;
                        let radial = right * az.cos() + up * az.sin();
                        (dir * 0.966 + radial * 0.259).normalize_or(dir)
                    };
                    spawn_glue_round(&mut commands, &glue, bullet_id, child_dir, speed);
                }
            }
            simw::GlueStep::Despawn => {
                commands.entity(e).despawn();
            }
            simw::GlueStep::None => {}
        }
        transform.translation = glue.sim.position;
    }
}

/// Steps the player AC's stagger timer, plays destruction explosion on AP == 0, and cleanly
/// respawns the player at the map start point after `PLAYER_RESPAWN_SECS`.
#[allow(clippy::too_many_arguments)]
pub fn tick_player_health(
    time: Res<Time>,
    start: Res<crate::map::Start>,
    collision: Res<Collision>,
    mut speaker: Speaker,
    mut commands: Commands,
    mut acs: Query<(
        &mut PlayerHealth,
        &mut Pilot,
        &mut Transform,
        Option<&mut Status>,
    )>,
) {
    let dt = time.delta_secs();
    let Ok((mut health, mut pilot, mut tf, mut status)) = acs.single_mut() else {
        return;
    };
    if let Some((recoil, staggered)) = health.hit_shake.take() {
        // Scale incoming recoil into the `ShakeImpactAccelMin..Max` (150..250) band and add
        // a timed rumble impulse (`0x82bf8f00`), stronger on stagger hits.
        let accel = 150.0 + (recoil / 12.0).min(100.0);
        pilot.trigger_impact_shake(accel);
        if staggered {
            pilot.trigger_rumble_shake(0.28, Vec2::new(0.16, 0.24), Vec2::new(0.022, 0.022));
        } else {
            let s = (recoil / 1500.0).clamp(0.25, 1.0);
            pilot.trigger_rumble_shake(0.12, Vec2::new(0.05 * s, 0.08 * s), Vec2::new(0.02, 0.02));
        }
    }
    if health.just_destroyed {
        health.just_destroyed = false;
        pilot.velocity = Vec3::ZERO;
        let center = tf.translation + Vec3::Y * 4.5;
        commands.spawn((Sfx::new(4041), Transform::from_translation(center)));
        crate::lens_flare::spawn_point_flare(
            &mut commands,
            center,
            Vec3::new(1.0, 0.65, 0.28),
            1.5,
            2.4,
            0.65,
        );
        let destroy_se = find(PARAM_ACSOUNDPARAM_BIN, 0)
            .filter(|r| r.data.se_destroy > 0)
            .map(|r| format!("c{:08}", r.data.se_destroy))
            .unwrap_or_else(|| "c00000089".to_string());
        sound::cue_at(
            &mut commands,
            &mut speaker.cues,
            &mut speaker.sources,
            &destroy_se,
            center,
        );
        info!(
            "player AC destroyed at ({:.1}, {:.1}, {:.1}); respawning in {:.1}s",
            center.x,
            center.y,
            center.z,
            damage::PLAYER_RESPAWN_SECS
        );
    }
    if health.destroyed {
        pilot.velocity = Vec3::ZERO;
    }
    let respawn = health.tick(dt);
    if respawn {
        health.reset();
        pilot.velocity = Vec3::ZERO;
        pilot.en = pilot.en_max;
        pilot.yaw = start.yaw;
        let spawn_y = collision
            .ground_below(start.position + Vec3::Y * RAY_HALF)
            .unwrap_or(start.position.y);
        tf.translation = start.position.with_y(spawn_y);
        tf.rotation = Quat::from_rotation_y(start.yaw);
        if let Some(s) = status.as_deref_mut() {
            s.ap = health.ap_u32();
            s.en = pilot.en;
        }
        info!("player AC respawned at start with {:.0} AP", health.ap);
    } else if let Some(s) = status.as_deref_mut() {
        s.ap = health.ap_u32();
    }
}

/// Sweeps active Boost Charge Kick (`KickState`, `BULLET_BULLETEXPLOSION_BIN` row 4100
/// `init_radius = 7.0 m`, `0x8286ac40` speed×weight scaling, hit VFX/SE row `99000`) and
/// active Melee Blade swings (`BladeState`, `BULLET_BULLETBLADE_BIN`, `0x828a4928` → `0x828a43e8`)
/// against living `TargetHealth` spheres.
#[allow(clippy::too_many_arguments)]
pub fn step_melee(
    piloting: Res<Piloting>,
    mut speaker: Speaker,
    mut commands: Commands,
    mut acs: Query<(&mut Pilot, &Transform, Option<&PlayerHealth>)>,
    hardpoints: Query<(&Hardpoint, &GlobalTransform)>,
    blade_points: Query<(&EffectPoint, &GlobalTransform)>,
    mut targets: Query<(Entity, &Target, &mut TargetHealth, &mut Transform), Without<Pilot>>,
    mut props: Query<(Entity, &mut crate::map::DestructibleProp)>,
    mut trails: Query<
        (Entity, &mut Transform, &BladeTrail, &mut BladeSegment),
        (Without<Pilot>, Without<Target>),
    >,
) {
    if !piloting.0 {
        return;
    }
    let Ok((mut pilot, ac_tf, player_health)) = acs.single_mut() else {
        return;
    };
    if player_health.is_some_and(|h| h.destroyed) {
        return;
    }

    let cur_pos = ac_tf.translation;
    let prev_pos = pilot.prev_position;
    let horiz_kmh = pilot.horiz_speed_kmh();
    let total_weight = pilot.ctrl.total_weight;

    // Keep blade homing target position fresh while target is alive.
    if let Some(blade) = pilot.blade.as_mut() {
        if let Some((tent, _)) = blade.launch.target {
            if let Ok((_, _, health, tf)) = targets.get(Entity::from_bits(tent)) {
                if !health.destroyed {
                    blade.target_pos = Some(tf.translation + Vec3::Y * health.center_offset_y());
                } else {
                    blade.target_pos = None;
                }
            }
        }
    }

    // 1. Boost Charge Kick hit sweep (`BULLET_BULLETEXPLOSION_BIN` row 4100 = 7.0 m sphere,
    //    `PARAM_BULLETHITSFXPARAM_BIN` / `PARAM_BULLETHITSEPARAM_BIN` row 99000).
    if let Some(kick) = pilot.kick {
        if !kick.hit_applied {
            let kick_radius =
                find(BULLET_BULLETEXPLOSION_BIN, 4100).map_or(7.0, |r| r.data.init_radius.max(3.0));
            let offset = Vec3::Y * 4.0 + kick.dir * 2.5;
            let a = prev_pos + offset;
            let b = cur_pos + offset;

            let mut best: Option<(f32, Entity, Vec3)> = None;
            for (entity, _, health, tf) in &targets {
                if health.destroyed {
                    continue;
                }
                for sphere in &health.spheres {
                    let center = tf.translation + Vec3::Y * sphere.offset_y;
                    if let Some((t, hit_pos, _)) =
                        damage::swept_sphere_hits_sphere(a, b, kick_radius, center, sphere.radius)
                    {
                        if best.is_none_or(|(bt, _, _)| t < bt) {
                            best = Some((t, entity, hit_pos));
                        }
                    }
                }
            }

            // Also shatter any destructible map props swept by the kick sphere.
            let (kick_dmg, _) = SpeedWeightScale::kick().scale(
                pilot.ctrl.kick_power,
                pilot.ctrl.kick_recoil,
                horiz_kmh,
                total_weight,
            );
            for (_entity, mut prop) in &mut props {
                if !prop.broken
                    && damage::swept_sphere_hits_sphere(a, b, kick_radius, prop.center, prop.radius)
                        .is_some()
                {
                    prop.apply_damage(kick_dmg.max(1.0));
                }
            }

            if let Some((_, entity, hit_pos)) = best {
                let (power, recoil) = SpeedWeightScale::kick().scale(
                    pilot.ctrl.kick_power,
                    pilot.ctrl.kick_recoil,
                    horiz_kmh,
                    total_weight,
                );
                if let Ok((_, target, mut health, mut tf)) = targets.get_mut(entity) {
                    let (res, lethal) = health.apply_hit(DamageType::Ke, power, recoil);
                    health.record_hit_from(cur_pos);
                    if !lethal {
                        // Knockback along kick direction (`NewAcBehavior +0x524`).
                        tf.translation += kick.dir * 5.0;
                    }
                    let (kick_fx, kick_se) = fx_and_hit_se_for(99000);
                    let ffx = if res.effective {
                        kick_fx.hit_hi
                    } else {
                        kick_fx.hit_low
                    };
                    if ffx > 0 {
                        commands.spawn((Sfx::new(ffx), Transform::from_translation(hit_pos)));
                    }
                    let se = if res.effective {
                        kick_se.hi
                    } else {
                        kick_se.low
                    };
                    if se > 0 {
                        sound::shot(
                            &mut commands,
                            &mut speaker.cues,
                            &mut speaker.sources,
                            se,
                            hit_pos,
                        );
                    }
                    info!(
                        "BOOST KICK {} ({}) at {:.1} km/h: {} {:.0} dmg (recoil {:.0}, AP {:.0}/{:.0}){}{}",
                        target.name,
                        target.model,
                        horiz_kmh,
                        if res.effective { "EFFECTIVE" } else { "RICOCHET" },
                        res.damage,
                        res.recoil,
                        health.ap,
                        health.ap_max,
                        if health.is_staggered() { " STAGGER" } else { "" },
                        if lethal { " DESTROYED" } else { "" },
                    );
                }
                pilot.on_kick_contact();
                return;
            }
        }
    }

    // 2. Melee Blade active swing sweep (`BladePhase::Swing`, `BULLET_BULLETBLADE_BIN`, `0x828a4928`).
    let mut trail_live = false;
    if let Some(mut blade) = pilot.blade.take() {
        if blade.phase == BladePhase::Swing {
            trail_live = true;
            let hand = if blade.launch.hand_idx == 0 {
                Hand::Right
            } else {
                Hand::Left
            };
            let forward =
                (Quat::from_rotation_y(pilot.yaw) * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
            let hardpoint_gt = hardpoints
                .iter()
                .find(|(h, _)| h.hand == hand)
                .map(|(_, t)| t);
            // Weapon arms have no `armwep_*` hardpoint; their blade sockets are the
            // `*_armwepunit_07` FLVER effect dummies (101/105/106/107/108). Use that
            // animated socket as the hilt so the 4104/4211/4216 beam and ribbon spawn.
            let fallback_hilt = GlobalTransform::from(*ac_tf);
            let hilt_gt = if blade.launch.body_action == 221 {
                None
            } else {
                hardpoint_gt
            }
            .or_else(|| {
                blade_points
                    .iter()
                    .find(|(p, _)| p.column == "arms" && is_blade_socket(p.id, hand))
                    .map(|(_, t)| t)
            })
            .or(Some(&fallback_hilt));
            let origin =
                hilt_gt.map_or(cur_pos + Vec3::Y * 4.5 + forward * 2.0, |t| t.translation());

            // Blade trail / laser beam FFX (e.g. 4104/4211/4216) follows the animated
            // hilt..tip span every swing tick (`0x828a3988` 4-point blade transform), not the
            // static hand point captured once at swing entry.
            let trail_reach = blade.launch.hit_radius.max(2.0);
            let trail_pose = hilt_gt.map(|gt| blade_trail_transform(gt, trail_reach));
            let trail_segment = hilt_gt.map(|gt| blade_segment(gt, trail_reach));
            if !blade.trail_spawned {
                if blade.launch.trail_fx <= 0 {
                    blade.trail_spawned = true;
                } else if let (Some(pose), Some(segment)) = (trail_pose, trail_segment) {
                    commands.spawn((
                        Sfx::new(blade.launch.trail_fx),
                        pose,
                        segment,
                        BladeTrail { reach: trail_reach },
                    ));
                    blade.trail_spawned = true;
                }
            } else if let Some(gt) = hilt_gt {
                for (_, mut transform, trail, mut trail_segment) in &mut trails {
                    *transform = blade_trail_transform(gt, trail.reach);
                    *trail_segment = blade_segment(gt, trail.reach);
                }
            }

            let reach = blade.launch.hit_radius.clamp(6.0, 35.0);
            let sweep_r = blade.launch.blade_radius.max(2.0);
            let tip = origin + forward * reach;
            let max_hits = blade.launch.max_hits.max(1) as usize;
            let max_map_hits = blade.launch.max_map_hits.max(1) as usize;

            for (entity, mut prop) in &mut props {
                if blade.hit_props.len() >= max_map_hits {
                    break;
                }
                if prop.broken || blade.hit_props.contains(&entity.to_bits()) {
                    continue;
                }
                if damage::swept_sphere_hits_sphere(origin, tip, sweep_r, prop.center, prop.radius)
                    .is_some()
                    && blade.try_hit_prop(entity.to_bits())
                {
                    // `0x8298fd00` behavior 5 reads BulletBladeSt +0x22 into the
                    // `0x8298fea0` hit shape (+0x35 map count); `0x829a8a28` rejects
                    // a map victim once it has used its per-swing hits.
                    let mut damage_power = blade.launch.damage_power.max(1.0);
                    if !blade.hit_entities.is_empty() || blade.hit_props.len() > 1 {
                        damage_power *= blade.launch.decay_power.clamp(0.0, 1.0);
                    }
                    prop.apply_damage(damage_power);
                }
            }

            for (entity, target, mut health, tf) in &mut targets {
                if blade.hit_entities.len() >= max_hits {
                    break;
                }
                if health.destroyed || blade.hit_entities.contains(&entity.to_bits()) {
                    continue;
                }
                let mut hit_pos = None;
                for sphere in &health.spheres {
                    let center = tf.translation + Vec3::Y * sphere.offset_y;
                    if let Some((_, p, _)) = damage::swept_sphere_hits_sphere(
                        origin,
                        tip,
                        sweep_r,
                        center,
                        sphere.radius,
                    ) {
                        hit_pos = Some(p);
                        break;
                    }
                }
                let Some(hit_pos) = hit_pos else { continue };

                let (mut power, mut recoil) = if blade.launch.physical {
                    SpeedWeightScale::physical_blade().scale(
                        blade.launch.damage_power,
                        blade.launch.damage_recoil,
                        horiz_kmh,
                        total_weight,
                    )
                } else {
                    (blade.launch.damage_power, blade.launch.damage_recoil)
                };
                if !blade.hit_entities.is_empty() {
                    power *= blade.launch.decay_power.clamp(0.0, 1.0);
                    recoil *= blade.launch.decay_recoil.clamp(0.0, 1.0);
                }
                let (res, lethal) = health.apply_hit(blade.launch.damage_type, power, recoil);
                health.record_hit_from(cur_pos);
                let ffx = if res.effective {
                    blade.launch.hit_hi_fx
                } else {
                    blade.launch.hit_low_fx
                };
                if ffx > 0 {
                    commands.spawn((Sfx::new(ffx), Transform::from_translation(hit_pos)));
                }
                let se = if res.effective {
                    blade.launch.hit_hi_se
                } else {
                    blade.launch.hit_low_se
                };
                if se > 0 {
                    sound::shot(
                        &mut commands,
                        &mut speaker.cues,
                        &mut speaker.sources,
                        se,
                        hit_pos,
                    );
                }
                blade.hit_entities.push(entity.to_bits());
                pilot.blade_hits += 1;
                info!(
                    "BLADE {} ({}) ({}): {} {:.0} dmg (recoil {:.0}, AP {:.0}/{:.0}){}{}",
                    target.name,
                    target.model,
                    if blade.launch.physical {
                        "physical/pile"
                    } else {
                        "laser"
                    },
                    if res.effective {
                        "EFFECTIVE"
                    } else {
                        "RICOCHET"
                    },
                    res.damage,
                    res.recoil,
                    health.ap,
                    health.ap_max,
                    if health.is_staggered() {
                        " STAGGER"
                    } else {
                        ""
                    },
                    if lethal { " DESTROYED" } else { "" },
                );
            }
        }
        pilot.blade = Some(blade);
    }
    if !trail_live {
        for (entity, _, _, _) in &mut trails {
            commands.entity(entity).try_despawn();
        }
    }
}

pub(crate) fn silent() -> Gun {
    Gun {
        remaining: 0,
        magazine: 0,
        reload_time: 0.0,
        lock_time_ticks: 0.0,
        cooldown: 0.0,
        init_speed: 0.0,
        kind: Kind::Skip,
        flight: Flight::default(),
        missile_flight: None,
        blade: None,
        glue: None,
        is_missile: false,
        weapon_lock_max: 0,
        burst_count: 1,
        burst_interval: 0.0,
        damage_type: DamageType::Ke,
        damage_power: 0.0,
        damage_recoil: 0.0,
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
        reload_cue_delay: -1.0,
        reload_cue: 0,
        charged_played: false,
        hit_se: HitSe::default(),
        stance: false,
        sniper: false,
        weapon_size: 0,
        aim_data_id: 0,
        snipe_fov: 0.0,
        snipe_turn_scale: 1.0,
        reload_stab_factor: 1.0,
        fire_mode: FireMode::Auto,
        charge_time: 0.0,
        charge_ticks: 0.0,
        charge_se: 0,
        burst_wait: 0.0,
        burst_remaining: 0,
        burst_timer: 0.0,
        trigger_held: false,
    }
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
    let glue = simw::glue_spec_from_bullet(bullet_id);
    let hit_id = part_field(id, category, "hit_id") as u32;
    let (fx, hit_se) = fx_and_hit_se_for(hit_id);
    let sound = weapon_sound_row(hit_id);
    let is_missile = part_field(id, category, "is_missile") == 1.0;
    let base_burst = (part_field(id, category, "burst_count") as u8).max(1);
    let burst_count = if category == 12 {
        base_burst.saturating_mul(arms_mount.max(1))
    } else {
        base_burst
    };
    let lock_once = (part_field(id, category, "lock_once") as u8).max(1);
    let lock_use_burst = part_field(id, category, "lock_use_burst") != 0.0;
    // `0x82478cd0`: if sub +0x1c != 0, max weapon locks = burst_count, else lock_once.max(1).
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
        // `0x82475b00` / `0x8247d6e0`: charge-to-fire weapon (laser rifles, rail/laser cannons).
        FireMode::Charge
    } else if category == 10
        && burst_count > 1
        && !is_missile
        && (burst_wait > 0.0 || burst_interval > 0.0)
    {
        // Multi-round sequential burst (`0x82475c98` / `sub +0x20` / `sub +0x22`: burst rifles, burst handguns).
        FireMode::Burst
    } else if category == 10 && burst_count > 1 && !is_missile {
        // Simultaneous multi-pellet cone spread (shotguns, pulse guns/cannons, scatter cannons).
        FireMode::PelletSpread
    } else {
        FireMode::Auto
    };
    let reload_stab_factor = if category == 11 {
        1.0
    } else {
        part_field(id, category, "reload_stab_factor")
    };
    Gun {
        remaining: magazine,
        magazine,
        reload_time: part_field(id, category, "reload_time"),
        lock_time_ticks: part_field(id, category, "missile_lock_time"),
        cooldown: 0.0,
        init_speed: speed,
        kind,
        flight,
        missile_flight,
        blade,
        glue,
        is_missile,
        weapon_lock_max,
        burst_count,
        burst_interval,
        damage_type,
        damage_power: part_field(id, category, "damage_power"),
        damage_recoil: part_field(id, category, "damage_recoil"),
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
        reload_cue_delay: -1.0,
        reload_cue: 0,
        charged_played: false,
        hit_se,
        stance: category == 10 && part_field(id, 10, "ready_position") != 0.0,
        sniper: category == 10 && part_field(id, 10, "weapon_kind") == 5.0,
        weapon_size: part_field(id, category, "weapon_size") as u8,
        aim_data_id: 0,
        snipe_fov: if category == 10 {
            part_field(id, 10, "snipe_fov")
        } else {
            0.0
        },
        snipe_turn_scale: if category == 10 {
            let s = part_field(id, 10, "snipe_turn_scale");
            if s > 0.0 {
                s
            } else {
                1.0
            }
        } else {
            1.0
        },
        reload_stab_factor,
        fire_mode,
        charge_time,
        charge_ticks: 0.0,
        charge_se: charge_of_hit(hit_id),
        burst_wait,
        burst_remaining: 0,
        burst_timer: 0.0,
        trigger_held: false,
    }
}

fn gun(id: i64) -> Gun {
    gun_from_category(id, 10, 1)
}

fn ow_gun(id: i64) -> Gun {
    gun_from_category(id, 11, 1)
}

fn shoulder_gun(id: i64, arms_mount: u8) -> Gun {
    gun_from_category(id, 12, arms_mount)
}

/// Resolves an OW secondary blast row (`BULLET_BULLETARISE_BIN` -> `BULLET_BULLETEXPLOSION_BIN` or
/// `BULLET_BULLETSTATUSERROR_BIN`, e.g. Huge Cannon `99615` 50 m, Multiple Pulse `99815` 30 m,
/// Giga Missile `101010` 100 m).
fn impact_blast_from_arise(arise_id: u32) -> Option<ImpactBlast> {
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

/// Decodes one category-10 enemy weapon record from `param/enemy/parts/acvenemyparts.bin`
/// (`0x824a14e4` -> `0x824a0430`, identical category-10 weapon sub-record offsets to `acvparts.bin`).
fn enemy_gun_from_record(data: &[u8]) -> Gun {
    let be = Be(data);
    let Ok(bullet_id) = be.u32(316) else {
        return silent();
    };
    if bullet_id == 0 {
        return silent();
    }
    let hit_id = be.u32(320).unwrap_or(0);
    let init_speed = be.f32(328).unwrap_or(0.0);
    let (kind, flight, missile_flight, speed) = enemy_flight(bullet_id, init_speed);
    if kind == Kind::Skip {
        return silent();
    }
    let glue = simw::glue_spec_from_bullet(bullet_id);
    let (fx, hit_se) = enemy_fx_and_hit_se_for(hit_id);
    let sound = enemy_weapon_sound_row(hit_id);
    let is_missile = be.u8(308).unwrap_or(0) == 1 || kind == Kind::Missile;
    let magazine = be.u16(374).unwrap_or(9999).max(1);
    let burst_count = be.u8(337).unwrap_or(1).max(1);
    let burst_interval = be.u16(342).unwrap_or(0) as f32;
    let reload_time = be.u16(344).unwrap_or(60) as f32;
    Gun {
        remaining: magazine,
        magazine,
        reload_time,
        lock_time_ticks: be.u16(314).unwrap_or(0) as f32,
        cooldown: 0.0,
        init_speed: speed,
        kind,
        flight,
        missile_flight,
        blade: None,
        glue,
        is_missile,
        weapon_lock_max: if is_missile { 1 } else { 0 },
        burst_count,
        burst_interval,
        damage_type: DamageType::from_raw(be.u8(392).unwrap_or(0)),
        damage_power: be.f32(396).unwrap_or(0.0),
        damage_recoil: be.f32(400).unwrap_or(0.0),
        en_drain: 0.0,
        decay: RangeDecay {
            no_decay_range: be.u16(380).unwrap_or(0) as f32,
            damp_range: be.u16(312).unwrap_or(0) as f32,
            guarantee_rate: be.u8(382).unwrap_or(100) as f32,
            min_power_rate: be.u8(383).unwrap_or(100) as f32,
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
        reload_cue_delay: -1.0,
        reload_cue: 0,
        charged_played: false,
        hit_se,
        stance: false,
        sniper: false,
        weapon_size: 0,
        aim_data_id: 0,
        snipe_fov: 0.0,
        snipe_turn_scale: 1.0,
        reload_stab_factor: 1.0,
        fire_mode: FireMode::Auto,
        charge_time: 0.0,
        charge_ticks: 0.0,
        charge_se: 0,
        burst_wait: 0.0,
        burst_remaining: 0,
        burst_timer: 0.0,
        trigger_held: false,
    }
}

fn enemy_weapon_sound_row(
    hit_id: u32,
) -> Option<&'static acvd_data::generated::sound::WeaponsoundParamSt> {
    find(PARAM_ENEMYWEAPONSOUNDPARAM_BIN, hit_id)
        .or_else(|| find(PARAM_ACWEAPONSOUNDPARAM_BIN, hit_id))
        .map(|r| &r.data)
}

fn enemy_fx_and_hit_se_for(hit_id: u32) -> (Fx, HitSe) {
    let Some(row) = find(PARAM_ENEMYWEAPONSFXPARAM_BIN, hit_id)
        .or_else(|| find(PARAM_ACWEAPONSFXPARAM_BIN, hit_id))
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
            row: Some(&r.data),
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
        charge_sfx_id: row.charge_sfx_id.into(),
        charged_sfx_id: row.charged_sfx_id.into(),
        hit_row: hit_sfx,
    };
    (fx, hit_se)
}

fn enemy_flight(id: u32, init_speed: f32) -> (Kind, Flight, Option<MissileFlight>, f32) {
    if simw::glue_spec_from_bullet(id).is_some() {
        return (Kind::Glue, Flight::default(), None, init_speed.max(100.0));
    }
    if let Some(row) = find(PARAM_ENEMY_BULLET_ENEMYBULLETMISSILE_BIN, id)
        .or_else(|| find(BULLET_BULLETMISSILE_BIN, id))
    {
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
        };
        let spd = if init_speed > 0.0 {
            init_speed
        } else if mf.min_speed > 0.0 {
            mf.min_speed
        } else {
            speed(init_speed, d.max_speed_km_h).min(120.0)
        };
        return (Kind::Missile, Flight::default(), Some(mf), spd);
    }
    if let Some(row) = find(PARAM_ENEMY_BULLET_ENEMYBULLETRIGID_BIN, id)
        .or_else(|| find(BULLET_BULLETRIGID_BIN, id))
    {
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
    if let Some(row) = find(PARAM_ENEMY_BULLET_ENEMYBULLETENERGY_BIN, id)
        .or_else(|| find(BULLET_BULLETENERGY_BIN, id))
    {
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

/// `WEAPONSOUND_PARAM_ST` row (`0x82892790` -> ParamFile 0x15). The 360 controller
/// `0x82893ec0` reads the cue halfwords at +0x2/+0x4/+0x6/+0xA/+0xC/+0xE/+0x10 and
/// `0x82893624` reads `se_range_type` at +0x12.
fn weapon_sound_row(
    hit_id: u32,
) -> Option<&'static acvd_data::generated::sound::WeaponsoundParamSt> {
    find(PARAM_ACWEAPONSOUNDPARAM_BIN, hit_id).map(|r| &r.data)
}

fn charge_of_hit(hit_id: u32) -> i16 {
    find(PARAM_ACWEAPONSOUNDPARAM_BIN, hit_id)
        .map(|r| r.data.charge)
        .filter(|&c| c > 0)
        .unwrap_or(0)
}

/// Per-surface map-hit effect from `bullethitsfxparam` (the `_2` column of each material pair).
/// The 360 selector `0x829ee2c8` switches on the HMD material id returned by `0x82b9da38`
/// (table `0x8371d460`) and returns the `(bullet, map)` pair; the map half is the second `lhz`.
fn map_hit_fx(
    row: Option<&'static BullethitParamSt>,
    surface: GroundSurface,
    fallback: i32,
) -> i32 {
    let Some(d) = row else {
        return fallback;
    };
    let fx = HmdMaterial::from_ground_surface(surface).map_fx(d);
    if fx > 0 {
        fx
    } else {
        fallback
    }
}

/// Target-hit effect from `bullethitsfxparam` (the `弾` column of the material pair): the 360
/// stores it from `0x8298a4f8` and spawns it through `0x82b88a78`.
fn target_hit_fx(
    row: Option<&'static BullethitParamSt>,
    material: HmdMaterial,
    fallback: i32,
) -> i32 {
    let Some(d) = row else {
        return fallback;
    };
    let fx = material.bullet_fx(d);
    if fx > 0 {
        fx
    } else {
        fallback
    }
}

/// The `(弾)` half of the `bullethitseparam` row for the hit material (`0x829ee2c8` ->
/// `0x8298a4f8`); used for `w%08d` cues.
fn target_hit_se(se: HitSe, material: HmdMaterial, effective: bool) -> i16 {
    if let Some(row) = se.row {
        material.pair(row).0
    } else if effective {
        se.hi
    } else {
        se.low
    }
}

/// Map-hit cue from the `(マップ)` half of the surface pair (`0x82992950` -> `0x82992f48`);
/// falls back to the legacy `dry_ac` cue when the row is missing.
fn map_hit_se(se: HitSe, surface: GroundSurface) -> i16 {
    se.row.map_or(se.low, |row| {
        HmdMaterial::from_ground_surface(surface).pair(row).1
    })
}

/// Hit material for the rewrite's target hit spheres: the 360's `virtual` material (`0x8371d460`
/// id 12) carries `ac_hi_damage`, the AC surface (id 11) `dry_ac_low_damage`. The rewrite keys
/// its existing effective/ricochet split to those two columns; shields (`7`/`14`) and the
/// water AC surface (`10`) are selected by the same switch once those hitboxes exist.
fn target_hit_material(effective: bool) -> HmdMaterial {
    if effective {
        HmdMaterial::AcHi
    } else {
        HmdMaterial::AcDry
    }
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
            row: Some(&r.data),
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
        charge_sfx_id: row.charge_sfx_id.into(),
        charged_sfx_id: row.charged_sfx_id.into(),
        hit_row: hit_sfx,
    };
    (fx, hit_se)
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
            // `0x8247f170`: physical blade / heat pile speed×weight scaling applies when
            // `damage_type != 1 (TE)`.
            physical: damage_type != DamageType::Te,
            infinite_ammo: magazine == 0,
        };
        return (Kind::Blade, Flight::default(), None, Some(spec), 0.0);
    }
    let (kind, fl, mf, spd) = flight(id, init_speed);
    (kind, fl, mf, None, spd)
}

fn flight(id: u32, init_speed: f32) -> (Kind, Flight, Option<MissileFlight>, f32) {
    if simw::glue_spec_from_bullet(id).is_some() {
        return (Kind::Glue, Flight::default(), None, init_speed.max(100.0));
    }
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

fn speed(init: f32, max_km_h: u16) -> f32 {
    if init > 0.0 {
        init
    } else {
        max_km_h as f32 / KMH_PER_MS
    }
}

/// `a00_000` stowed, `a00_001` deploy, `a00_002` fire, `a00_003` stow.
const ROLES: [&str; 4] = ["a00_000.ani", "a00_001.ani", "a00_002.ani", "a00_003.ani"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Stowed,
    Deploy,
    Out,
    Fire,
    Stow,
}

/// Which clip is showing. `frames[role]` is 0 when that clip is absent.
struct Playback {
    ready: bool,
    frames: [f32; 4],
    phase: Phase,
    role: usize,
    frame: f32,
    playing: bool,
}

impl Playback {
    fn new(ready: bool, frames: [u32; 4]) -> Self {
        let frames = frames.map(|n| if n == 0 { 0.0 } else { n as f32 });
        let mut play = Self {
            ready,
            frames,
            phase: Phase::Stowed,
            role: 0,
            frame: 0.0,
            playing: false,
        };
        if play.has(0) {
            play.hold(0, 0.0);
        }
        play
    }

    fn has(&self, role: usize) -> bool {
        self.frames[role] > 0.0
    }

    /// Ready-position weapons that actually have a deploy clip wait out that clip before a shot.
    fn deploys(&self) -> bool {
        self.ready && self.has(1)
    }

    fn hold(&mut self, role: usize, frame: f32) {
        (self.role, self.frame, self.playing) = (role, frame, false);
    }

    fn play(&mut self, role: usize) {
        (self.role, self.frame, self.playing) = (role, 0.0, true);
    }

    fn advance(&mut self, dt_frames: f32) {
        if !self.playing {
            return;
        }
        let end = (self.frames[self.role] - 1.0).max(0.0);
        self.frame = (self.frame + dt_frames).min(end);
        if self.frame >= end {
            self.playing = false;
        }
    }

    /// Advances the clip. Returns whether a round leaves the weapon this tick.
    fn tick(&mut self, want: bool, can_shoot: bool, dt_frames: f32) -> bool {
        if !self.deploys() {
            self.advance(dt_frames);
            if self.role == 2 && !self.playing && self.has(0) {
                self.hold(0, 0.0);
            }
            if want && can_shoot {
                if self.has(2) {
                    self.play(2);
                }
                return true;
            }
            return false;
        }

        self.advance(dt_frames);
        if self.phase == Phase::Deploy && !self.playing {
            self.phase = Phase::Out;
            self.hold(1, (self.frames[1] - 1.0).max(0.0));
        }
        if self.phase == Phase::Fire && !self.playing {
            self.phase = Phase::Out;
            self.hold(1, (self.frames[1] - 1.0).max(0.0));
        }
        if self.phase == Phase::Stow && !self.playing {
            self.phase = Phase::Stowed;
            if self.has(0) {
                self.hold(0, 0.0);
            }
        }
        if !want && matches!(self.phase, Phase::Deploy | Phase::Out | Phase::Fire) {
            if self.has(3) {
                self.phase = Phase::Stow;
                self.play(3);
            } else {
                self.phase = Phase::Stowed;
                if self.has(0) {
                    self.hold(0, 0.0);
                }
            }
            return false;
        }
        if want && matches!(self.phase, Phase::Stowed | Phase::Stow) {
            self.phase = Phase::Deploy;
            self.play(1);
            return false;
        }
        if want && can_shoot && matches!(self.phase, Phase::Out | Phase::Fire) {
            if self.has(2) {
                self.phase = Phase::Fire;
                self.play(2);
            }
            return true;
        }
        false
    }
}

/// One authored hand-weapon sub-rig clip selection from the weapon's own TAE
/// (`tae/ac/weapon/armunit/own<part>.tae`, animation 4). The kind-109 event carries the
/// `a00_<clip>.ani` id in `params[0]`; its start frame is the authored switch tick.
#[derive(Clone, Copy, Debug)]
struct BladeCue {
    /// Start frame on the weapon TAE timeline (60 Hz), from `Event::start_frame`.
    start: f32,
    /// Index into `WeaponRig::blade_clips`.
    role: usize,
}

struct WeaponRig {
    hand: Hand,
    /// On the rack until a bay shift brings it to the hand.
    bay: bool,
    /// The weapon was purged: it stays off the hand and off the rack.
    retired: bool,
    playback: Playback,
    /// Pose over the locomotion clip. Weapon meshes leave body-driven joints alone.
    body: bool,
    /// `(joint, bone index in the weapon skeleton)`.
    joints: Vec<(Entity, usize)>,
    skeleton: ani::Anim,
    clips: [Option<ani::Anim>; 4],
    /// Hand-blade extension clips selected by the weapon's own TAE. `hr0150` anim 4 starts
    /// `a00_010` at f5 and `a00_011` at f105; `hr2810` starts `a00_020` at f0 and `a00_021`
    /// at f120. `a00_022` stays available as the third authored clip for binders that select
    /// it. The fit is by clip id, never by binder entry index.
    blade_clips: [Option<ani::Anim>; 3],
    /// TAE-proven clip switches. Empty means no authored hand-blade timeline (fallback).
    blade_cues: Vec<BladeCue>,
    /// 60 Hz clock on the weapon TAE timeline (blade action start = 0).
    blade_clock: f32,
    /// True while the blade action owns this rig; false lets the last clip finish.
    blade_active: bool,
    /// Active hand-blade extension clip and its frame.
    blade_role: Option<usize>,
    blade_frame: Option<f32>,
    /// Last blade role whose pose was written, and the pose captured when it changed.
    blade_applied: Option<usize>,
    blade_prev: Vec<Transform>,
    blade_blend: f32,
}

/// Base clip ID inside a weapon arm's `am*_a.bnd.dcx` for `leg_type` (360 `0x82882d28`):
/// biped (`0..=2`) -> `0`, reverse joint (`3..=4`) -> `10`, quad (`5`) -> `20`, tank (`6`) -> `30`.
pub(crate) fn weapon_arm_clip_base(leg_type: u8) -> u32 {
    match leg_type {
        0..=2 => 0,
        3..=4 => 10,
        5 => 20,
        6 => 30,
        _ => 0,
    }
}

/// Playback phase of a weapon arm's `am*_a.bnd.dcx` rig (360 `WeaponArmCtrl` `0x820930e8`,
/// `0x8284cecc`, `0x82847fc8`, `0x8289d890`, `0x8289d908`, `0x8289da68`, `0x8289dab8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeaponArmPhase {
    /// Folded / stowed (`base + 0`: `a00_000` / `010` / `020` / `030`). Garage & Scan Mode.
    Stowed,
    /// Transforming from folded to combat-ready (`base + 4`: `a00_004` / `014` / `024` / `034`).
    Deploying,
    /// Combat-ready idle (`base + 1`: `a00_001` / `011` / `021` / `031`).
    Deployed,
    /// Holding trigger / aiming (`base + 3`: `a00_003` / `013` / `023` / `033`).
    Ready,
    /// Firing / recoil (`base + 2`: `a00_002` / `012` / `022` / `032`, optional).
    Firing,
    /// Transforming from combat-ready back to folded (`base + 5`: `a00_005` / `015` / `025` / `035`).
    Stowing,
}

/// Dedicated animation rig for weapon arms (`acvparts` cat-2 `+0x13c == 1`, 360 `0x824793c8`).
/// While active it drives every non-root bone (`*_armwepunit_*`, `*_armroot`,
/// `*_arm01..*_armhand`, `*_armhandu*`) from `am*_a.bnd.dcx`, leaving only the shoulder roots
/// (`l_kata`, `r_kata`) on the core. In `Stowed`, only the folded weapon-unit bones are written;
/// the main arm chain stays on the body `acmotion` clip for normal hand-weapon raise/aim.
struct WeaponArmRig {
    joints: Vec<(Entity, usize)>,
    skeleton: ani::Anim,
    stowed: ani::Anim,
    deploy: Option<ani::Anim>,
    stow: Option<ani::Anim>,
    deployed: Option<ani::Anim>,
    fire: Option<ani::Anim>,
    ready: Option<ani::Anim>,
    /// Melee/swing clip (`base+6`, e.g. `am7020` `a00_006`); absent on ranged weapon arms.
    attack: Option<ani::Anim>,
    base: u32,
    /// Part-local TAE (`tae/ac/arm/own00<part>.tae`), whose animation IDs equal the clip IDs.
    tae: Option<tae::Tae>,
    tae_anim: Option<u32>,
    tae_frame: f32,
    tae_events: Vec<pose::TaeFired>,
    phase: WeaponArmPhase,
    frame: f32,
    /// True while the body blade action 221 (`am7020` Vendetta) owns the `a00_006` attack clip.
    blade_attack: bool,
    /// True while body blade action 221 owns the rig, and while its `a01_120/121` body clip is
    /// still on screen after `BladeState` ends. The weapon-arm part's own clip then owns
    /// every non-root bone: `a00_006`'s frame-0 static tracks hold the Deployed rack pose during
    /// charge/dash and through the swing (`*_armroot`/`*_arm01..*_armhand` plus
    /// `*_armwepunit_01..06`) while its moving `*_armwepunit_07` tracks slide the blade. The
    /// body `acmotion` clip still drives `l_kata`/`r_kata` and above, so the locked rack +
    /// stowed guns swing as one unit (`0x8284aaf8` applies the action to both the part and body
    /// animation players).
    blade_body: bool,
    /// Attack clip frame, advanced from `BladePhase::Swing` entry and held through recovery.
    blade_frame: f32,
    /// Pressed trigger side for the Vendetta swing (0 right, 1 left). The 360 clip-set table
    /// shares the two-side body clip, so the side only selects which blade chain/hit socket is
    /// active; both `*_armwepunit_01` trees still follow their own body-clip arm track.
    #[allow(dead_code)]
    blade_side: usize,
    /// Per-side shoulder sweep sampled from the weapon-arm body clip (`a01_120/121`) as the
    /// kata-space `now * start^-1` delta from frame 0 (`l_arm01 * l_arm02`,
    /// `r_arm01 * r_arm02`), X-mirrored into Bevy. Index 0 is the left side and 1 the right.
    /// Applied to `*_armwepunit_01` so the whole deployed assembly (units 01..07 + folded
    /// stowed-gun chain) sweeps as one rigid unit while `*_armhand` keeps its relation to
    /// unit 01. Both sides are authored in the shared clip, so the two entries are never
    /// swapped or mirrored again per trigger.
    blade_sweep: [Quat; 2],
    /// Deployed rack pose captured from the attack clip's frame 0 for every part joint. The
    /// `a00_006` static 1-key tracks are the authored rack pose; the snapshot also guarantees
    /// units 01..06 stay there if a clip omits or zeroes a track.
    blade_base: Vec<Transform>,
    /// 60 Hz accumulator for the Garage View path (sortie uses the sim accumulator).
    accum: f32,
}

impl WeaponArmRig {
    fn load(
        disc: &Disc,
        placement: &Placement,
        rig: &Rig,
        joints: &[Entity],
        leg_type: u8,
    ) -> Option<Self> {
        let binder = anim_binder(placement.model.path)?;
        let assets: Vec<_> = acvd_data::generated::assets::ALL
            .iter()
            .flat_map(|g| g.iter())
            .filter(|a| a.binder == binder && a.ext == ".ani")
            .collect();
        let skel_asset = assets.iter().find(|a| a.entry == "a00_000.ani")?;
        let skeleton = ani::read(&vfs::open(disc, &skel_asset.path()).ok()?).ok()?;
        if skeleton.bones.iter().all(|b| b.rest.is_none()) {
            return None;
        }
        let load_clip = |id: u32, fallback: Option<u32>| -> Option<ani::Anim> {
            let try_id = |cid: u32| -> Option<ani::Anim> {
                let entry = format!("a00_{cid:03}.ani");
                let asset = assets.iter().find(|a| a.entry == entry)?;
                let clip = ani::read(&vfs::open(disc, &asset.path()).ok()?).ok()?;
                (clip.bones.len() == skeleton.bones.len() && clip.frames > 0).then_some(clip)
            };
            try_id(id).or_else(|| fallback.and_then(try_id))
        };
        let base = weapon_arm_clip_base(leg_type);
        let stowed = load_clip(base, Some(0)).unwrap_or_else(|| skeleton.clone());
        let deployed = load_clip(base + 1, Some(1));
        let fire = load_clip(base + 2, Some(2));
        let ready = load_clip(base + 3, Some(3));
        let deploy = load_clip(base + 4, Some(4));
        let stow = load_clip(base + 5, Some(5));
        // Blade weapon arms have a part-local attack/swing clip (`am7020` `a00_006`,
        // 40 frames; `a00_036` on tank legs). It is not the ranged `base+2` fire clip.
        let attack = load_clip(base + 6, None);
        let tae_path = format!("tae/ac/arm/own{:06}.tae", placement.part);
        let part_tae = vfs::open(disc, &tae_path)
            .ok()
            .and_then(|data| tae::read(&data).ok());

        // Bind every non-root FLVER bone (`l_kata` and `r_kata` stay mounted on `core`).
        let mut pairs = Vec::new();
        for (i, bone) in skeleton.bones.iter().enumerate() {
            let Some(name) = bone.rest.as_ref().map(|r| r.name.as_str()) else {
                continue;
            };
            let Some(b) = rig.bones.iter().position(|x| x.name == name) else {
                continue;
            };
            if rig.bones[b].parent.is_none() {
                continue;
            }
            if let Some(&entity) = joints.get(b) {
                pairs.push((entity, i));
            }
        }
        if pairs.is_empty() {
            return None;
        }
        Some(Self {
            joints: pairs,
            skeleton,
            stowed,
            deploy,
            stow,
            deployed,
            fire,
            ready,
            attack,
            base,
            tae: part_tae,
            tae_anim: None,
            tae_frame: 0.0,
            tae_events: Vec::new(),
            phase: WeaponArmPhase::Stowed,
            frame: 0.0,
            blade_attack: false,
            blade_body: false,
            blade_frame: 0.0,
            blade_side: 0,
            blade_sweep: [Quat::IDENTITY; 2],
            blade_base: Vec::new(),
            accum: 0.0,
        })
    }

    fn active_clip(&self) -> &ani::Anim {
        match self.phase {
            WeaponArmPhase::Stowed => &self.stowed,
            WeaponArmPhase::Deploying => self.deploy.as_ref().unwrap_or(&self.stowed),
            WeaponArmPhase::Deployed => self.deployed.as_ref().unwrap_or(&self.stowed),
            WeaponArmPhase::Ready => self
                .ready
                .as_ref()
                .or(self.deployed.as_ref())
                .unwrap_or(&self.stowed),
            WeaponArmPhase::Firing => self
                .attack
                .as_ref()
                .or(self.fire.as_ref())
                .or(self.ready.as_ref())
                .or(self.deployed.as_ref())
                .unwrap_or(&self.stowed),
            WeaponArmPhase::Stowing => self.stow.as_ref().unwrap_or(&self.stowed),
        }
    }

    /// Last valid frame of a clip. `ani::Track` clamps past the last key, but the TAE and
    /// blend bookkeeping must not see an out-of-range frame.
    fn last_frame(clip: &ani::Anim) -> f32 {
        clip.frames.saturating_sub(1) as f32
    }

    /// Final authored frame of the deployed idle clip. `a00_004` ends on this pose and
    /// `a00_005` starts on it, so entering `Deployed` here prevents the blade arm from
    /// snapping back to the beginning of `a00_001` at the deploy boundary.
    fn deployed_end(&self) -> f32 {
        self.deployed
            .as_ref()
            .map_or(0.0, |clip| Self::last_frame(clip))
    }

    /// Advances the Garage View weapon arm from render-rate ticks through the same fixed
    /// 60 Hz cadence as the sortie sim.
    fn tick(&mut self, combat_mode: bool, want_fire: bool, fired: bool, frames: f32) {
        self.accum = (self.accum + frames.max(0.0)).clamp(0.0, 4.0);
        let mut stepped = 0u8;
        loop {
            let edge = stepped == 0
                && (fired
                    || (combat_mode
                        && matches!(self.phase, WeaponArmPhase::Stowed | WeaponArmPhase::Stowing))
                    || (!combat_mode && !matches!(self.phase, WeaponArmPhase::Stowed)));
            if self.accum < 1.0 && !edge {
                break;
            }
            self.tick_step(combat_mode, want_fire, fired && stepped == 0, 1.0);
            self.accum = (self.accum - 1.0).max(0.0);
            stepped = stepped.saturating_add(1);
            if stepped >= 4 {
                break;
            }
        }
    }

    /// Advances the weapon arm state machine by `frames` 60 Hz ticks.
    fn tick_step(&mut self, combat_mode: bool, want_fire: bool, fired: bool, frames: f32) {
        if !combat_mode {
            match self.phase {
                WeaponArmPhase::Stowed => self.frame = 0.0,
                WeaponArmPhase::Stowing => {
                    let last = self.active_clip().frames.saturating_sub(1) as f32;
                    self.frame += frames * acvd_sim::weapons::WEAPON_ARM_STOW_SPEED;
                    if self.frame >= last {
                        self.phase = WeaponArmPhase::Stowed;
                        self.frame = 0.0;
                    } else {
                        self.frame = self.frame.clamp(0.0, last);
                    }
                }
                _ => {
                    if self.stow.is_some() {
                        self.phase = WeaponArmPhase::Stowing;
                        self.frame = 0.0;
                    } else {
                        self.phase = WeaponArmPhase::Stowed;
                        self.frame = 0.0;
                    }
                }
            }
            return;
        }

        // Combat mode: unfold via `base+4`, then hold the authored end of `base+1`.
        // `base+1`/`base+3` are short one-shot transitions (request speed 30, 60 frames),
        // not 1 s loops.
        if fired && !matches!(self.phase, WeaponArmPhase::Deploying) {
            if self.fire.is_some() {
                self.phase = WeaponArmPhase::Firing;
                self.frame = 0.0;
            } else if self.ready.is_some() {
                self.phase = WeaponArmPhase::Ready;
                self.frame = 0.0;
            }
        }
        match self.phase {
            WeaponArmPhase::Stowed | WeaponArmPhase::Stowing => {
                if self.deploy.is_some() {
                    self.phase = WeaponArmPhase::Deploying;
                    self.frame = 0.0;
                } else {
                    self.phase = WeaponArmPhase::Deployed;
                    self.frame = self.deployed_end();
                }
            }
            WeaponArmPhase::Deploying => {
                let last = self.active_clip().frames.saturating_sub(1) as f32;
                self.frame += frames * acvd_sim::weapons::WEAPON_ARM_DEPLOY_SPEED;
                if self.frame >= last {
                    self.phase = WeaponArmPhase::Deployed;
                    self.frame = self.deployed_end();
                } else {
                    self.frame = self.frame.clamp(0.0, last);
                }
            }
            WeaponArmPhase::Firing => {
                let last = self.active_clip().frames.saturating_sub(1) as f32;
                self.frame += frames;
                if self.frame >= last {
                    self.phase = if want_fire && self.ready.is_some() {
                        WeaponArmPhase::Ready
                    } else {
                        WeaponArmPhase::Deployed
                    };
                    self.frame = if self.phase == WeaponArmPhase::Ready {
                        0.0
                    } else {
                        self.deployed_end()
                    };
                } else {
                    self.frame = self.frame.clamp(0.0, last);
                }
            }
            WeaponArmPhase::Ready => {
                let last = self.active_clip().frames.saturating_sub(1) as f32;
                self.frame += frames * acvd_sim::weapons::WEAPON_ARM_READY_SPEED;
                self.frame = self.frame.clamp(0.0, last);
                if !want_fire {
                    self.phase = WeaponArmPhase::Deployed;
                    self.frame = self.deployed_end();
                }
            }
            WeaponArmPhase::Deployed => {
                if want_fire && self.ready.is_some() {
                    self.phase = WeaponArmPhase::Ready;
                    self.frame = 0.0;
                } else {
                    // The authored deployed clip settles from its first key to its last
                    // key once, then holds. Looping it produced a visible wrap every second.
                    self.frame = self.deployed_end();
                }
            }
        }
    }

    /// TAE timeline id for a phase: the part-local TAE file uses the same animation IDs as
    /// the `am*_a.bnd.dcx` clips (`base+0..5`; blade attack `base+6`). 360 `0x8289ac40`
    /// creates the part TAE player and `0x8289acd0` dispatches its events.
    fn tae_anim_for(&self, phase: WeaponArmPhase) -> u32 {
        match phase {
            WeaponArmPhase::Stowed => self.base,
            WeaponArmPhase::Deployed => self.base + 1,
            WeaponArmPhase::Firing => {
                if self.attack.is_some() {
                    self.base + 6
                } else {
                    self.base + 2
                }
            }
            WeaponArmPhase::Ready => self.base + 3,
            WeaponArmPhase::Deploying => self.base + 4,
            WeaponArmPhase::Stowing => self.base + 5,
        }
    }

    fn emit_tae(&mut self, anim_id: u32, prev: f32, curr: f32, frames: f32, looping: bool) {
        let Some(tae) = self.tae.as_ref() else { return };
        let Some(anim) = tae.animation(anim_id) else {
            return;
        };
        self.tae_events
            .extend(pose::crossed_events(anim, prev, curr, frames, looping));
    }

    fn drain_tae_events(&mut self) -> Vec<pose::TaeFired> {
        std::mem::take(&mut self.tae_events)
    }

    /// Drives the presentation rig from the authoritative sim state. Deployed/stowed idle
    /// clips still advance here; all transition frames come from the sim.
    fn sync_state(
        &mut self,
        state: &acvd_sim::weapons::WeaponArmState,
        frames: f32,
    ) -> Vec<pose::TaeFired> {
        use acvd_sim::weapons::WeaponArmPhase as SimPhase;
        let old_phase = self.phase;
        let old_len = self.active_clip().frames.max(1) as f32;
        let old_anim = self.tae_anim_for(old_phase);
        let old_frame = self.tae_frame;
        let phase = match state.phase {
            SimPhase::Stowed => WeaponArmPhase::Stowed,
            SimPhase::Deploying => WeaponArmPhase::Deploying,
            SimPhase::Deployed => WeaponArmPhase::Deployed,
            SimPhase::Ready => WeaponArmPhase::Ready,
            SimPhase::Firing => WeaponArmPhase::Firing,
            SimPhase::Stowing => WeaponArmPhase::Stowing,
        };
        if phase != old_phase {
            // The sim resets `frame` when a transition ends. Finish the previous TAE
            // timeline before switching so late deploy/stow events are not lost.
            self.emit_tae(old_anim, old_frame, old_len, old_len, false);
            self.tae_anim = None;
            self.tae_frame = 0.0;
        }
        self.phase = phase;
        let anim = self.tae_anim_for(self.phase);
        if self.tae_anim != Some(anim) {
            self.tae_anim = Some(anim);
            self.tae_frame = 0.0;
        }
        let len = self.active_clip().frames.max(1) as f32;
        let last = len - 1.0;
        let frame = match self.phase {
            WeaponArmPhase::Stowed => {
                if old_phase != WeaponArmPhase::Stowed {
                    self.frame = 0.0;
                }
                self.frame
            }
            WeaponArmPhase::Deploying | WeaponArmPhase::Stowing => {
                self.frame = state.frame.clamp(0.0, last);
                self.frame
            }
            WeaponArmPhase::Deployed => {
                if old_phase == WeaponArmPhase::Deploying {
                    // `a00_004` ends on the last key of `a00_001`; start there instead of
                    // snapping back to frame 0 at the deploy boundary.
                    self.frame = last;
                } else if old_phase != WeaponArmPhase::Deployed {
                    // Entering from ready/fire: run the deployed settle from its start.
                    self.frame = 0.0;
                }
                self.frame =
                    (self.frame + frames * acvd_sim::weapons::WEAPON_ARM_DEPLOYED_SPEED).min(last);
                self.frame
            }
            WeaponArmPhase::Ready | WeaponArmPhase::Firing => {
                self.frame = state.frame.clamp(0.0, last);
                self.frame
            }
        };
        let prev = self.tae_frame;
        self.emit_tae(anim, prev, frame, len, false);
        self.tae_frame = frame;
        self.drain_tae_events()
    }

    /// Shoulder sweep of one side of the weapon-arm body clip, as a Bevy-space delta from frame 0.
    /// `a01_120/121` (acmotion rows 309-312) carry the wide slash on `l/r_arm01..arm02`; the
    /// part's `a00_006` only translates the `*_armwepunit_07` hinges. The 360's weapon-arm
    /// clip-set row 7 (`0x83714048`) is shared by both triggers, so both sides are sampled.
    fn body_arm_sweep(clip: &ani::Anim, skeleton: &ani::Anim, frame: f32) -> [Quat; 2] {
        fn side_rotation(clip: &ani::Anim, skeleton: &ani::Anim, prefix: &str, frame: f32) -> Quat {
            let mut q = Quat::IDENTITY;
            for bone in ["armroot", "arm01", "arm02"] {
                let name = format!("{prefix}_{bone}");
                let Some(index) = skeleton
                    .bones
                    .iter()
                    .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                else {
                    continue;
                };
                let rest = skeleton.bones[index].rest.as_ref();
                let track = clip.bones.get(index).map(|b| &b.track);
                // Only fold `armroot` into the chain when the body clip actually animates it.
                // The Vendetta body skeleton (`kata -> arm01 -> arm02`) has no `armroot`; the
                // part's folded `*_armroot` is a different bone under `*_armwepunit_02`.
                if bone == "armroot" && track.is_none_or(|t| t.keys.len() <= 1) {
                    continue;
                }
                let rotation = track
                    .and_then(|t| t.rotation(frame))
                    .or_else(|| rest.map(|r| ani::euler_quat(r.euler)))
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                q *= Quat::from_array(rotation);
            }
            q
        }
        let frame = frame.clamp(0.0, clip.frames.saturating_sub(1) as f32);
        let mut out = [Quat::IDENTITY; 2];
        for (side, prefix) in ["l", "r"].into_iter().enumerate() {
            // `*_armwepunit_01` is a direct child of `*_kata`, so the transfer is the arm
            // chain's change in kata space: `now * start^-1`. `pose::to_transform` mirrors X
            // into Bevy (rotation `(x, -y, -z, w)`); mirror the delta the same way before it is
            // pre-multiplied onto the part's Bevy-space rest rotation in `with_sweep`.
            let start = side_rotation(clip, skeleton, prefix, 0.0);
            let now = side_rotation(clip, skeleton, prefix, frame);
            let d = (now * start.inverse()).normalize();
            out[side] = Quat::from_xyzw(d.x, -d.y, -d.z, d.w);
        }
        out
    }

    /// State-aware presentation sync: a built-in weapon arm's blade (`body_action == 221`,
    /// `am7020` Vendetta) plays its 40-frame `a00_006` attack clip from `BladePhase::Swing`
    /// entry and holds the last frame through the body recovery. This bypasses the ranged
    /// `Firing` sim phase (`on_fired`), so the swing is not delayed or stretched to 60 ticks.
    fn sync_state_blade(
        &mut self,
        state: &acvd_sim::weapons::WeaponArmState,
        blade: Option<&acvd_sim::motion::BladeAction>,
        body_sweep: Option<[Quat; 2]>,
        frames: f32,
    ) -> Vec<pose::TaeFired> {
        let body_blade = blade.is_some_and(|b| b.launch.body_action == 221);
        if body_blade {
            self.blade_side = blade.map_or(0, |b| b.launch.hand_idx.min(1));
        }
        // `a01_120/121` animate both `l_arm01..arm02` and `r_arm01..arm02`; the shared clip
        // already gives each side its own authored arc, so each `*_armwepunit_01` takes its own
        // side's delta (no L/R swap and no extra mirror). Hold the last sweep while the body
        // clip is still on screen after `BladeState` ends; only reset it once the body clip is
        // gone, so the rack follows the follow-through instead of snapping to identity.
        if let Some(sweep) = body_sweep {
            self.blade_sweep = sweep;
        } else {
            self.blade_sweep = [Quat::IDENTITY; 2];
        }
        self.blade_body = body_blade || body_sweep.is_some();
        let active = blade.is_some_and(|b| {
            b.launch.body_action == 221
                && matches!(
                    b.phase,
                    acvd_sim::motion::BladePhase::Swing | acvd_sim::motion::BladePhase::Recovery
                )
                && self.attack.is_some()
        });
        if active {
            let entering = !self.blade_attack;
            self.blade_attack = true;
            self.phase = WeaponArmPhase::Firing;
            let anim = self.base + 6;
            let len = self.active_clip().frames.max(1) as f32;
            if entering {
                self.blade_frame = 0.0;
                self.frame = 0.0;
                // Snapshot the attack clip's frame 0 pose. `a00_006` only moves the two
                // `*_armwepunit_07` hinges; its 50 static tracks are the authored Deployed
                // rack pose, so units 01..06 and the stowed-gun arm chain must hold this pose
                // for the whole swing instead of falling back to a fold/bind track.
                let base_clip = self.attack.as_ref().unwrap_or(&self.stowed);
                let base_frame = 0.0;
                self.blade_base = self
                    .joints
                    .iter()
                    .map(|&(_, bone)| self.sample_joint_at(base_clip, bone, base_frame))
                    .collect();
                self.tae_anim = Some(anim);
                self.tae_frame = 0.0;
                self.emit_tae(anim, 0.0, 0.0, len, false);
                return self.drain_tae_events();
            }
            let last = len - 1.0;
            self.blade_frame = (self.blade_frame + frames).min(last);
            self.frame = self.blade_frame;
            let prev = self.tae_frame;
            self.emit_tae(anim, prev, self.frame, len, false);
            self.tae_frame = self.frame;
            return self.drain_tae_events();
        }
        if self.blade_attack {
            self.blade_attack = false;
            self.tae_anim = None;
            self.tae_frame = 0.0;
            // Body recovery has finished: hold the authored deployed pose instead of
            // restarting the settle from frame 0.
            self.phase = WeaponArmPhase::Deployed;
            self.frame = self.deployed_end();
        }
        self.sync_state(state, frames)
    }

    /// True while this rig owns the main arm chain: deploying/deployed/ready/firing/stowing,
    /// including every phase of body blade action 221. `pose::animate` must skip these joints
    /// so the body slash clip cannot unfold a weapon arm's stowed-gun rack.
    fn owns_main_chain(&self) -> bool {
        self.phase != WeaponArmPhase::Stowed
    }

    fn sample_joint(&self, clip: &ani::Anim, bone: usize) -> Transform {
        self.sample_joint_at(clip, bone, self.frame)
    }

    fn sample_joint_at(&self, clip: &ani::Anim, bone: usize, frame: f32) -> Transform {
        let frame = frame.clamp(0.0, clip.frames.saturating_sub(1) as f32);
        let rest = self.skeleton.bones.get(bone).and_then(|b| b.rest.as_ref());
        let track = clip.bones.get(bone).map(|b| &b.track);
        let rotation = track
            .and_then(|t| t.rotation(frame))
            .or_else(|| rest.map(|r| ani::euler_quat(r.euler)))
            .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let translation = track
            .and_then(|t| t.translation(frame))
            .unwrap_or(rest.map(|r| r.translation).unwrap_or([0.0; 3]));
        let scale = track
            .and_then(|t| t.scale(frame))
            .unwrap_or(rest.map(|r| r.scale).unwrap_or([1.0; 3]));
        pose::to_transform(
            Vec3::from(translation),
            Quat::from_array(rotation),
            Vec3::from(scale),
        )
    }

    /// Folded weapon-unit bones (`*_armwepunit_*` / `*_armwepunitp_*`). These have no
    /// body-clip counterpart, so the stowed clip must keep writing them every frame.
    fn is_weapon_unit(&self, bone: usize) -> bool {
        self.skeleton
            .bones
            .get(bone)
            .and_then(|b| b.rest.as_ref())
            .is_some_and(|r| r.name.contains("_armwepunit"))
    }

    fn sample(&self) -> Vec<(Entity, Transform)> {
        let clip = self.active_clip();
        self.joints
            .iter()
            .map(|&(entity, bone)| (entity, self.sample_joint(clip, bone)))
            .collect()
    }

    /// Applies the sampled body arm sweep to the deployed assembly root. `*_armwepunit_01` is
    /// the common root of both the blade housing (02..07) and the folded stowed-gun chain
    /// (`armroot`/`arm01..armhand`), so one rotation swings the whole deployed Vendetta arm
    /// while `*_armhand` keeps its rack relation to unit 01.
    fn with_sweep(&self, bone: usize, mut transform: Transform) -> Transform {
        let name = self
            .skeleton
            .bones
            .get(bone)
            .and_then(|b| b.rest.as_ref())
            .map(|r| r.name.as_str())
            .unwrap_or("");
        if name.ends_with("_armwepunit_01") {
            // `blade_sweep` is indexed left 0 / right 1, matching `body_arm_sweep`'s
            // `["l", "r"]` order. Mapping `starts_with("l_")` straight to a bool would put
            // the left delta on the right arm and vice versa.
            let side = if name.starts_with("l_") { 0 } else { 1 };
            transform.rotation = self.blade_sweep[side] * transform.rotation;
        }
        transform
    }

    /// Transform `apply` writes for a part joint during the a00_006 attack: moving tracks come
    /// from the attack clip, static tracks from the captured deployed-end pose. Every non-root
    /// part bone is owned, so the body clip cannot unfold the stowed-gun rack while the torso
    /// carries the locked assembly.
    fn blade_joint_transform(&self, index: usize, bone: usize) -> Option<Transform> {
        if !self.blade_attack {
            return None;
        }
        let transform = self.attack.as_ref().map_or_else(
            || {
                self.blade_base
                    .get(index)
                    .copied()
                    .unwrap_or(Transform::IDENTITY)
            },
            |attack| {
                let animated = attack
                    .bones
                    .get(bone)
                    .is_some_and(|b| b.track.keys.len() > 1);
                if animated {
                    self.sample_joint_at(attack, bone, self.blade_frame)
                } else {
                    self.blade_base
                        .get(index)
                        .copied()
                        .unwrap_or_else(|| self.sample_joint_at(attack, bone, self.blade_frame))
                }
            },
        );
        Some(self.with_sweep(bone, transform))
    }

    /// Deployed rack pose of one part joint. `a00_006`'s frame 0 carries the authored pose in
    /// its 50 static tracks; fall back to `a00_001` f59 only for rigs without an attack clip.
    /// Used to keep the entire arm + stowed-gun rack locked while body action 221's body clip
    /// plays its normal hand-weapon arm tracks.
    fn deployed_joint(&self, bone: usize) -> Transform {
        if let Some(attack) = self.attack.as_ref() {
            return self.sample_joint_at(attack, bone, 0.0);
        }
        match self.deployed.as_ref() {
            Some(clip) => self.sample_joint_at(clip, bone, self.deployed_end()),
            None => self.sample_joint_at(&self.stowed, bone, 0.0),
        }
    }

    fn apply(&self, posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>) {
        let clip = self.active_clip();
        let stowed = self.phase == WeaponArmPhase::Stowed;
        if self.blade_attack {
            // Body action 221's a00_006 owns every non-root part bone: the static tracks hold
            // the Deployed rack (armroot/arm01..hand/armwepunit_01..06) and the moving tracks
            // slide l/r_armwepunit_07. The body clip only carries l_kata/r_kata and above.
            for (index, &(entity, bone)) in self.joints.iter().enumerate() {
                if let Some(transform) = self.blade_joint_transform(index, bone) {
                    if let Ok((mut current, _)) = posed.get_mut(entity) {
                        *current = transform;
                    }
                }
            }
            return;
        }
        if self.blade_body && !stowed {
            // Charge/dash: body action 221's body clip already animates the arm chain for a
            // hand weapon. The weapon-arm part clip owns its own skeleton, so hold the
            // authored Deployed pose and let the sampled body-clip shoulder sweep carry the
            // whole assembly.
            for &(entity, bone) in &self.joints {
                if let Ok((mut current, _)) = posed.get_mut(entity) {
                    *current = self.with_sweep(bone, self.deployed_joint(bone));
                }
            }
            return;
        }
        for &(entity, bone) in &self.joints {
            if stowed && !self.is_weapon_unit(bone) {
                continue;
            }
            if let Ok((mut current, _)) = posed.get_mut(entity) {
                *current = self.sample_joint(clip, bone);
            }
        }
    }
}

/// Plays the part-local TAE FX/SFX emitted by the weapon-arm rig. The 360 weapon object
/// creates its TAE player at `0x8289ac40` (from `0x8288e9f8`) and dispatches kinds at
/// `0x8289acd0`; weapon-arm deploy/stow timelines are `tae/ac/arm/own00<part>.tae` anims
/// `base+4`/`base+5` (e.g. `am7420` anim 4: FFX 4109 on 201/202 at f0, FFX 98 at f20,
/// kind-204 sound `[1,0x38]` -> `c00000056` at f0, more FFX at f173/f187/f270/f280/f283;
/// anim 5: FFX 98 and kind-204 `[1,0x39]` -> `c00000057` at f0). Kind 1 `[10/11,50]` is
/// a part-animation selector; the FEV weapon-arm cues are the kind-204 events.
fn play_weapon_arm_tae(
    events: &[pose::TaeFired],
    commands: &mut Commands,
    cues: &mut Cues,
    sources: &mut Assets<AudioSource>,
    points: &Query<(Entity, &EffectPoint, &GlobalTransform)>,
) {
    for ev in events {
        match ev {
            pose::TaeFired::Ffx {
                ffx_id,
                dummy_id,
                scale,
            } if *ffx_id > 0 => {
                let target = points
                    .iter()
                    .find(|(_, p, _)| p.column == "arms" && p.id == *dummy_id)
                    .or_else(|| points.iter().find(|(_, p, _)| p.id == *dummy_id));
                if let Some((entity, _, _)) = target {
                    commands.spawn((
                        Sfx::new(*ffx_id),
                        Transform::from_scale(Vec3::splat(*scale)),
                        Visibility::default(),
                        ChildOf(entity),
                    ));
                }
            }
            pose::TaeFired::Sound { cue } => {
                // The 360 TAE sound handler (`0x8284b690` -> `0x8284a040` ->
                // `0x82854060`) forwards only the event's bank/id/flags; it has no emitter
                // position argument. These part-TAE cues are 2D, so do not attenuate them
                // against the camera (that shortened/faded the deploy/stow servo sounds
                // whenever the moving arm point was far from the listener).
                sound::cue(commands, cues, sources, cue);
            }
            _ => {}
        }
    }
}

impl SniperStance {
    fn update(&mut self, want: Option<Hand>, motion: &mut Motion, disc: &Disc, pilot: &mut Pilot) {
        match want {
            Some(hand) => {
                let restart = self.phase == SniperPhase::Off
                    || self.phase == SniperPhase::Release
                    || self.hand != hand;
                if restart {
                    self.hand = hand;
                    match play_stance(hand, false, motion, disc, pilot) {
                        StancePlay::Upper => {
                            self.phase = SniperPhase::Engage;
                            pilot.body_held(false);
                        }
                        StancePlay::Full => {
                            self.phase = SniperPhase::Engage;
                            pilot.body_held(true);
                        }
                        StancePlay::None => {
                            self.phase = SniperPhase::Hold;
                            pilot.body_held(false);
                        }
                    }
                } else if self.phase == SniperPhase::Engage
                    && (motion.upper_finished() && (motion.upper.is_some() || motion.finished()))
                {
                    self.phase = SniperPhase::Hold;
                }
            }
            None => match self.phase {
                SniperPhase::Off => {}
                SniperPhase::Release
                    if motion.upper_finished() && (motion.upper.is_some() || motion.finished()) =>
                {
                    self.phase = SniperPhase::Off;
                    motion.clear_upper(0.15);
                    pilot.body_held(false);
                }
                SniperPhase::Release => {}
                SniperPhase::Engage | SniperPhase::Hold => {
                    match play_stance(self.hand, true, motion, disc, pilot) {
                        StancePlay::Upper => {
                            self.phase = SniperPhase::Release;
                            pilot.body_held(false);
                        }
                        StancePlay::Full => {
                            self.phase = SniperPhase::Release;
                            pilot.body_held(true);
                        }
                        StancePlay::None => {
                            self.phase = SniperPhase::Off;
                            motion.clear_upper(0.15);
                            pilot.body_held(false);
                        }
                    }
                }
            },
        }
    }

    /// The engage clip has reached its last frame, so a round may leave.
    fn allows(&self, hand: Hand) -> bool {
        self.phase == SniperPhase::Hold && self.hand == hand
    }
}

enum StancePlay {
    None,
    Upper,
    Full,
}

/// `sniper_ready_*` / `sniper_stow_*` in `sheets/ac_states.csv`.
/// Upper-body-only rows (`b_apply_lower == 0`) play on the upper-body layer so leg locomotion
/// continues uninterrupted.
fn play_stance(
    hand: Hand,
    release: bool,
    motion: &mut Motion,
    disc: &Disc,
    pilot: &Pilot,
) -> StancePlay {
    let state = match (hand, release) {
        (Hand::Right, false) => "sniper_ready_r",
        (Hand::Right, true) => "sniper_stow_r",
        (Hand::Left, false) => "sniper_ready_l",
        (Hand::Left, true) => "sniper_stow_l",
    };
    let Some(row) = ac_state(state, None).and_then(|s| find(PARAM_ACMOTION_BIN, s.row)) else {
        return StancePlay::None;
    };
    if row.data.b_apply_lower == 0 {
        if motion
            .play_upper(
                disc,
                row.data.anim_id,
                row.data.b_loop != 0,
                1.0,
                pilot.fade(row.data.interpolate_id),
                row.data.upper_priority.max(1),
            )
            .is_ok()
        {
            return StancePlay::Upper;
        }
    } else if motion
        .play(
            disc,
            row.data.anim_id,
            row.data.b_loop != 0,
            1.0,
            pilot.fade(row.data.interpolate_id),
        )
        .is_ok()
    {
        return StancePlay::Full;
    }
    StancePlay::None
}

impl WeaponAnims {
    /// The weapon that was in the hand and the one on the bay trade places. A purge retires
    /// the hand weapon instead of parking it on the rack.
    pub(crate) fn transfer(&mut self, hand: Hand, purge: bool) {
        for rig in &mut self.rigs {
            if rig.hand != hand || rig.retired {
                continue;
            }
            if purge && !rig.bay {
                rig.retired = true;
            } else {
                rig.bay = !rig.bay;
            }
        }
    }

    /// Loads hand and bay `a00` clips, the arm deploy clips on that side, and the rifle kick bones.
    pub fn load(
        &mut self,
        disc: &Disc,
        placement: &Placement,
        rig: &Rig,
        joints: &[Entity],
        leg_type: u8,
    ) {
        let arm = placement.column == "arms";
        let controls = if arm {
            vfs::open(disc, "param/jcondata.bin")
                .and_then(|d| jcon::read(&d))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if arm && part_field(placement.part as i64, 2, "is_weapon_arm") != 0.0 {
            // The weapon arm owns the arm chain while deployed, but the hand weapons are
            // still active while it is stowed. Hook the same `gun_$(LR)` shoulder/fire
            // controls so their raise, aim turn, and recoil apply to the main arm bones.
            for hand in [Hand::Right, Hand::Left] {
                self.note_recoil(hand, &controls, rig, joints);
            }
            self.weapon_arm = WeaponArmRig::load(disc, placement, rig, joints, leg_type);
            return;
        }
        let placed = placement_place(placement.column);
        let hands: &[Hand] = if arm {
            &[Hand::Right, Hand::Left]
        } else if let Some((hand, _)) = placed {
            match hand {
                Hand::Right => &[Hand::Right],
                Hand::Left => &[Hand::Left],
            }
        } else {
            return;
        };
        let bay = placed.is_some_and(|(_, bay)| bay);
        // `arm_l` and `arm_r` share one placement (assembly_slots.csv column `arms`).
        if arm {
            for &hand in hands {
                self.note_recoil(hand, &controls, rig, joints);
            }
        }
        let Some(binder) = anim_binder(placement.model.path) else {
            return;
        };
        let assets: Vec<_> = acvd_data::generated::assets::ALL
            .iter()
            .flat_map(|g| g.iter())
            .filter(|a| a.binder == binder && a.ext == ".ani")
            .collect();
        let Some(skeleton_asset) = assets.iter().find(|a| a.entry == ROLES[0]) else {
            return;
        };
        let Ok(bytes) = vfs::open(disc, &skeleton_asset.path()) else {
            return;
        };
        let Ok(skeleton) = ani::read(&bytes) else {
            return;
        };
        if skeleton.bones.iter().all(|b| b.rest.is_none()) {
            return;
        }
        let mut clips: [Option<ani::Anim>; 4] = [None, None, None, None];
        let mut frames = [0u32; 4];
        for (role, entry) in ROLES.iter().enumerate() {
            let Some(asset) = assets.iter().find(|a| a.entry == *entry) else {
                continue;
            };
            let Ok(bytes) = vfs::open(disc, &asset.path()) else {
                continue;
            };
            let Ok(clip) = ani::read(&bytes) else {
                continue;
            };
            if clip.bones.len() != skeleton.bones.len() || clip.frames == 0 {
                continue;
            }
            frames[role] = clip.frames;
            clips[role] = Some(clip);
        }
        if frames.iter().all(|&n| n == 0) {
            return;
        }
        for &hand in hands {
            let side = match hand {
                Hand::Right => "r_",
                Hand::Left => "l_",
            };
            let mut pairs = Vec::new();
            for (i, bone) in skeleton.bones.iter().enumerate() {
                let Some(name) = bone.rest.as_ref().map(|r| r.name.as_str()) else {
                    continue;
                };
                if arm && !name.starts_with(side) {
                    continue;
                }
                if let Some(b) = rig.bones.iter().position(|x| x.name == name) {
                    // The part root's local is the socket mount. A weapon clip's root sits at
                    // the origin, and writing it would pull the gun off the dummy.
                    if !arm && rig.bones[b].parent.is_none() {
                        continue;
                    }
                    if let Some(&entity) = joints.get(b) {
                        pairs.push((entity, i));
                    }
                }
            }
            if pairs.is_empty() && !arm && skeleton.bones.len() == rig.bones.len() {
                pairs = (0..rig.bones.len())
                    .filter(|i| rig.bones[*i].parent.is_some())
                    .filter_map(|i| joints.get(i).copied().map(|entity| (entity, i)))
                    .collect();
            }
            if pairs.is_empty() || (arm && frames[1] == 0) {
                continue;
            }
            // Hand-blade extension clips live beside `a00_000..003` in the hand part's binder.
            // The 360 selects them from the weapon's own TAE (`tae/ac/weapon/armunit/own<part>.tae`)
            // animation 4: kind-109 events carry `a00_<clip>.ani` in params[0]. The authored
            // timeline is f0/f5 charge extension and f105/f120 swing/reelback (hr0150/hr2810),
            // not a BladePhase -> binder-entry guess.
            let load_entry = |entry: &str| -> Option<ani::Anim> {
                let asset = assets.iter().find(|a| a.entry == entry)?;
                let clip = ani::read(&vfs::open(disc, &asset.path()).ok()?).ok()?;
                (clip.bones.len() == skeleton.bones.len() && clip.frames > 0).then_some(clip)
            };
            let mut blade_clips: [Option<ani::Anim>; 3] = [None, None, None];
            let mut blade_cues = Vec::new();
            let hand_tae = format!("tae/ac/weapon/armunit/own{:06}.tae", placement.part);
            if let Some(anim) = vfs::open(disc, &hand_tae)
                .ok()
                .and_then(|data| tae::read(&data).ok())
                .and_then(|t| {
                    t.animation(4).cloned().or_else(|| {
                        t.animations
                            .into_iter()
                            .filter(|a| a.events.iter().any(|e| e.kind == 109))
                            .max_by_key(|a| a.events.iter().filter(|e| e.kind == 109).count())
                    })
                })
            {
                let mut ids: Vec<u32> = Vec::new();
                for event in anim.events.iter().filter(|e| e.kind == 109) {
                    let Some(id) = event.param_u32(0) else {
                        continue;
                    };
                    if id >= 100 || blade_clips.iter().filter(|c| c.is_some()).count() >= 3 {
                        continue;
                    }
                    if ids.contains(&id) {
                        continue;
                    }
                    let Some(clip) = load_entry(&format!("a00_{id:03}.ani")) else {
                        continue;
                    };
                    let role = ids.len();
                    ids.push(id);
                    blade_clips[role] = Some(clip);
                    blade_cues.push(BladeCue {
                        start: event.start_frame as f32,
                        role,
                    });
                }
            }
            if blade_cues.is_empty() {
                // Fallback for alternates without a weapon TAE: the authored `_a` clip ids
                // proven by the binder names, used only to keep the old presentation alive.
                let blade_entries: [Option<&str>; 3] = match placement.part {
                    150 => [Some("a00_010.ani"), Some("a00_011.ani"), None],
                    2810 => [
                        Some("a00_020.ani"),
                        Some("a00_021.ani"),
                        Some("a00_022.ani"),
                    ],
                    _ => [None; 3],
                };
                blade_clips = blade_entries.map(|entry| entry.and_then(&load_entry));
                if blade_clips[0].is_some() {
                    blade_cues.push(BladeCue {
                        start: 0.0,
                        role: 0,
                    });
                    if blade_clips[1].is_some() {
                        blade_cues.push(BladeCue {
                            start: 120.0,
                            role: 1,
                        });
                    }
                }
            }
            let ready = arm
                || part_field(placement.part as i64, placement.category, "ready_position") != 0.0;
            let built = WeaponRig {
                hand,
                bay,
                retired: false,
                playback: Playback::new(ready, frames),
                body: arm,
                joints: pairs,
                skeleton: skeleton.clone(),
                clips: clips.clone(),
                blade_clips: blade_clips.clone(),
                blade_cues,
                blade_clock: 0.0,
                blade_active: false,
                blade_role: None,
                blade_frame: None,
                blade_applied: None,
                blade_prev: Vec::new(),
                blade_blend: 1.0,
            };
            if arm {
                self.arms.push(built);
            } else {
                self.rigs.push(built);
            }
        }
    }

    /// Kicking bones of this arm's `gun_$(LR)` and `sniper_$(LR)` controls. The kick axis is
    /// not a field; LockMinX/LockMaxX is the wide limit on `*_arm01`, so it is a local X rotation.
    fn note_recoil(
        &mut self,
        hand: Hand,
        controls: &[jcon::Control],
        rig: &Rig,
        joints: &[Entity],
    ) {
        let side = match hand {
            Hand::Right => "R",
            Hand::Left => "L",
        };
        for (sniper, prefix) in [(false, "gun_"), (true, "sniper_")] {
            let name = format!("{prefix}{side}");
            let Some(control) = controls.iter().find(|c| c.name == name) else {
                continue;
            };
            if !sniper {
                if let Some(object) = control.objects.iter().find(|o| o.bone.ends_with("_arm01")) {
                    let aim = &mut self.aim[hand as usize];
                    aim.shoulder = rig
                        .bones
                        .iter()
                        .position(|b| b.name == object.bone)
                        .and_then(|i| joints.get(i).copied());
                    aim.limit = object.lock[0][0].abs().max(object.lock[0][1].abs());
                }
            }
            for object in control
                .objects
                .iter()
                .filter(|o| o.react_ang != 0.0 && o.react_time > 0.0)
            {
                let Some(entity) = rig
                    .bones
                    .iter()
                    .position(|b| b.name == object.bone)
                    .and_then(|i| joints.get(i).copied())
                else {
                    continue;
                };
                self.recoil_bones.push(RecoilBone {
                    entity,
                    hand,
                    sniper,
                    kick: Kick::new(object.react_ang, object.react_delay, object.react_time),
                    base: Quat::IDENTITY,
                    written: None,
                });
            }
        }
    }

    fn kick(&mut self, hand: Hand, sniper: bool) {
        for bone in &mut self.recoil_bones {
            if bone.hand == hand && bone.sniper == sniper {
                bone.kick.trigger();
            }
        }
    }

    /// Plays the hand-blade `_a.bnd.dcx` extension timeline selected by the weapon TAE
    /// (`hr0150` f5/f105, `hr2810` f0/f120) on the weapon in `hand`.
    fn play_hand_blade(&mut self, hand: Hand, clock_frames: f32, frames: f32) {
        if let Some(rig) = self
            .rigs
            .iter_mut()
            .find(|r| r.hand == hand && !r.bay && !r.retired)
        {
            rig.play_blade(clock_frames, frames);
        }
    }

    /// Lets the last authored hand-blade clip finish after the body action ends instead of
    /// cutting it back to the stowed pose.
    fn finish_hand_blade(&mut self, hand: Hand, frames: f32) {
        for rig in &mut self.rigs {
            if rig.hand == hand {
                rig.finish_blade(frames);
            }
        }
    }

    /// 360 `0x8289db50` closes both hand-weapon slots through `0x82853660` when a weapon arm
    /// starts deploying; the close is only the hand weapon's own `a00_003` clip (no reparent or
    /// hide). Return the hands with their `a00_001` clip once the arm is fully stowed.
    fn sync_weapon_arm_hand_weapons(&mut self, engaged: bool, frames: f32) {
        if engaged {
            if !self.hand_stowed {
                self.hand_stowed = true;
                for rig in &mut self.rigs {
                    if !rig.bay && !rig.retired {
                        rig.fold_for_weapon_arm();
                    }
                }
            }
            for rig in &mut self.rigs {
                if !rig.bay && !rig.retired {
                    rig.playback.advance(frames);
                }
            }
        } else if self.hand_stowed {
            self.hand_stowed = false;
            for rig in &mut self.rigs {
                if !rig.bay && !rig.retired {
                    rig.open_after_weapon_arm();
                }
            }
        }
    }

    /// Drops every dynamic hand-aim/recoil value without touching the loaded shoulder/limit
    /// configuration. Called while the built-in weapon arm owns the main arm chain.
    fn clear_hand_aim(&mut self) {
        for aim in &mut self.aim {
            aim.release();
        }
        for bone in &mut self.recoil_bones {
            bone.kick.reset();
            bone.written = None;
        }
    }

    fn apply_recoil(
        &mut self,
        frames: f32,
        // A bay shift's arm overlay owns that hand's bones, so its aim and kick wait.
        skip: [bool; 2],
        posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
    ) {
        for bone in &mut self.recoil_bones {
            let angle = bone.kick.step(frames);
            if skip[bone.hand as usize] {
                continue;
            }
            let Ok((mut transform, _)) = posed.get_mut(bone.entity) else {
                continue;
            };
            bone.rebase(&transform);
            let aim = &mut self.aim[bone.hand as usize];
            let turn = if aim.shoulder == Some(bone.entity) && aim.sniper == bone.sniper {
                aim.turn(bone.base)
            } else {
                aim.err = 0.0;
                aim.turn_deg = 0.0;
                Quat::IDENTITY
            };
            bone.write(&mut transform, angle, turn);
        }
    }

    pub fn joints(&self) -> impl Iterator<Item = Entity> + '_ {
        self.rigs
            .iter()
            .chain(&self.arms)
            .flat_map(|r| r.joints.iter().map(|(entity, _)| *entity))
            .chain(
                self.weapon_arm
                    .iter()
                    .flat_map(|r| r.joints.iter().map(|(entity, _)| *entity)),
            )
            .chain(self.recoil_bones.iter().map(|b| b.entity))
    }

    /// True while the weapon-arm rig owns the main arm chain (deploy/deployed/stow, or
    /// body blade action 221). `pose::animate` must skip these joints.
    pub(crate) fn weapon_arm_owns_chain(&self) -> bool {
        self.weapon_arm
            .as_ref()
            .is_some_and(WeaponArmRig::owns_main_chain)
    }

    /// Whether `entity` is one of the weapon-arm rig's posed joints.
    pub(crate) fn is_weapon_arm_joint(&self, entity: Entity) -> bool {
        self.weapon_arm
            .as_ref()
            .is_some_and(|wa| wa.joints.iter().any(|(e, _)| *e == entity))
    }

    pub(crate) fn trigger_kick(&mut self, hand: Hand, sniper: bool) {
        self.kick(hand, sniper);
    }

    pub(crate) fn update_sniper(
        &mut self,
        want: Option<Hand>,
        motion: &mut Motion,
        disc: &Disc,
        pilot: &mut Pilot,
    ) {
        self.sniper.update(want, motion, disc, pilot);
    }

    pub(crate) fn sniper_allows(&self, hand: Hand) -> bool {
        self.sniper.allows(hand)
    }

    /// Steps hand weapon, shoulder pod (`am*_a`), weapon-arm, and recoil animations during
    /// Garage View Mode action testing (`360 0x825cdf88` / `0x825cdd00`).
    pub(crate) fn step_garage_view(
        &mut self,
        want_hand: [bool; 2],
        fire_hand: [bool; 2],
        want_shoulder: bool,
        weapon_arm: bool,
        frames: f32,
        posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
    ) {
        if weapon_arm {
            if let Some(wa) = self.weapon_arm.as_mut() {
                let want = want_hand[0] || want_hand[1];
                let fired = fire_hand[0] || fire_hand[1];
                wa.tick(want, want, fired, frames);
                wa.apply(posed);
            }
            self.apply_recoil(frames, [false, false], posed);
            return;
        }
        for (i, hand) in [Hand::Right, Hand::Left].into_iter().enumerate() {
            let deploy = if let Some(rig) = self
                .rigs
                .iter_mut()
                .find(|r| r.hand == hand && !r.bay && !r.retired)
            {
                rig.playback.tick(want_hand[i], fire_hand[i], frames);
                rig.apply(posed);
                rig.playback.deploys()
            } else {
                false
            };
            if let Some(arm) = self.arms.iter_mut().find(|r| r.hand == hand) {
                arm.playback.tick(want_shoulder || deploy, false, frames);
                arm.apply(posed);
            }
        }
        self.apply_recoil(frames, [false, false], posed);
    }

    /// Resets all weapon, shoulder-pod, weapon-arm, and recoil animations back to their stowed
    /// rest pose (used when pressing Idle or leaving Garage View Mode).
    pub(crate) fn reset_garage_view(
        &mut self,
        posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
    ) {
        for rig in &mut self.rigs {
            rig.playback.phase = Phase::Stowed;
            rig.playback.role = 0;
            rig.playback.frame = 0.0;
            rig.apply(posed);
        }
        for arm in &mut self.arms {
            arm.playback.phase = Phase::Stowed;
            arm.playback.role = 0;
            arm.playback.frame = 0.0;
            arm.apply(posed);
        }
        if let Some(wa) = self.weapon_arm.as_mut() {
            wa.phase = WeaponArmPhase::Stowed;
            wa.frame = 0.0;
            wa.accum = 0.0;
            wa.apply(posed);
        }
        for aim in &mut self.aim {
            aim.hold = 0.0;
            aim.weight = 0.0;
            aim.frame = None;
            aim.err = 0.0;
            aim.turn_deg = 0.0;
        }
        for bone in &mut self.recoil_bones {
            bone.kick.clock = None;
            bone.kick.ramping = false;
            bone.kick.shown = 0.0;
            bone.kick.from = 0.0;
            bone.kick.progress = 1.0;
            if let Ok((mut tf, _)) = posed.get_mut(bone.entity) {
                if bone.written == Some(tf.rotation) {
                    tf.rotation = bone.base;
                }
            }
            bone.written = None;
        }
        self.sniper = SniperStance::default();
    }

    /// One-shot cues authored on the equipped weapon arm's deploy and stow TAE timelines
    /// (`a00_{base+4}` / `a00_{base+5}`), for first-use sample preloading.
    pub(crate) fn transition_cues(&self) -> Vec<String> {
        let Some(wa) = self.weapon_arm.as_ref() else {
            return Vec::new();
        };
        let Some(tae) = wa.tae.as_ref() else {
            return Vec::new();
        };
        [wa.base + 4, wa.base + 5]
            .into_iter()
            .filter_map(|id| tae.animation(id))
            .flat_map(|anim| anim.events.iter())
            .filter_map(|ev| {
                ev.as_sound()
                    .and_then(|(cat, id)| tae::Event::format_cue(cat, id))
            })
            .collect()
    }

    /// Stowed pose, applied once at spawn so the first frame is not the bind pose.
    pub fn rest_pose(&self) -> Vec<(Entity, Transform)> {
        self.rigs
            .iter()
            .flat_map(WeaponRig::sample)
            .chain(self.weapon_arm.iter().flat_map(WeaponArmRig::sample))
            .collect()
    }
}

/// Logs each hand's arm-raise state during a `--shot` run, so the raise can be traced
/// (`SHOT aim r=(hold=.. weight=.. err=..)`).
pub(crate) fn probe_shot(
    shot: Option<Res<acvd_render::app::Shot>>,
    anims: Option<Res<WeaponAnims>>,
) {
    let Some(shot) = shot else {
        return;
    };
    let Some(anims) = anims else {
        return;
    };
    let path = &shot.path;
    let side = |a: &ArmAim| {
        let ctrl = find(PARAM_ARMWEAPONAIMINFO_BIN, u32::from(a.aim_data_id))
            .map_or("", |row| row.data.equip_joint_ctrl_name);
        format!(
            "shoulder={} sniper={} aim_data={} ctrl={} hold={:.0} weight={:.2} frame={} limit={:.0} turn={:.1} err={:.1} aim_y={:.2}",
            a.shoulder.is_some() as u8,
            a.sniper as u8,
            a.aim_data_id,
            ctrl,
            a.hold,
            a.weight,
            a.frame.is_some() as u8,
            a.limit,
            a.turn_deg,
            a.err,
            a.frame.map_or(0.0, |f| f.aim.y)
        )
    };
    // One string per call: probes on other threads write stderr concurrently.
    let line = format!(
        "SHOT {} aim r=({}) l=({})",
        path.display(),
        side(&anims.aim[0]),
        side(&anims.aim[1])
    );
    eprintln!("{line}");
}

/// True when any key's rotation or translation differs from the first key.
fn track_moves(track: &ani::Track) -> bool {
    let Some(first) = track.keys.first() else {
        return false;
    };
    track.keys.iter().skip(1).any(|key| {
        key.rotation
            .iter()
            .zip(first.rotation)
            .any(|(a, b)| (a - b).abs() > 1.0e-4)
            || match (key.translation, first.translation) {
                (Some(a), Some(b)) => a[0].iter().zip(b[0]).any(|(x, y)| (x - y).abs() > 1.0e-4),
                _ => false,
            }
    })
}

impl RecoilBone {
    /// Writes the pose's own rotation turned by `angle` degrees about local X.
    #[cfg(test)]
    fn rest_on(&mut self, transform: &mut Transform, angle: f32) {
        self.rebase(transform);
        self.write(transform, angle, Quat::IDENTITY);
    }

    /// Takes the clip's rotation as the base unless the joint still holds our last write.
    fn rebase(&mut self, transform: &Transform) {
        if self.written != Some(transform.rotation) {
            self.base = transform.rotation;
        }
    }

    /// `turn` is a parent-space rotation applied before the base (the arm aim).
    fn write(&mut self, transform: &mut Transform, angle: f32, turn: Quat) {
        let idle = angle == 0.0 && turn == Quat::IDENTITY;
        if idle && self.written.is_none() {
            return;
        }
        transform.rotation = turn * self.base * Quat::from_rotation_x(angle.to_radians());
        self.written = (!idle).then_some(transform.rotation);
    }
}

impl ArmAim {
    /// Drops the held aim and any resolved turn, but keeps the loaded shoulder/limit/sniper.
    fn release(&mut self) {
        self.hold = 0.0;
        self.weight = 0.0;
        self.frame = None;
        self.err = 0.0;
        self.turn_deg = 0.0;
    }

    /// Advances `frames` 60 Hz frames; `want` is fire held on this side this frame.
    fn step(&mut self, want: bool, frames: f32) {
        self.hold = if want {
            AIM_HOLD
        } else {
            (self.hold - frames).max(0.0)
        };
        self.weight = if self.hold > 0.0 {
            (self.weight + frames / AIM_RAISE).min(1.0)
        } else {
            (self.weight - frames / AIM_LOWER).max(0.0)
        };
    }

    /// Parent-space turn of the shoulder whose unaimed rotation is `base`, bringing the barrel
    /// toward `aim`, scaled by the weight and clamped to the joint's LockMin/MaxX.
    fn turn(&mut self, base: Quat) -> Quat {
        self.err = 0.0;
        self.turn_deg = 0.0;
        let Some(frame) = self.frame.filter(|_| self.weight > 0.0) else {
            return Quat::IDENTITY;
        };
        let barrel = (frame.parent * base * frame.barrel).normalize_or_zero();
        if barrel == Vec3::ZERO {
            return Quat::IDENTITY;
        }
        let full = Quat::from_rotation_arc(barrel, frame.aim);
        let limit = self.limit.to_radians();
        let full = if full.angle_between(Quat::IDENTITY) > limit {
            Quat::IDENTITY.slerp(full, limit / full.angle_between(Quat::IDENTITY))
        } else {
            full
        };
        let world = Quat::IDENTITY.slerp(full, self.weight);
        self.err = (world * barrel).angle_between(frame.aim).to_degrees();
        let turn = frame.parent.inverse() * world * frame.parent;
        self.turn_deg = turn.angle_between(Quat::IDENTITY).to_degrees();
        turn
    }
}

impl Kick {
    fn new(angle: f32, delay: f32, time: f32) -> Self {
        Self {
            angle,
            delay,
            time,
            clock: None,
            ramping: false,
            shown: 0.0,
            from: 0.0,
            blend: KICK_RETURN,
            progress: KICK_RETURN,
        }
    }

    fn trigger(&mut self) {
        self.clock = Some(0.0);
        self.ramping = false;
    }

    /// Stops the kick and forgets its shown angle while another rig owns the joint.
    fn reset(&mut self) {
        self.clock = None;
        self.ramping = false;
        self.shown = 0.0;
        self.from = 0.0;
        self.blend = KICK_RETURN;
        self.progress = KICK_RETURN;
    }

    fn ease(&mut self, frames: f32) {
        (self.from, self.blend, self.progress) = (self.shown, frames, 0.0);
    }

    /// Advances `frames` 60 Hz frames; returns the degrees the joint is turned now.
    fn step(&mut self, frames: f32) -> f32 {
        let mut target = 0.0;
        if let Some(clock) = self.clock {
            if clock >= self.delay {
                if !self.ramping {
                    self.ramping = true;
                    self.ease(self.time);
                }
                target = self.angle * ((clock - self.delay) / self.time).min(1.0);
            }
        }
        let t = if self.blend > 0.0 {
            (self.progress / self.blend).min(1.0)
        } else {
            1.0
        };
        self.shown = self.from + (target - self.from) * t;
        self.progress += frames;
        if let Some(clock) = self.clock.map(|c| c + frames) {
            self.clock = Some(clock);
            if clock > self.delay + self.time {
                self.clock = None;
                self.ramping = false;
                self.ease(KICK_RETURN);
            }
        }
        self.shown
    }
}

impl WeaponRig {
    /// Selects the authored hand-blade clip for the current weapon TAE clock. The cue list
    /// comes from the 360 kind-109 events (params[0] = `a00_<clip>.ani` id): no phase or binder
    /// entry is inferred.
    fn update_blade_cue(&mut self) {
        let Some(cue) = self
            .blade_cues
            .iter()
            .rev()
            .find(|cue| cue.start <= self.blade_clock + 1e-4)
            .copied()
        else {
            self.blade_role = None;
            self.blade_frame = None;
            return;
        };
        let Some(clip) = self.blade_clips[cue.role].as_ref() else {
            self.blade_role = None;
            self.blade_frame = None;
            return;
        };
        let last = clip.frames.saturating_sub(1) as f32;
        self.blade_role = Some(cue.role);
        self.blade_frame = Some((self.blade_clock - cue.start).clamp(0.0, last));
    }

    /// Starts/advances the authored hand-blade extension timeline. `clock_frames` is the
    /// body blade action clock (`BladeAction::anim_timer` * 60), so the weapon clip switches
    /// at the TAE's own frames: hr0150 `a00_010`@f5 -> `a00_011`@f105, hr2810
    /// `a00_020`@f0 -> `a00_021`@f120. Clips advance at one frame per 60 Hz tick
    /// (`0x82852408` -> `0x8289a928`) and are never chopped at a BladePhase boundary.
    fn play_blade(&mut self, clock_frames: f32, _frames: f32) {
        self.blade_active = true;
        self.blade_clock = clock_frames;
        self.update_blade_cue();
    }

    /// Keeps the last authored clip playing after the body blade action ends, so its
    /// extension/retraction frames are not cut by `BladeState` ending first. Returns true
    /// once the weapon sub-rig has finished and the normal stow/deploy pose may resume.
    fn finish_blade(&mut self, frames: f32) {
        if !self.blade_active && self.blade_role.is_none() {
            return;
        }
        self.blade_active = false;
        let Some(role) = self.blade_role else { return };
        let Some(clip) = self.blade_clips[role].as_ref() else {
            self.blade_role = None;
            self.blade_frame = None;
            return;
        };
        let last = clip.frames.saturating_sub(1) as f32;
        let next = self.blade_frame.unwrap_or(0.0) + frames;
        if next + 1e-4 >= last {
            self.blade_role = None;
            self.blade_frame = None;
        } else {
            self.blade_frame = Some(next);
        }
    }

    fn active(&self) -> Option<(&ani::Anim, f32)> {
        if let (Some(role), Some(frame)) = (self.blade_role, self.blade_frame) {
            if let Some(clip) = self.blade_clips[role].as_ref() {
                return Some((clip, frame.min(clip.frames.saturating_sub(1) as f32)));
            }
        }
        self.clips[self.playback.role]
            .as_ref()
            .map(|clip| (clip, self.playback.frame))
    }

    fn apply(&self, posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>) {
        self.write(posed, None, 1.0);
    }

    /// Writes the current pose while blending over a clip/pose switch. Blade clips commonly
    /// start or end on a different local pose (e.g. hr0150 a00_010 end to a00_011 f0 is 1.23 m,
    /// hr2810 a00_021 end to a00_022 f0 is 179 deg on the blade), so a hard cut snapped the
    /// part every phase boundary. Four 60 Hz ticks of local-transform blending removes it.
    fn apply_animated(
        &mut self,
        posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
        frames: f32,
    ) {
        if self.blade_role != self.blade_applied {
            self.blade_prev.clear();
            for &(entity, _) in &self.joints {
                let transform = posed
                    .get_mut(entity)
                    .map_or(Transform::IDENTITY, |(t, _)| *t);
                self.blade_prev.push(transform);
            }
            self.blade_applied = self.blade_role;
            self.blade_blend = 0.0;
        }
        let step = (frames * 0.25).clamp(0.05, 1.0);
        let w = if self.blade_prev.is_empty() {
            1.0
        } else {
            (self.blade_blend + step).min(1.0)
        };
        if w < 1.0 {
            let prev = std::mem::take(&mut self.blade_prev);
            self.write(posed, Some(prev.as_slice()), w);
            self.blade_prev = prev;
        } else {
            self.write(posed, None, 1.0);
            self.blade_prev.clear();
        }
        self.blade_blend = w;
    }

    fn write(
        &self,
        posed: &mut Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
        previous: Option<&[Transform]>,
        weight: f32,
    ) {
        if self.body && self.playback.phase == Phase::Stowed && self.blade_role.is_none() {
            return;
        }
        let Some((clip, frame)) = self.active() else {
            return;
        };
        for (joint, &(entity, bone)) in self.joints.iter().enumerate() {
            let Ok((mut current, driven)) = posed.get_mut(entity) else {
                continue;
            };
            if driven.is_some() && !self.body {
                continue;
            }
            let rest = self.skeleton.bones.get(bone).and_then(|b| b.rest.as_ref());
            let track = clip.bones.get(bone).map(|b| &b.track);
            // Arm binders key every bone, but `r_arm*` / `l_arm*` are two identical identity
            // keys. Writing those plants the limb on the bind and erases the body stance
            // (acmotion 78 moves `r_arm01`). Only a track that changes, the shoulder pads, applies.
            if self.body && track.is_none_or(|t| !track_moves(t)) {
                continue;
            }
            let rotation = track
                .and_then(|t| t.rotation(frame))
                .or_else(|| rest.map(|r| ani::euler_quat(r.euler)))
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let raw = track
                .and_then(|t| t.translation(frame))
                .unwrap_or(rest.map(|r| r.translation).unwrap_or([0.0; 3]));
            let translation = match driven.filter(|_| self.body) {
                Some(d) => {
                    let rest_t = rest.map(|r| Vec3::from(r.translation)).unwrap_or(d.bind);
                    d.bind + (Vec3::from(raw) - rest_t)
                }
                None => Vec3::from(raw),
            };
            let scale = track
                .and_then(|t| t.scale(frame))
                .unwrap_or(rest.map(|r| r.scale).unwrap_or([1.0; 3]));
            let target =
                pose::to_transform(translation, Quat::from_array(rotation), Vec3::from(scale));
            *current = match previous.and_then(|p| p.get(joint)) {
                Some(prev) if weight < 1.0 => Transform {
                    translation: prev.translation.lerp(target.translation, weight),
                    rotation: prev.rotation.slerp(target.rotation, weight),
                    scale: prev.scale.lerp(target.scale, weight),
                },
                _ => target,
            };
        }
    }

    /// Fold the hand weapon into its authored `a00_003` stow pose, as the 360 close does.
    fn fold_for_weapon_arm(&mut self) {
        if self.playback.has(3) {
            self.playback.phase = Phase::Stow;
            self.playback.play(3);
        } else if self.playback.has(0) {
            self.playback.hold(0, 0.0);
        }
    }

    /// Re-open the hand weapon with its authored `a00_001` deploy pose after the arm stows.
    fn open_after_weapon_arm(&mut self) {
        if self.playback.has(1) {
            self.playback.phase = Phase::Deploy;
            self.playback.play(1);
        } else if self.playback.has(0) {
            self.playback.hold(0, 0.0);
        }
    }

    fn sample(&self) -> Vec<(Entity, Transform)> {
        let Some((clip, frame)) = self.active() else {
            return Vec::new();
        };
        self.joints
            .iter()
            .map(|&(entity, bone)| {
                let rest = self.skeleton.bones.get(bone).and_then(|b| b.rest.as_ref());
                let track = clip.bones.get(bone).map(|b| &b.track);
                let rotation = track
                    .and_then(|t| t.rotation(frame))
                    .or_else(|| rest.map(|r| ani::euler_quat(r.euler)))
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let translation = track
                    .and_then(|t| t.translation(frame))
                    .unwrap_or(rest.map(|r| r.translation).unwrap_or([0.0; 3]));
                let scale = track
                    .and_then(|t| t.scale(frame))
                    .unwrap_or(rest.map(|r| r.scale).unwrap_or([1.0; 3]));
                (
                    entity,
                    pose::to_transform(
                        Vec3::from(translation),
                        Quat::from_array(rotation),
                        Vec3::from(scale),
                    ),
                )
            })
            .collect()
    }
}

/// Which hands a placement carries. The two arm slots share the `arms` column.
/// `(hand, on the bay rack)`.
fn placement_place(column: &str) -> Option<(Hand, bool)> {
    match column {
        "armwep_r" => Some((Hand::Right, false)),
        "armwep_l" => Some((Hand::Left, false)),
        "hanger_r" => Some((Hand::Right, true)),
        "hanger_l" => Some((Hand::Left, true)),
        _ => None,
    }
}

/// `hr2230_m.bnd.dcx` -> `hr2230_a.bnd.dcx`.
fn anim_binder(model: &str) -> Option<String> {
    let binder = model.split('|').next()?;
    let (stem, rest) = binder.rsplit_once("_m.bnd")?;
    Some(format!("{stem}_a.bnd{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_rifle_is_rigid() {
        let g = gun(1720);
        assert_eq!(
            g.kind,
            Kind::Rigid,
            "part 1720 bullet_id should be rigid 10002"
        );
        assert_eq!(g.magazine, 350);
        assert_eq!(g.remaining, 350);
        assert_eq!(g.init_speed, 391.0);
        assert_eq!(g.reload_time, 30.0);
        assert_eq!(g.damage_power, 1158.0);
        assert_eq!(g.damage_recoil, 628.0);
        assert_eq!(
            g.decay,
            RangeDecay {
                no_decay_range: 153.0,
                damp_range: 525.0,
                guarantee_rate: 50.0,
                min_power_rate: 50.0,
            }
        );
        assert!(
            !g.sniper && !g.stance,
            "the starter rifle uses the gun kick, not the ready stance"
        );
    }

    #[test]
    fn map_hit_fx_uses_map_column_per_surface() {
        // 360 `0x829ee2c8`: switch on HMD material id (`0x82b9da38`, table `0x8371d460`)
        // returns the row's `(bullet, map)` pair; the map half is the second `lhz`
        // (`stone2` +0x02, `water2` +0x06, ... `bog2` +0x46).
        let row = find(PARAM_BULLETHITSFXPARAM_BIN, 1).unwrap();
        let d = &row.data;
        let cases = [
            (GroundSurface::Stone, d.stone2),
            (GroundSurface::Water, d.water2),
            (GroundSurface::Glass, d.glass2),
            (GroundSurface::Concrete, d.concrete2),
            (GroundSurface::Ice, d.ice2),
            (GroundSurface::Sand, d.sand2),
            (GroundSurface::Iron, d.iron2),
            (GroundSurface::Clay, d.clay2),
            (GroundSurface::Snow, d.snow2),
            (GroundSurface::Bog, d.bog2),
            (GroundSurface::BottomWater, d.bottom_water2),
            (GroundSurface::Building, d.building2),
            (GroundSurface::Spark, d.spark2),
            (GroundSurface::Default, d.default2),
        ];
        for (surface, expected) in cases {
            let want = i32::from(expected);
            let want = if want > 0 { want } else { 777 };
            assert_eq!(map_hit_fx(Some(d), surface, 777), want, "{surface:?}");
        }
        assert_eq!(map_hit_fx(None, GroundSurface::Stone, 777), 777);
    }

    #[test]
    fn target_hit_fx_and_se_use_the_bullet_pair_column() {
        // `0x829ee2c8` returns the `(弾, マップ)` pair; target hits use the first half through
        // `0x8298a4f8` (FX `0x82b88a78`, cue `0x82b47758`). The rewrite maps its effective/
        // ricochet split to the `virtual` (id 12, `ac_hi_damage`) and AC body (id 11,
        // `dry_ac_low_damage`) materials.
        let fx = find(PARAM_BULLETHITSFXPARAM_BIN, 1).unwrap();
        let d = &fx.data;
        assert_eq!(
            target_hit_fx(Some(d), HmdMaterial::AcDry, 777),
            i32::from(d.dry_ac_low_damage)
        );
        assert_eq!(
            target_hit_fx(Some(d), HmdMaterial::AcHi, 777),
            i32::from(d.ac_hi_damage)
        );
        let wet = i32::from(d.wet_ac_low_damage);
        assert_eq!(
            target_hit_fx(Some(d), HmdMaterial::AcWet, 777),
            if wet > 0 { wet } else { 777 }
        );
        assert_eq!(target_hit_fx(None, HmdMaterial::AcDry, 777), 777);

        let se = find(PARAM_BULLETHITSEPARAM_BIN, 1).unwrap();
        let s = &se.data;
        let row = HitSe {
            low: s.dry_ac_low_damage,
            hi: s.ac_hi_damage,
            row: Some(s),
        };
        assert_eq!(
            target_hit_se(row, HmdMaterial::AcDry, true),
            s.dry_ac_low_damage
        );
        assert_eq!(target_hit_se(row, HmdMaterial::AcHi, false), s.ac_hi_damage);
        assert_eq!(
            target_hit_se(
                HitSe {
                    low: 7,
                    hi: 8,
                    row: None
                },
                HmdMaterial::AcHi,
                true
            ),
            8
        );
        assert_eq!(map_hit_se(row, GroundSurface::Building), s.building2);
        assert_eq!(map_hit_se(row, GroundSurface::Spark), s.spark2);
    }

    #[test]
    fn range_decay_matches_two_segment_curve() {
        // Starter rifle 1720: 100% up to 153 m, linear to 50% at 525 m, 50% to 2000 m.
        let rifle = gun(1720);
        assert_eq!(rifle.decay.multiplier(0.0), 1.0);
        assert_eq!(rifle.decay.multiplier(153.0), 1.0);
        assert!((rifle.decay.multiplier(339.0) - 0.75).abs() < 1e-6);
        assert!((rifle.decay.multiplier(525.0) - 0.50).abs() < 1e-6);
        assert!((rifle.decay.multiplier(2000.0) - 0.50).abs() < 1e-6);
        assert_eq!(rifle.damage_at(153.0), (1158.0, 628.0));
        assert_eq!(rifle.damage_at(525.0), (579.0, 314.0));

        // Pulse machine gun 920: 100% up to 81 m, 70% at 225 m, linear to 10% at 2000 m.
        let pmg = gun(920);
        assert_eq!(pmg.decay.multiplier(81.0), 1.0);
        assert!((pmg.decay.multiplier(153.0) - 0.85).abs() < 1e-6);
        assert!((pmg.decay.multiplier(225.0) - 0.70).abs() < 1e-6);
        assert!((pmg.decay.multiplier(1112.5) - 0.40).abs() < 1e-6);
        assert!((pmg.decay.multiplier(2000.0) - 0.10).abs() < 1e-6);
        assert!((pmg.decay.multiplier(2500.0) - 0.10).abs() < 1e-6);
    }

    #[test]
    fn projectile_units_and_stall() {
        let dt = 1.0 / TICK_RATE;
        // Rigid bullet (1720 -> row 10002): init_speed = 391 m/s, gravity = 1.0 m/s per tick.
        let rifle = gun(1720);
        let mut shot = Projectile::from_gun(&rifle, Vec3::NEG_Z);
        assert_eq!(shot.velocity, Vec3::new(0.0, 0.0, -391.0));
        assert_eq!(shot.effective_damage(), (1158.0, 628.0));
        let first = shot.step(dt).expect("in flight");
        // After 1 tick: v_y = -1.0 m/s, v_z = -391.0 m/s (air_cp = 0 before damp_range).
        assert!((shot.velocity.y - (-1.0)).abs() < 1e-5);
        assert!((shot.velocity.z - (-391.0)).abs() < 1e-5);
        assert!((first.z - (-391.0 / 60.0)).abs() < 1e-5);

        // Energy bullet (920 -> row 10006): init_speed = 422 m/s, damp_range = 225 m,
        // stall_to_vanish_frame = 5.
        let pmg = gun(920);
        let mut en = Projectile::from_gun(&pmg, Vec3::NEG_Z);
        assert_eq!(en.velocity, Vec3::new(0.0, 0.0, -422.0));
        let mut ticks = 0usize;
        while en.step(dt).is_some() {
            ticks += 1;
        }
        // 225 m at 422 m/s (7.033 m/tick) crosses damp_range on tick 32 (225.07 m), then
        // ticks 33..=37 accumulate stall_frames 1..=5 and tick 38 (stall_frames = 6 > 5) vanishes.
        assert_eq!(ticks, 37, "energy round vanishes 5 ticks after damp_range");
    }

    #[test]
    fn lightweight_sniper_rifle_does_not_take_a_stance() {
        let g = gun(2410);
        assert!(
            !g.stance && g.sniper,
            "a sniper rifle fires without the ready stance and kicks with sniper_$(LR)"
        );
        assert_eq!(part_field(2410, 10, "weapon_kind"), 5.0);
        assert_eq!(part_field(2410, 10, "ready_position"), 0.0);
    }

    #[test]
    fn ready_weapons_use_the_body_stance() {
        for id in [2010, 2230, 2610] {
            assert!(gun(id).stance, "part {id} is a ready weapon");
            assert_eq!(part_field(id, 10, "ready_position"), 1.0);
        }
        assert!(!gun(2410).stance, "a sniper rifle is not a ready weapon");
        assert_eq!(ac_state("sniper_ready_r", None).map(|s| s.row), Some(93));
        assert_eq!(ac_state("sniper_stow_l", None).map(|s| s.row), Some(96));
    }

    #[test]
    fn gun_kick_waits_ramps_and_settles() {
        // gun_R r_arm01: ReactAng -10, ReactDelay 5, ReactTime 6.
        let mut kick = Kick::new(-10.0, 5.0, 6.0);
        assert_eq!(kick.step(1.0), 0.0, "idle joint is untouched");
        kick.trigger();
        let frames: Vec<f32> = (0..60).map(|_| kick.step(1.0)).collect();
        assert!(
            frames[..5].iter().all(|&a| a == 0.0),
            "nothing before ReactDelay"
        );
        let (peak_at, peak) = frames
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        assert!(
            (peak + 10.0).abs() < 1e-4 && (10..=12).contains(&peak_at),
            "{frames:?}"
        );
        assert!(
            frames[peak_at + 15] > -6.0 && frames[peak_at + 15] < -4.0,
            "halfway back"
        );
        assert_eq!(
            frames[59], 0.0,
            "settled {KICK_RETURN} frames after the kick"
        );
    }

    #[test]
    fn spammed_kick_on_an_unkeyed_joint_does_not_stack() {
        let mut bone = RecoilBone {
            entity: Entity::PLACEHOLDER,
            hand: Hand::Right,
            sniper: false,
            kick: Kick::new(-10.0, 5.0, 6.0),
            base: Quat::IDENTITY,
            written: None,
        };
        let pose = Quat::from_rotation_y(0.3);
        let mut transform = Transform::from_rotation(pose);
        for frame in 0..300 {
            if frame % 3 == 0 {
                bone.kick.trigger();
            }
            let angle = bone.kick.step(1.0);
            bone.rest_on(&mut transform, angle);
            let off = pose.inverse() * transform.rotation;
            assert!(
                off.angle_between(Quat::IDENTITY).to_degrees() <= 10.01,
                "frame {frame}"
            );
        }
        for _ in 0..60 {
            let angle = bone.kick.step(1.0);
            bone.rest_on(&mut transform, angle);
        }
        assert!(
            transform.rotation.angle_between(pose) < 1e-4,
            "returns to the pose"
        );
    }

    #[test]
    fn arm_raises_on_fire_holds_then_lowers() {
        let mut arm = ArmAim::default();
        arm.step(true, 5.0);
        assert!(
            (arm.weight - 0.5).abs() < 1e-4,
            "half raised after 5 of {AIM_RAISE} frames"
        );
        arm.step(true, 5.0);
        assert_eq!(arm.weight, 1.0);
        for _ in 1..AIM_HOLD as usize {
            arm.step(false, 1.0);
        }
        assert_eq!(
            arm.weight, 1.0,
            "held {AIM_HOLD} frames after fire is let go"
        );
        arm.step(false, 1.0);
        arm.step(false, 29.0);
        assert!(
            (arm.weight - 0.5).abs() < 1e-4,
            "half lowered after 30 of {AIM_LOWER}"
        );
        arm.step(false, 30.0);
        assert_eq!(arm.weight, 0.0);
    }

    #[test]
    fn hand_aim_runs_only_while_the_weapon_arm_is_stowed() {
        use acvd_sim::weapons::WeaponArmPhase as Phase;
        assert!(hand_aim_enabled(Phase::Stowed));
        for phase in [
            Phase::Deploying,
            Phase::Deployed,
            Phase::Ready,
            Phase::Firing,
            Phase::Stowing,
        ] {
            assert!(
                !hand_aim_enabled(phase),
                "hand arm raise/aim must be off in {phase:?}"
            );
        }
    }

    #[test]
    fn clearing_hand_aim_keeps_the_joint_spec_and_drops_stale_motion() {
        let mut anims = WeaponAnims::default();
        anims.aim[Hand::Right as usize] = ArmAim {
            shoulder: Some(Entity::PLACEHOLDER),
            limit: 85.0,
            sniper: true,
            aim_data_id: 300,
            hold: AIM_HOLD,
            weight: 1.0,
            frame: Some(AimFrame {
                parent: Quat::IDENTITY,
                barrel: Vec3::NEG_Z,
                aim: Vec3::X,
            }),
            err: 4.0,
            turn_deg: 3.0,
        };
        let mut kick = Kick::new(-8.0, 2.0, 6.0);
        kick.trigger();
        kick.step(3.0);
        anims.recoil_bones.push(RecoilBone {
            entity: Entity::PLACEHOLDER,
            hand: Hand::Right,
            sniper: false,
            kick,
            base: Quat::IDENTITY,
            written: Some(Quat::from_rotation_x(0.2)),
        });

        anims.clear_hand_aim();

        let aim = &anims.aim[Hand::Right as usize];
        assert_eq!(aim.shoulder, Some(Entity::PLACEHOLDER));
        assert_eq!(aim.limit, 85.0);
        assert!(aim.sniper, "the joint/sniper selection is configuration");
        assert_eq!(aim.hold, 0.0);
        assert_eq!(aim.weight, 0.0);
        assert!(aim.frame.is_none());
        assert_eq!(aim.err, 0.0);
        assert_eq!(aim.turn_deg, 0.0);
        let bone = &anims.recoil_bones[0];
        assert!(bone.kick.clock.is_none());
        assert_eq!(bone.kick.shown, 0.0);
        assert!(bone.written.is_none());
    }

    #[test]
    fn arm_turn_points_the_barrel_within_the_limit() {
        let mut arm = ArmAim {
            limit: 85.0,
            weight: 1.0,
            frame: Some(AimFrame {
                parent: Quat::from_rotation_y(0.4),
                barrel: Vec3::new(0.0, -1.0, -1.0).normalize(),
                aim: Vec3::NEG_Z,
            }),
            ..default()
        };
        let base = Quat::from_rotation_z(0.2);
        let frame = arm.frame.unwrap();
        let barrel = |turn: Quat| frame.parent * turn * base * frame.barrel;
        let full = arm.turn(base);
        let off = barrel(Quat::IDENTITY).angle_between(frame.aim).to_degrees();
        assert!(off < 85.0, "test setup: start {off} deg off");
        assert!(
            barrel(full).angle_between(frame.aim) < 1e-3,
            "points along the aim"
        );
        arm.weight = 0.5;
        let half = barrel(arm.turn(base)).angle_between(frame.aim).to_degrees();
        assert!((half - off / 2.0).abs() < 0.1, "{half} vs {off}");
        arm.frame = Some(AimFrame {
            aim: Vec3::Y,
            ..frame
        });
        arm.weight = 1.0;
        let turned = barrel(arm.turn(base)).angle_between(barrel(Quat::IDENTITY));
        assert!(
            (turned.to_degrees() - 85.0).abs() < 0.1,
            "clamped to LockMaxX"
        );
    }

    #[test]
    fn a_new_shot_restarts_the_kick_from_the_current_angle() {
        let mut kick = Kick::new(-5.0, 0.0, 6.0);
        kick.trigger();
        for _ in 0..10 {
            kick.step(1.0);
        }
        let mid = kick.shown;
        kick.trigger();
        let first = kick.step(1.0);
        assert!((first - mid).abs() < 1e-4, "eases from {mid}, got {first}");
    }

    #[test]
    fn arms_slot_covers_both_hands() {
        assert_eq!(placement_place("armwep_r"), Some((Hand::Right, false)));
        assert_eq!(placement_place("hanger_l"), Some((Hand::Left, true)));
        assert_eq!(placement_place("core"), None);
    }

    #[test]
    fn arm_deploy_holds_without_firing() {
        let mut play = Playback::new(true, [1, 20, 0, 20]);
        assert!(!play.tick(true, false, 19.0));
        assert_eq!(play.phase, Phase::Deploy);
        assert!(!play.tick(true, false, 19.0));
        assert_eq!(play.phase, Phase::Out);
    }

    #[test]
    fn cannon_engages_ready_position() {
        assert_eq!(part_field(2010, 10, "weapon_kind"), 16.0);
        assert_eq!(part_field(2010, 10, "ready_position"), 1.0);
        assert_eq!(part_field(1210, 10, "ready_position"), 1.0);
        assert_eq!(part_field(2230, 10, "ready_position"), 1.0);
        assert_eq!(
            part_field(1720, 10, "ready_position"),
            0.0,
            "rifles have no ready position"
        );
        assert_eq!(part_field(410, 10, "ready_position"), 0.0);
    }

    #[test]
    fn ready_weapon_deploys_before_it_fires() {
        let mut play = Playback::new(true, [1, 30, 18, 30]);
        assert!(!play.tick(true, true, 10.0), "the press starts the deploy");
        assert_eq!(play.phase, Phase::Deploy);
        assert!(!play.tick(true, true, 10.0));
        assert!(
            !play.tick(true, true, 9.0),
            "frame 19 of 30 is still deploying"
        );
        assert!(
            play.tick(true, true, 10.0),
            "reaching the last frame lets the shot out"
        );
        assert_eq!(play.phase, Phase::Fire);
    }

    #[test]
    fn releasing_fire_plays_the_stow() {
        let mut play = Playback::new(true, [1, 30, 0, 30]);
        assert!(!play.tick(true, true, 29.0));
        assert!(
            play.tick(true, true, 29.0),
            "deployed, no fire clip, shot still leaves"
        );
        assert_eq!(play.phase, Phase::Out);
        assert!(!play.tick(false, true, 1.0));
        assert_eq!(play.phase, Phase::Stow);
        assert_eq!(play.role, 3);
    }

    #[test]
    fn rifle_and_howitzer_without_a_deploy_clip_fire_immediately() {
        let mut rifle = Playback::new(false, [1, 0, 10, 0]);
        assert!(rifle.tick(true, true, 1.0));
        assert_eq!(rifle.role, 2);
        let mut howitzer = Playback::new(true, [1, 0, 60, 0]);
        assert!(
            howitzer.tick(true, true, 1.0),
            "ready_position with no a00_001 does not block the shot"
        );
        assert_eq!(howitzer.role, 2);
    }

    #[test]
    fn starter_rifle_uses_its_sound_row() {
        let g = gun(1720);
        let hit = part_field(1720, 10, "hit_id") as u32;
        let row = find(PARAM_ACWEAPONSOUNDPARAM_BIN, hit)
            .expect("part 1720 hit_id has an acweaponsoundparam row");
        assert_eq!(g.shoot, row.data.shoot);
        assert!(g.shoot > 0, "rifle shoot cue");
        assert_eq!(g.reload, row.data.reload);
        assert_eq!(g.magazine_reload, row.data.magazine_reload);
        assert_eq!(g.reload_frame, row.data.reload_frame);
        assert_eq!(g.charged, row.data.charged);
        assert_eq!(g.fly_loop, row.data.fly_loop);
        assert_eq!(g.after_accel_follow, row.data.after_accel_follow);
        assert_eq!(g.se_range_type, row.data.se_range_type);
        assert_eq!(g.en_drain, 0.0, "kinetic rifle has zero EN drain");
    }

    #[test]
    fn reload_cue_waits_reload_frame_and_uses_magazine_variant() {
        // `0x82893ec0` reads the reload cue halfwords; the frame delay is
        // `acweaponsoundparam.reload_frame` (+0x6) at 60 Hz.
        let mut g = gun(1720);
        g.reload = 101;
        g.magazine_reload = 28;
        g.reload_frame = 3;
        g.reload_time = 60.0;
        g.remaining = 0;
        g.start_reload();
        assert_eq!(g.reload_cue, 28, "empty magazine uses magazine_reload");
        assert_eq!(g.reload_cue_delay, 3.0);
        assert_eq!(g.tick_reload_cue(2.0), None);
        assert_eq!(g.tick_reload_cue(1.0), Some(28));
        assert_eq!(g.tick_reload_cue(1.0), None);

        g.remaining = 1;
        g.start_reload();
        assert_eq!(g.reload_cue, 101, "partial magazine uses reload");
    }

    #[test]
    fn charged_cue_fires_once_at_full_charge() {
        // `acweaponsoundparam.charged` (+0xA) is the full-charge one-shot.
        let mut g = gun(1720);
        g.fire_mode = FireMode::Charge;
        g.charge_time = 60.0;
        g.charged = 5601;
        g.charge_ticks = 59.0;
        assert_eq!(g.tick_charged_cue(), None);
        g.charge_ticks = 60.0;
        assert_eq!(g.tick_charged_cue(), Some(5601));
        assert_eq!(g.tick_charged_cue(), None);
        g.charged_played = false;
        g.charge_ticks = 0.0;
        assert_eq!(g.tick_charged_cue(), None);
    }

    #[test]
    fn missiles_carry_flight_loop_and_after_accel_follow_cues() {
        // `0x82891ce8` selects +0xC/+0xE/+0x10 from the live sound block.
        let mut g = shoulder_gun(1010, 1);
        assert!(g.is_missile);
        g.fly_loop = 8007;
        g.after_accel_follow = 8088;
        g.se_range_type = 4;
        let m = Missile::from_gun(&g, Vec3::NEG_Z, None);
        assert_eq!(m.fly_loop, 8007);
        assert_eq!(m.after_accel_follow, 8088);
        assert_eq!(m.se_range_type, 4);
        let p = Projectile::from_gun(&g, Vec3::NEG_Z);
        assert_eq!(p.fly_loop, 8007);
        assert_eq!(p.se_range_type, 4);
    }

    #[test]
    fn energy_weapon_reads_en_drain() {
        let g = gun(810);
        let expected = part_field(810, 10, "en_drain");
        assert!(expected > 0.0, "laser weapon 810 has positive EN drain");
        assert_eq!(g.en_drain, expected);
        assert_eq!(g.damage_type, DamageType::Te);
        assert_eq!(g.hit_se.low, 9028);
        assert_eq!(g.hit_se.hi, 9225);
        assert_eq!(gun(1720).damage_type, DamageType::Ke);
        assert_eq!(gun(1720).hit_se.low, 9027);
        assert_eq!(gun(1720).hit_se.hi, 9224);
        assert_eq!(gun(1720).fx.hit_low, 199);
        assert_eq!(gun(1720).fx.hit_hi, 411);
        assert_eq!(gun(2230).damage_type, DamageType::Ce);
    }

    #[test]
    fn shoulder_missile_520_reads_cat12_fields_and_homing_flight() {
        // Design 5001 shoulder unit 520 (sh0520, Small missile).
        let sh = shoulder_gun(520, 1);
        assert_eq!(sh.kind, Kind::Missile);
        assert!(sh.is_missile);
        assert_eq!(sh.magazine, 72);
        assert_eq!(sh.reload_time, 112.0);
        assert_eq!(sh.lock_time_ticks, 18.0);
        assert_eq!(sh.weapon_lock_max, 6);
        assert_eq!(sh.burst_count, 1);
        assert_eq!(sh.burst_interval, 10.0);
        assert_eq!(sh.init_speed, 60.0);
        assert_eq!(sh.damage_type, DamageType::Ce);
        assert_eq!(sh.damage_power, 1292.0);
        assert_eq!(sh.damage_recoil, 884.0);
        assert_eq!(sh.shoot, 70);
        assert_eq!(sh.fx.bullet, 4800);
        assert_eq!(sh.fx.after_accel, 4801);

        // Twin-shoulder arms (am0120, float 4 = 2.0) double burst_count (`0x82858824..0x82858838`).
        let twin = shoulder_gun(520, 2);
        assert_eq!(twin.burst_count, 2);

        // Homing missile launched upward & right ignites at frame 30 and curves to hit a target ahead.
        let mut m = Missile::from_gun(&sh, Vec3::new(0.4, 0.5, -0.7).normalize(), None);
        let mut pos = Vec3::ZERO;
        let target = Vec3::new(0.0, 2.0, -120.0);
        let dt = 1.0 / TICK_RATE;
        let mut ignited_at = None;
        let mut min_dist = f32::MAX;
        for tick in 1..=240 {
            let (delta, just_ignited) = m.step(pos, Some(target), dt).expect("missile alive");
            if just_ignited {
                ignited_at = Some(tick);
            }
            pos += delta;
            let d = (pos - target).length();
            min_dist = min_dist.min(d);
            if d < 5.0 {
                break;
            }
        }
        assert_eq!(
            ignited_at,
            Some(30),
            "booster ignites at accel_start_frame = 30"
        );
        assert!(
            min_dist < 5.0,
            "homing missile should intercept target (min_dist = {min_dist})"
        );
    }

    #[test]
    fn melee_blades_and_heat_piles_load_from_bulletblade_bin() {
        // Laser blade 350 (design 5011 hanger_l): TE, infinite ammo, EN drain, FFX 4104, hit_radius 25.
        let lb350 = gun(350);
        assert_eq!(lb350.kind, Kind::Blade);
        assert!(!lb350.is_missile);
        assert_eq!(lb350.damage_type, DamageType::Te);
        assert_eq!(lb350.magazine, 0);
        assert!(lb350.en_drain > 2000.0);
        assert!(lb350.damage_power > 8000.0);
        assert_eq!(lb350.fx.bullet, 4104);
        assert_eq!(lb350.shoot, 6);
        let spec350 = lb350.blade.expect("laser blade spec");
        assert!(
            !spec350.physical,
            "TE laser blade does not use speedxweight scaling (0x8247f170)"
        );
        assert!(spec350.infinite_ammo);
        assert_eq!(spec350.hit_radius, 25.0);
        assert_eq!(spec350.blade_radius, 2.0);
        assert_eq!(spec350.max_hits, 3);

        // Laser blade 360 (starter design 5001 hanger_l): TE, infinite ammo, bullet 10063.
        let lb360 = gun(360);
        assert_eq!(lb360.kind, Kind::Blade);
        assert_eq!(lb360.blade.unwrap().hit_radius, 22.0);

        // Heat Pile 150 (design 6006 armwep_r): CE, finite ammo (12), 0 EN drain, physical scaling.
        let pile150 = gun(150);
        assert_eq!(pile150.kind, Kind::Blade);
        assert_eq!(pile150.damage_type, DamageType::Ce);
        assert_eq!(pile150.magazine, 12);
        assert_eq!(pile150.en_drain, 0.0);
        assert!(pile150.damage_power > 18000.0);
        assert!(pile150.damage_recoil > 2000.0);
        assert_eq!(pile150.shoot, 3);
        let spec150 = pile150.blade.expect("heat pile spec");
        assert!(
            spec150.physical,
            "CE heat pile uses physical speedxweight scaling (0x8247f170)"
        );
        assert!(!spec150.infinite_ammo);
        assert_eq!(spec150.hit_radius, 10.0);
        assert_eq!(spec150.blade_radius, 3.0);

        // Physical Blade 2810 (design 6304 hanger): KE, infinite ammo, 0 EN drain, physical scaling.
        let phys2810 = gun(2810);
        assert_eq!(phys2810.kind, Kind::Blade);
        assert_eq!(phys2810.damage_type, DamageType::Ke);
        assert_eq!(phys2810.magazine, 0);
        assert_eq!(phys2810.en_drain, 0.0);
        assert_eq!(phys2810.shoot, 80);
        let spec2810 = phys2810.blade.expect("physical blade spec");
        assert!(spec2810.physical);
        assert!(spec2810.infinite_ammo);
        assert_eq!(spec2810.hit_radius, 10.0);
        assert_eq!(spec2810.blade_radius, 4.0);

        // Kick hit VFX/SE row 99000 and hit sphere row 4100 resolve cleanly from disc tables.
        let (kfx, kse) = fx_and_hit_se_for(99000);
        assert_eq!(kfx.hit_hi, 135);
        assert_eq!(kse.hi, 9202);
        assert_eq!(kse.low, 9027);
        assert_eq!(
            find(BULLET_BULLETEXPLOSION_BIN, 4100)
                .unwrap()
                .data
                .init_radius,
            7.0
        );
    }

    #[test]
    fn kick_and_blade_hits_stagger_and_destroy_targets() {
        // Test Boost Charge Kick against tank e1020 (AP 1200) and DEF-MT e0210 (AP 3600).
        let design5001 = acvd_data::find(
            acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN,
            5001,
        )
        .unwrap()
        .data;
        let ctrl = acvd_data::generated::ctrl::AcCtrlParam::calculate(&design5001);
        let (k_pwr, k_rec) = SpeedWeightScale::kick().scale(
            ctrl.kick_power,
            ctrl.kick_recoil,
            120.0,
            ctrl.total_weight,
        );

        let mut tank = TargetHealth::from_enemy("e1020");
        let (res, lethal) = tank.apply_hit(DamageType::Ke, k_pwr, k_rec);
        assert!(
            res.effective && lethal && tank.destroyed,
            "120 km/h kick must one-shot tank"
        );

        let mut mt = TargetHealth::from_enemy("e0210");
        let (res_mt, _) = mt.apply_hit(DamageType::Ke, k_pwr, k_rec);
        assert!(
            res_mt.effective && mt.is_staggered(),
            "kick recoil must stagger DEF-MT"
        );

        // Test Heat Pile 150 at 130 km/h against DEF-MT e0210 -> one-shot destruction.
        let pile = gun(150);
        let (p_pwr, p_rec) = SpeedWeightScale::physical_blade().scale(
            pile.damage_power,
            pile.damage_recoil,
            130.0,
            ctrl.total_weight,
        );
        let mut mt2 = TargetHealth::from_enemy("e0210");
        let (res_p, lethal_p) = mt2.apply_hit(pile.damage_type, p_pwr, p_rec);
        assert!(
            res_p.effective && lethal_p && mt2.destroyed,
            "Heat Pile must destroy DEF-MT"
        );

        // Test Laser Blade 350 fixed TE damage against tank e1020 -> one-shot destruction.
        let lb = gun(350);
        let mut tank2 = TargetHealth::from_enemy("e1020");
        let (res_l, lethal_l) = tank2.apply_hit(lb.damage_type, lb.damage_power, lb.damage_recoil);
        assert!(
            res_l.effective && lethal_l && tank2.destroyed,
            "Laser Blade must destroy tank"
        );
    }

    #[test]
    fn projectile_raycast_impacts_vertical_wall() {
        use crate::collision::Hit;
        // Vertical concrete wall at z = -30 m, 20 m tall.
        let wall = Collision::with_hits(
            Vec::new(),
            vec![
                Hit::solid(
                    Vec3::new(-20.0, 0.0, -30.0),
                    Vec3::new(20.0, 0.0, -30.0),
                    Vec3::new(-20.0, 20.0, -30.0),
                ),
                Hit::solid(
                    Vec3::new(20.0, 0.0, -30.0),
                    Vec3::new(20.0, 20.0, -30.0),
                    Vec3::new(-20.0, 20.0, -30.0),
                ),
            ],
        );
        let rifle = gun(1720);
        let mut shot = Projectile::from_gun(&rifle, Vec3::NEG_Z);
        let mut pos = Vec3::new(0.0, 5.0, 0.0);
        let mut hit = None;
        for _ in 0..120 {
            let Some(delta) = shot.step(1.0 / 60.0) else {
                break;
            };
            let next = pos + delta;
            if let Some((_, at, normal)) = wall.raycast(pos, next, RayFilter::Bullet) {
                hit = Some((at, normal));
                break;
            }
            pos = next;
        }
        let (at, normal) = hit.expect("projectile must impact vertical wall instead of clipping");
        assert!((at.z - (-30.0)).abs() < 1e-3, "impact at {at}");
        assert!((normal - Vec3::Z).length() < 1e-3, "wall normal {normal}");
    }

    #[test]
    fn arm_firing_stability_and_attack_balance_scale_reload() {
        let base = acvd_data::find(
            acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN,
            5001,
        )
        .unwrap()
        .data;
        let ctrl_base = AcCtrlParam::calculate(&base);
        let arms_base = Armament::from_design(&base);

        // High firing-stability arms (5520: shoot_stability = 199 -> arm_shoot_stability = 0.67)
        // vs low firing-stability arms (120: shoot_stability = 122 -> arm_shoot_stability = 0.927).
        let mut high_stab = base;
        high_stab.arms = 5520;
        let mut low_stab = base;
        low_stab.arms = 120;
        let ctrl_hi = AcCtrlParam::calculate(&high_stab);
        let ctrl_lo = AcCtrlParam::calculate(&low_stab);
        assert!(
            (ctrl_hi.arm_shoot_stability - (1.0 - (199.0 - 100.0) / 300.0)).abs() < 1e-4,
            "arm_shoot_stability = {}",
            ctrl_hi.arm_shoot_stability
        );
        assert!(ctrl_hi.arm_shoot_stability < ctrl_lo.arm_shoot_stability);

        let arm_hi = Armament::from_design(&high_stab);
        let arm_lo = Armament::from_design(&low_stab);
        let raw_r = gun(base.armwep_r as i64);
        let expected_base = raw_r.reload_time
            * reload_multiplier(&ctrl_base, raw_r.reload_stab_factor, raw_r.stance);
        assert!(
            (arms_base.hands[0].reload_time - expected_base).abs() < 1e-4,
            "expected {expected_base}, got {}",
            arms_base.hands[0].reload_time
        );
        assert!(
            arm_hi.hands[0].reload_time < arm_lo.hands[0].reload_time,
            "higher firing stability must reload faster: hi={} lo={}",
            arm_hi.hands[0].reload_time,
            arm_lo.hands[0].reload_time
        );

        // Ready-position cannon (2010: ready_position = 1) uses snipe_attack_balance without
        // arm_shoot_stability (`0x8286adf8`), so quad legs (1110) reload much faster than biped.
        let mut quad = base;
        quad.legs = 1110;
        quad.armwep_r = 2010;
        let mut biped = base;
        biped.armwep_r = 2010;
        let ctrl_quad = AcCtrlParam::calculate(&quad);
        let ctrl_biped = AcCtrlParam::calculate(&biped);
        assert!(ctrl_quad.snipe_attack_balance < ctrl_biped.snipe_attack_balance * 0.5);
        let arm_quad = Armament::from_design(&quad);
        let arm_biped = Armament::from_design(&biped);
        assert!(
            arm_quad.hands[0].reload_time < arm_biped.hands[0].reload_time,
            "quad ready-position cannon reload {} must be faster than biped {}",
            arm_quad.hands[0].reload_time,
            arm_biped.hands[0].reload_time
        );
    }

    // `0x828e7f38` glue controller / `0x828e8848` update: `bullet/bulletglue.bin` rows
    // resolve to `Kind::Glue` and carry the four live columns (fuse +0x30, search angle
    // +0x34, search distance +0x38, salvo interval +0x45).
    #[test]
    fn glue_bullet_rows_resolve_to_the_controller() {
        let (kind, _, _, speed) = enemy_flight(35010, 0.0);
        assert_eq!(kind, Kind::Glue);
        assert_eq!(speed, 100.0);
        let spec = simw::glue_spec_from_bullet(35010).expect("glue row 35010");
        assert_eq!(spec.search_vol_ang, 90.0);
        assert_eq!(spec.search_vol_dist, 200.0);
        assert_eq!(spec.shoot_interval, 255);
        // `0x828de278`: 255 * 1/60 (`0x82004408`) = 4.25 s.
        assert!((spec.shoot_interval_seconds().unwrap() - 4.25).abs() < 1e-6);

        let (kind, _, _, _) = flight(4150000, 0.0);
        assert_eq!(kind, Kind::Glue);
        assert_eq!(
            simw::glue_spec_from_bullet(4150000)
                .expect("glue row 4150000")
                .fuse_radius(),
            100.0
        );
    }

    #[test]
    fn split_missiles_trigger_and_spawn_sub_munitions() {
        // Player Spread Missile sh1010 (bullet 51010 -> BulletAriseSt 51010 -> 3x child 61010).
        let sh1010 = shoulder_gun(1010, 1);
        assert_eq!(sh1010.kind, Kind::Missile);
        let mf = sh1010.missile_flight.expect("missile flight");
        let split = mf
            .split
            .expect("51010 must have MissileSplit (close_act_id == 8)");
        assert_eq!(split.arise_id, 51010);
        assert_eq!(split.count, 3);
        assert_eq!(split.start_frame, 45.0);
        assert_eq!(split.force_trace_frame, 25.0);
        assert_eq!(split.shoot_speed, 100.0);

        let mut parent = Missile::from_gun(&sh1010, Vec3::NEG_Z, None);
        let mut pos = Vec3::new(0.0, 10.0, 0.0);
        let target = Vec3::new(0.0, 10.0, -350.0);
        let dt = 1.0 / TICK_RATE;
        let mut split_tick = None;
        for tick in 1..=90 {
            let (delta, _) = parent.step(pos, Some(target), dt).expect("parent alive");
            pos += delta;
            if parent.should_split(pos, Some(target)).is_some() {
                split_tick = Some(tick);
                break;
            }
        }
        assert_eq!(
            split_tick,
            Some(45),
            "Spread missile 51010 splits at frame 45"
        );

        let burst = parent.build_split_burst(pos, Some(target), split);
        assert_eq!(burst.children.len(), 3, "must spawn 3 child missiles");
        let mut dirs = Vec::new();
        for (cpos, child) in burst.children {
            let SplitChild::Missile(mut cm) = child else {
                panic!("expected child Missile for 61010");
            };
            assert_eq!(cm.damage_power, 652.0);
            assert_eq!(cm.damage_recoil, 1523.0);
            assert_eq!(cm.split_depth, 1);
            assert!(
                cm.flight.split.is_none(),
                "child 61010 does not split again"
            );
            dirs.push(cm.velocity.normalize());
            // Confirm each child homes toward target.
            let mut p = cpos;
            let mut min_d = f32::MAX;
            for _ in 0..360 {
                let Some((d, _)) = cm.step(p, Some(target), dt) else {
                    break;
                };
                p += d;
                min_d = min_d.min(p.distance(target));
            }
            assert!(
                min_d < 8.0,
                "child missile should home to target (min_d = {min_d})"
            );
        }
        // Children fan out in distinct directions.
        assert!(dirs[0].dot(dirs[1]) < 0.99);
        assert!(dirs[1].dot(dirs[2]) < 0.99);

        // Distance-triggered split (enemy cluster missile 3521 -> BulletAriseSt 5122 -> 4x 3522).
        let (ekind, _, emf, _) = enemy_flight(3521, 60.0);
        assert_eq!(ekind, Kind::Missile);
        let esplit = emf.unwrap().split.expect("3521 split spec");
        assert_eq!(esplit.arise_id, 5122);
        assert_eq!(esplit.count, 4);
        assert_eq!(esplit.start_dist, 120.0);
        let em = Missile::from_gun_owned(
            &Gun {
                missile_flight: emf,
                kind: Kind::Missile,
                init_speed: 60.0,
                ..silent()
            },
            Vec3::NEG_Z,
            None,
            Owner::Enemy,
        );
        assert!(em
            .should_split(Vec3::ZERO, Some(Vec3::new(0.0, 0.0, -200.0)))
            .is_none());
        assert!(em
            .should_split(Vec3::ZERO, Some(Vec3::new(0.0, 0.0, -100.0)))
            .is_some());
        let eburst = em.build_split_burst(Vec3::ZERO, Some(Vec3::new(0.0, 0.0, -100.0)), esplit);
        assert_eq!(eburst.children.len(), 4);
    }

    #[test]
    fn armament_resolves_arm_aim_data_from_the_collate() {
        let get = |id: u32| {
            acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES
                .iter()
                .flat_map(|(_, r)| r.iter())
                .find(|r| r.id == id)
                .unwrap()
                .data
        };
        // 6009 hand weapons: the collate keys (legs motion, stance, weapon size) and returns
        // AimDataID 300; `0x82331708` then reads the `armweaponaiminfo` row for the pose.
        let a6009 = Armament::from_design(&get(6009));
        assert!(a6009.hands[0].weapon_size > 0);
        assert_eq!(a6009.hands[0].aim_data_id, 300);
        assert_eq!(a6009.weapon_arm_gun.weapon_size, 3);
        assert_eq!(a6009.weapon_arm_gun.aim_data_id, 300);
        assert_eq!(
            find(PARAM_ARMWEAPONAIMINFO_BIN, 300).map(|r| r.data.equip_joint_ctrl_name),
            Some("gun_$(LR)")
        );
    }

    #[test]
    fn weapon_arms_resolve_embedded_weapons_and_stats() {
        let get = |id: u32| {
            acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES
                .iter()
                .flat_map(|(_, r)| r.iter())
                .find(|r| r.id == id)
                .unwrap()
                .data
        };

        // 6001: am7020 dual blade weapon arms -> wep10 9020 (KE physical blade, infinite ammo).
        // The design has no hand weapons, so both hand slots stay silent.
        let a6001 = Armament::from_design(&get(6001));
        assert!(a6001.weapon_arm);
        assert_eq!(a6001.weapon_arm_gun.kind, Kind::Blade);
        assert_eq!(a6001.weapon_arm_gun.damage_type, DamageType::Ke);
        assert_eq!(a6001.weapon_arm_gun.damage_power, 7735.0);
        assert!(a6001.weapon_arm_gun.blade.unwrap().infinite_ammo);
        assert_eq!(a6001.hands[0].kind, Kind::Skip);
        assert_eq!(a6001.hands[1].kind, Kind::Skip);
        assert_eq!(a6001.shoulder.kind, Kind::Skip);
        assert!(a6001.overed.is_none());

        // 6009: am7420 scatter cannon arms -> wep10 9420 (CE rigid, burst 8, mag 192).
        // The normal hand weapons 1150/7020 remain equipped and fire while stowed.
        let a6009 = Armament::from_design(&get(6009));
        assert!(a6009.weapon_arm);
        assert_eq!(a6009.weapon_arm_gun.kind, Kind::Rigid);
        assert_eq!(a6009.weapon_arm_gun.damage_type, DamageType::Ce);
        assert_eq!(a6009.weapon_arm_gun.burst_count, 8);
        assert_eq!(a6009.weapon_arm_gun.magazine, 192);
        assert!(
            a6009.hands[0].kind != Kind::Skip,
            "right hand weapon survives"
        );
        assert!(
            a6009.hands[1].kind != Kind::Skip,
            "left hand weapon survives"
        );

        // 6120: am7230 rocket weapon arms -> wep10 9230 (Missile, mag 480, burst 2).
        let a6120 = Armament::from_design(&get(6120));
        assert!(a6120.weapon_arm);
        assert_eq!(a6120.weapon_arm_gun.kind, Kind::Missile);
        assert_eq!(a6120.weapon_arm_gun.magazine, 480);
        assert_eq!(a6120.weapon_arm_gun.burst_count, 2);
        assert!(a6120.hands[0].kind != Kind::Skip);

        // 6260: am7110 sniper cannon weapon arms -> wep10 9110 (Rigid, 1036 m/s, 9865 dmg).
        let a6260 = Armament::from_design(&get(6260));
        assert!(a6260.weapon_arm);
        assert_eq!(a6260.weapon_arm_gun.kind, Kind::Rigid);
        assert_eq!(a6260.weapon_arm_gun.init_speed, 1036.0);
        assert_eq!(a6260.weapon_arm_gun.damage_power, 9865.0);

        // 6302: am7510 laser cannon weapon arms -> wep10 9510 (Energy TE, EN drain 25369, mag 40).
        let a6302 = Armament::from_design(&get(6302));
        assert!(a6302.weapon_arm);
        assert_eq!(a6302.weapon_arm_gun.kind, Kind::Energy);
        assert_eq!(a6302.weapon_arm_gun.damage_type, DamageType::Te);
        assert_eq!(a6302.weapon_arm_gun.en_drain, 25369.0);
        assert_eq!(a6302.weapon_arm_gun.magazine, 40);
        assert!(a6302.hands[0].kind != Kind::Skip);

        // Homing missile weapon arm am7210 -> wep10 9210 (is_missile = true, multi-lock).
        let mut d7210 = get(6001);
        d7210.arms = 7210;
        let a7210 = Armament::from_design(&d7210);
        assert!(a7210.weapon_arm);
        assert_eq!(a7210.weapon_arm_gun.kind, Kind::Missile);
        assert!(a7210.weapon_arm_gun.is_missile);
        assert_eq!(a7210.weapon_arm_gun.magazine, 160);
    }

    #[test]
    fn ac_ctrl_param_ow_formulas_match_lua() {
        let get = |id: u32| {
            acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES
                .iter()
                .flat_map(|(_, r)| r.iter())
                .find(|r| r.id == id)
                .unwrap()
                .data
        };
        for id in [9002_u32, 9003, 9999] {
            let d = get(id);
            let c = AcCtrlParam::calculate(&d);
            // AcCtrlParamCalc.lua lines 253-283:
            assert!((c.ow_cooltime_lv2 - c.ow_mode_time * 0.5).abs() < 1.0e-4);
            assert!((c.ow_cooltime_lv1 - c.ow_cooltime_lv2 * 0.6).abs() < 1.0e-4);
            assert!(c.ow_overload_dmg > 0.0, "design {id} ow_overload_dmg");
            assert!(c.ow_dmgtime_min > 0.0 && c.ow_dmgtime_max > c.ow_dmgtime_min);
            assert!(c.ow_charge_en > 100_000.0, "design {id} charge_en");
            assert!(c.ow_en_output > 10_000.0, "design {id} ow_en_output");
            assert_eq!(c.ow_reload, 3.0);
            assert_eq!(c.ow_calorific_base, 5.0);
            assert_eq!(c.ow_charge_heat_base, 500.0);
            assert!(c.ow_attack_accel_tick > 0.0 && c.ow_attack_max_tick > 0.0);
        }
        // Grind Blade (9003, back_r=110) has attack_speed_scale = 1.8 vs Huge Cannon (9002, back_r=610) = 1.0.
        let mut grind = get(9002);
        let c_cannon = AcCtrlParam::calculate(&grind);
        grind.back_r = 110;
        let c_grind = AcCtrlParam::calculate(&grind);
        assert!(
            (c_grind.ow_attack_max_tick / c_cannon.ow_attack_max_tick - 1.8).abs() < 0.05,
            "Grind Blade 1.8x attack speed scale (0x82477400)"
        );
    }

    #[test]
    fn all_six_overed_weapons_resolve_specs_and_unmitigated_damage() {
        let mut base = acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES
            .iter()
            .flat_map(|(_, r)| r.iter())
            .find(|r| r.id == 9002)
            .unwrap()
            .data;
        let cases = [
            (110_u16, 1_u32, Kind::Blade, true, false),
            (310, 3, Kind::Blade, true, false),
            (610, 6, Kind::Rigid, false, true),
            (810, 8, Kind::Energy, false, true),
            (1010, 10, Kind::Missile, false, true),
            (6010, 60, Kind::Blade, true, false),
        ];
        for (part_id, ow_type, kind, melee, has_blast) in cases {
            base.back_r = part_id as i16;
            let arm = Armament::from_design(&base);
            let ow = arm.overed.expect("equipped OW");
            assert_eq!(ow.spec.part_id, part_id);
            assert_eq!(ow.spec.ow_type, ow_type);
            assert_eq!(ow.spec.gun.kind, kind);
            assert_eq!(ow.spec.is_melee(), melee);
            assert_eq!(ow.spec.gun.damage_type, DamageType::Unmitigated);
            assert!(ow.spec.gun.damage_power >= 60_000.0);
            assert_eq!(ow.spec.blast.is_some(), has_blast, "OW {part_id} blast");
        }
    }

    #[test]
    fn overed_weapon_state_machine_lifecycle() {
        let d = acvd_data::generated::ac_unit::AC_ASSEMBLY_DESIGN_ST_FILES
            .iter()
            .flat_map(|(_, r)| r.iter())
            .find(|r| r.id == 9002)
            .unwrap()
            .data;
        let mut ow = Armament::from_design(&d).overed.expect("design 9002 OW");
        assert_eq!(ow.phase, OwPhase::Disarmed);

        // 1. Short tap does not arm OW; continuous hold for >= activate_hold_secs arms it.
        ow.step(0.3, true, false);
        assert_eq!(ow.phase, OwPhase::Disarmed);
        ow.step(0.1, false, false);
        assert_eq!(ow.activate_hold, 0.0);
        for _ in 0..40 {
            ow.step(0.05, true, false);
        }
        assert_eq!(ow.phase, OwPhase::Armed);
        assert!(ow.is_active());
        assert!(ow.limit_remaining < ow.spec.limit_capacity);

        // 2. Early trigger release decays charge back to 0 without firing.
        ow.step(0.5, false, true);
        assert_eq!(ow.phase, OwPhase::Charging);
        assert!(ow.charge_en_cur > 0.0);
        ow.step(0.05, false, false);
        assert_eq!(ow.phase, OwPhase::Armed);
        for _ in 0..40 {
            ow.step(0.05, false, false);
        }
        assert_eq!(ow.charge_en_cur, 0.0);

        // 3. Full charge + overload self-damage ticks + release-to-fire -> Attacking -> Purged -> Lockout -> Spent.
        let mut saw_overload = false;
        let mut saw_charged = false;
        for _ in 0..400 {
            let r = ow.step(0.1, false, true);
            if r.overload_damage > 0.0 {
                saw_overload = true;
            }
            if r.event == Some(OwEvent::ChargeComplete) || ow.phase == OwPhase::Charged {
                saw_charged = true;
                break;
            }
        }
        assert!(saw_charged, "OW must reach Charged phase");
        // Release trigger to fire Huge Cannon!
        let fire_res = ow.step(0.05, false, false);
        assert_eq!(fire_res.event, Some(OwEvent::Fired));
        assert_eq!(ow.phase, OwPhase::Attacking);
        assert_eq!(ow.attacks_fired, 1);

        // Let attack finish -> Huge Cannon auto-purges -> enters Lockout -> eventually Spent.
        let mut saw_purge = false;
        for _ in 0..40 {
            let r = ow.step(0.05, false, false);
            if r.overload_damage > 0.0 {
                saw_overload = true;
            }
            if r.event == Some(OwEvent::Purged) {
                saw_purge = true;
                break;
            }
        }
        assert!(saw_purge, "Huge Cannon must auto-purge after firing");
        assert_eq!(ow.phase, OwPhase::Lockout);
        assert!(!ow.is_active());

        // Advance past lockout_secs -> Spent.
        let mut ended = false;
        for _ in 0..100 {
            if ow.step(0.5, false, false).event == Some(OwEvent::LockoutEnded) {
                ended = true;
                break;
            }
        }
        assert!(ended && ow.phase == OwPhase::Spent);
        // Verify overload self-damage fires on a fresh armed OW over 20 s.
        if !saw_overload {
            let mut ow2 = Armament::from_design(&d).overed.unwrap();
            for _ in 0..40 {
                ow2.step(0.05, true, false);
            }
            let mut dmg_total = 0.0;
            for _ in 0..200 {
                dmg_total += ow2.step(0.1, false, false).overload_damage;
            }
            assert!(
                dmg_total > 0.0,
                "armed OW must deal periodic overload AP self-damage"
            );
        }
    }

    #[test]
    fn hand_weapon_firing_modes_cover_auto_pellet_burst_and_charge() {
        // Auto: rifle 1611.
        let mut rifle = gun(1611);
        assert_eq!(rifle.fire_mode, FireMode::Auto);
        assert_eq!(
            rifle.step_trigger(true, true, true, 1.0),
            TriggerAction::Fire {
                power_scale: 1.0,
                pellets: 1
            }
        );

        // PelletSpread: shotgun 1011 (12 simultaneous pellets).
        let mut shotgun = gun(1011);
        assert_eq!(shotgun.fire_mode, FireMode::PelletSpread);
        assert_eq!(shotgun.burst_count, 12);
        assert_eq!(
            shotgun.step_trigger(true, true, true, 1.0),
            TriggerAction::Fire {
                power_scale: 1.0,
                pellets: 12
            }
        );

        // Burst: burst rifle 710 (5 sequential rounds spaced by burst_wait = 5 ticks).
        let mut burst = gun(710);
        assert_eq!(burst.fire_mode, FireMode::Burst);
        assert_eq!(burst.burst_count, 5);
        assert_eq!(burst.burst_wait, 5.0);
        let mut fired = 0;
        if matches!(
            burst.step_trigger(true, true, true, 1.0),
            TriggerAction::Fire { pellets: 1, .. }
        ) {
            fired += 1;
        }
        // Release trigger immediately; remaining 4 burst rounds still fire on schedule.
        for _ in 0..25 {
            if matches!(
                burst.step_trigger(false, false, true, 1.0),
                TriggerAction::Fire { pellets: 1, .. }
            ) {
                fired += 1;
            }
        }
        assert_eq!(fired, 5, "burst rifle must fire all 5 sequential rounds");

        // Charge: laser rifle 1411 (charge_time = 109 ticks), rail cannon 2510 (63), laser cannon 2110 (246).
        let mut laser = gun(1411);
        assert_eq!(laser.fire_mode, FireMode::Charge);
        assert_eq!(laser.charge_time, 109.0);
        assert_eq!(gun(2510).fire_mode, FireMode::Charge);
        assert_eq!(gun(2110).fire_mode, FireMode::Charge);

        // Hold to start charge, charge halfway, release -> partial power (0.5..1.0).
        assert_eq!(
            laser.step_trigger(true, true, true, 1.0),
            TriggerAction::StartCharge
        );
        assert_eq!(
            laser.step_trigger(true, true, true, 53.5),
            TriggerAction::None
        );
        match laser.step_trigger(false, true, true, 1.0) {
            TriggerAction::Fire {
                power_scale,
                pellets,
            } => {
                assert_eq!(pellets, 1);
                assert!(
                    power_scale > 0.7 && power_scale < 0.8,
                    "half charge scale {power_scale}"
                );
            }
            other => panic!("expected partial-charge fire on release, got {other:?}"),
        }

        // Full charge -> release fires at full 1.0 power.
        assert_eq!(
            laser.step_trigger(true, true, true, 1.0),
            TriggerAction::StartCharge
        );
        assert_eq!(
            laser.step_trigger(true, true, true, 120.0),
            TriggerAction::None
        );
        assert_eq!(laser.charge_fraction(), 1.0);
        assert_eq!(
            laser.step_trigger(false, true, true, 1.0),
            TriggerAction::Fire {
                power_scale: 1.0,
                pellets: 1
            }
        );
    }

    #[test]
    fn muzzle_scale_and_cartridge_sfx_from_weaponsfxparam() {
        // 360 0x82891f08 -> 0x82b88a78 spawns muzzle_sfx_id at SfxRequest.scale = 1.0
        // (private/xenia/fx_polish.jsonl / fx_polish2.jsonl).
        assert_eq!(MUZZLE_SCALE, 1.0);
        assert_eq!(CARTRIDGE_POINT, 111);

        // Rifle hit_id on design 5001 starter AC has muzzle and cartridge SFX.
        let design = &find(
            acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN,
            5001,
        )
        .expect("design 5001")
        .data;
        let arms = Armament::from_design(design);
        let rifle = &arms.hands[0];
        assert!(rifle.fx.muzzle > 0, "rifle must have muzzle_sfx_id");
        assert!(
            rifle.fx.cartridge > 0,
            "ballistic rifle must populate cartridge_sfx_id (got {})",
            rifle.fx.cartridge
        );
    }

    #[test]
    fn charge_and_charged_fx_come_from_weaponsfxparam() {
        // `WEAPONSFX_PARAM_ST` +0x0c/+0x0e (`0x829c1438` ParamFile 0x14 row fetch): laser
        // rifle 51410 carries charge FFX 1705, sniper cannon 5140 carries charged FFX 4222.
        let (laser, _) = fx_and_hit_se_for(51410);
        assert_eq!(laser.charge_sfx_id, 1705);
        assert_eq!(laser.charged_sfx_id, 0);
        let (cannon, _) = enemy_fx_and_hit_se_for(5140);
        assert_eq!(cannon.charge_sfx_id, 0);
        assert_eq!(cannon.charged_sfx_id, 4222);
    }

    #[test]
    fn weapon_arm_rig_loads_all_nonroot_bones_and_transitions_phases() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;

        assert_eq!(weapon_arm_clip_base(0), 0);
        assert_eq!(weapon_arm_clip_base(2), 0);
        assert_eq!(weapon_arm_clip_base(3), 10);
        assert_eq!(weapon_arm_clip_base(4), 10);
        assert_eq!(weapon_arm_clip_base(5), 20);
        assert_eq!(weapon_arm_clip_base(6), 30);

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };

        // Design 6009 uses weapon arms 7420 (`am7420.flv`, 54 bones: 2 roots `l_kata`/`r_kata`
        // + 52 child bones, with full 25-clip `am7420_a.bnd.dcx` including fire clip `a00_002`).
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6009)
            .expect("design 6009")
            .data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built
            .placements
            .iter()
            .find(|p| p.column == "arms")
            .expect("arms placement");
        let (_, rig) = acvd_render::rigged_model(&disc, arms_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;

        let mut anims = WeaponAnims::default();
        anims.load(&disc, arms_pl, &rig, &joints, leg_type);
        assert!(
            anims.arms.is_empty(),
            "weapon arm must not load normal-arm rigs"
        );
        assert!(
            !anims.recoil_bones.is_empty(),
            "weapon arm must hook the main-arm hand-weapon recoil for its stowed state"
        );
        for hand in [Hand::Right, Hand::Left] {
            assert!(
                anims.aim[hand as usize].shoulder.is_some(),
                "{hand:?} hand aim must still target the weapon-arm *_arm01 when stowed"
            );
        }
        let wa = anims.weapon_arm.as_ref().expect("weapon_arm rig loaded");
        assert_eq!(wa.phase, WeaponArmPhase::Stowed);
        let joint_count = wa.joints.len();
        assert_eq!(
            joint_count,
            rig.bones.iter().filter(|b| b.parent.is_some()).count(),
            "every non-root weapon arm bone must be driven"
        );
        // `rest_pose()` must pose the weapon arm into its folded stowed clip for the garage.
        let rest = anims.rest_pose();
        assert_eq!(rest.len(), joint_count);

        // Combat mode: Stowed -> Deploying -> Deployed -> Firing -> Deployed -> Stowing -> Stowed.
        let wa = anims.weapon_arm.as_mut().unwrap();
        wa.tick(true, false, false, 1.0);
        assert_eq!(wa.phase, WeaponArmPhase::Deploying);
        for _ in 0..300 {
            wa.tick(true, false, false, 1.0);
        }
        assert_eq!(wa.phase, WeaponArmPhase::Deployed);
        assert_eq!(
            wa.frame,
            wa.deployed
                .as_ref()
                .map_or(0, |c| c.frames.saturating_sub(1)) as f32,
            "deploy must end on the deployed clip's last frame, not frame 0"
        );
        wa.tick(true, true, true, 1.0);
        assert_eq!(wa.phase, WeaponArmPhase::Firing);
        for _ in 0..70 {
            wa.tick(true, false, false, 1.0);
        }
        assert_eq!(wa.phase, WeaponArmPhase::Deployed);
        // Scan mode: Deployed -> Stowing -> Stowed.
        wa.tick(false, false, false, 1.0);
        assert_eq!(wa.phase, WeaponArmPhase::Stowing);
        for _ in 0..300 {
            wa.tick(false, false, false, 1.0);
        }
        assert_eq!(wa.phase, WeaponArmPhase::Stowed);
    }

    /// `am7420`'s deploy/stow TAE has exactly one kind-204 sound each, both active on frames
    /// 0..3: deploy `[1,0x38]` -> `c00000056`, stow `[1,0x39]` -> `c00000057`. The sound is
    /// a one-shot triggered on its start frame; the event's end frame is not a stop time.
    #[test]
    fn weapon_arm_deploy_stow_sound_spans_are_exact() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&acvd_formats::vfs::default_disc(&root)) else {
            return;
        };
        let data = vfs::open(&disc, "tae/ac/arm/own007420.tae").expect("am7420 part TAE");
        let tae = tae::read(&data).expect("parse am7420 TAE");
        let sounds = |anim_id: u32| -> Vec<(u32, u32, String)> {
            tae.animation(anim_id)
                .expect("part TAE animation")
                .events
                .iter()
                .filter_map(|ev| {
                    ev.as_sound().map(|(cat, id)| {
                        (
                            ev.start_frame,
                            ev.end_frame,
                            tae::Event::format_cue(cat, id).expect("formatted cue"),
                        )
                    })
                })
                .collect()
        };
        assert_eq!(
            sounds(4),
            vec![(0, 3, "c00000056".to_string())],
            "a00_004 deploy sound must start at frame 0 and never stop early"
        );
        assert_eq!(
            sounds(5),
            vec![(0, 3, "c00000057".to_string())],
            "a00_005 stow sound must start at frame 0 and never stop early"
        );
    }

    /// Deterministic version of the deploy path: step the authoritative sim tick by tick and
    /// check the exact phase/frame progression plus the TAE FFX events at deploy frames 0 and
    /// 20. The earlier `--shot` smoke runs captured only the completed `Deployed` phase.
    #[test]
    fn weapon_arm_deploy_tae_emits_f0_f20_and_steps_phases() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6009)
            .expect("design 6009")
            .data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built
            .placements
            .iter()
            .find(|p| p.column == "arms")
            .expect("arms placement");
        let (_, rig) = acvd_render::rigged_model(&disc, arms_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(&disc, arms_pl, &rig, &joints, leg_type);
        let wa = anims.weapon_arm.as_mut().expect("weapon_arm rig loaded");
        assert!(wa.tae.is_some(), "am7420 part TAE must load");

        fn ffx(events: &[pose::TaeFired]) -> Vec<(i32, u8)> {
            events
                .iter()
                .filter_map(|ev| match ev {
                    pose::TaeFired::Ffx {
                        ffx_id, dummy_id, ..
                    } => Some((*ffx_id, *dummy_id)),
                    _ => None,
                })
                .collect()
        }
        fn sounds(events: &[pose::TaeFired]) -> Vec<&str> {
            events
                .iter()
                .filter_map(|ev| match ev {
                    pose::TaeFired::Sound { cue } => Some(cue.as_str()),
                    _ => None,
                })
                .collect()
        }

        let mut state = simw::WeaponArmState::default();
        assert!(wa.sync_state(&state, 0.0).is_empty());
        let mut deploy_cues = Vec::new();

        // The switch enters `Deploying` at frame 0; the player advances one 60 Hz
        // clip frame per tick (`0x82852408` -> `0x8289a928`). Request `+8` is the
        // 10/80 blend, not the frame step.
        state.step(true, true, false, false);
        assert_eq!(state.phase, simw::WeaponArmPhase::Deploying);
        assert_eq!(state.frame, 0.0);
        assert!(
            ffx(&wa.sync_state(&state, 1.0)).is_empty(),
            "the request tick must not skip the frame-0 crossing"
        );
        state.step(true, false, false, false);
        assert_eq!(state.frame, simw::WEAPON_ARM_DEPLOY_SPEED);
        let deployed = wa.sync_state(&state, 1.0);
        assert_eq!(
            ffx(&deployed),
            vec![(4109, 201), (4109, 202)],
            "deploy frame 0 must emit 4109 on 201/202"
        );
        assert!(
            sounds(&deployed).contains(&"c00000056"),
            "am7420 deploy frame 0 must emit Arm_HShot_Open c00000056, got {:?}",
            sounds(&deployed)
        );
        deploy_cues.extend(sounds(&deployed).into_iter().map(str::to_string));

        let mut at_f20 = Vec::new();
        for _ in 0..19 {
            state.step(true, false, false, false);
            let events = wa.sync_state(&state, 1.0);
            deploy_cues.extend(sounds(&events).into_iter().map(str::to_string));
            if state.frame == 20.0 {
                at_f20 = events;
            }
        }
        assert_eq!(state.phase, simw::WeaponArmPhase::Deploying);
        assert_eq!(state.frame, 20.0);
        assert_eq!(
            ffx(&at_f20),
            vec![(98, 201), (98, 202)],
            "deploy frame 20 must emit 98 on 201/202"
        );

        for _ in 0..279 {
            state.step(true, false, false, false);
            let events = wa.sync_state(&state, 1.0);
            deploy_cues.extend(sounds(&events).into_iter().map(str::to_string));
        }
        assert_eq!(state.phase, simw::WeaponArmPhase::Deployed);
        assert_eq!(state.frame, 0.0);
        assert_eq!(
            deploy_cues
                .iter()
                .filter(|cue| cue.as_str() == "c00000056")
                .count(),
            1,
            "deploy must fire Arm_HShot_Open exactly once across the full 300-frame clip, got {deploy_cues:?}"
        );
        assert!(
            !deploy_cues.iter().any(|cue| cue == "c00000057"),
            "stow sound must not fire during deploy, got {deploy_cues:?}"
        );

        state.step(true, false, true, false);
        assert_eq!(state.phase, simw::WeaponArmPhase::Ready);
        assert_eq!(state.frame, 0.0);
        state.on_fired();
        assert_eq!(state.phase, simw::WeaponArmPhase::Firing);
        assert_eq!(state.frame, 0.0);
        let _ = wa.sync_state(&state, 1.0);

        for _ in 0..60 {
            state.step(true, false, false, false);
            let _ = wa.sync_state(&state, 1.0);
        }
        assert_eq!(state.phase, simw::WeaponArmPhase::Deployed);
        assert_eq!(state.frame, 0.0);

        state.step(true, true, false, true);
        assert_eq!(state.phase, simw::WeaponArmPhase::Stowing);
        assert!(wa.sync_state(&state, 1.0).is_empty());
        state.step(true, false, false, false);
        let stowing = wa.sync_state(&state, 1.0);
        assert!(
            sounds(&stowing).contains(&"c00000057"),
            "am7420 stow frame 0 must emit Arm_HShot_close c00000057, got {:?}",
            sounds(&stowing)
        );
        let mut stow_cues: Vec<String> = sounds(&stowing).into_iter().map(str::to_string).collect();
        for _ in 0..299 {
            state.step(true, false, false, false);
            let events = wa.sync_state(&state, 1.0);
            stow_cues.extend(sounds(&events).into_iter().map(str::to_string));
        }
        assert_eq!(state.phase, simw::WeaponArmPhase::Stowed);
        assert_eq!(
            stow_cues
                .iter()
                .filter(|cue| cue.as_str() == "c00000057")
                .count(),
            1,
            "stow must fire Arm_HShot_close exactly once across the full 300-frame clip, got {stow_cues:?}"
        );
        assert!(
            !stow_cues.iter().any(|cue| cue == "c00000056"),
            "deploy sound must not fire during stow, got {stow_cues:?}"
        );
    }

    /// `am7020` is the only melee weapon arm (`am7510..7540` are laser cannons, not blades).
    /// It has no `a00_002` fire clip, so its `a00_006` 40-frame attack clip drives the
    /// unfolded sub-rig while the standard `BladeState` supplies the body lunge and hit
    /// window. Its part TAE anim 6 has no FFX; deploy anim 4 carries the 4109/98 effects.
    #[test]
    fn melee_weapon_arm_7020_attack_clip_and_blade_window() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;
        use acvd_data::generated::ctrl::AcCtrlParam;
        use acvd_sim::collision::Collision;
        use acvd_sim::input::InputFrame;
        use acvd_sim::motion::{step_tick, AcMotion, BladePhase};

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)
            .expect("design 6001")
            .data;
        let arm = Armament::from_design(design);
        assert!(arm.weapon_arm, "design 6001 must use a weapon arm");
        assert_eq!(arm.weapon_arm_gun.kind, Kind::Blade);
        let blade = arm.weapon_arm_gun.blade.expect("am7020 blade spec");
        assert_eq!(blade.hit_radius, 10.0);
        assert_eq!(blade.blade_radius, 4.0);
        assert_eq!(blade.max_hits, 1);
        assert_eq!(blade.max_map_hits, 1, "am7020 bulletblade +0x22");
        assert!(blade.physical, "am7020 is a KE physical blade");

        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built
            .placements
            .iter()
            .find(|p| p.column == "arms")
            .expect("arms placement");
        let (_, rig) = acvd_render::rigged_model(&disc, arms_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(&disc, arms_pl, &rig, &joints, leg_type);
        let wa = anims.weapon_arm.as_mut().expect("weapon_arm rig loaded");
        assert!(wa.fire.is_none(), "am7020_a has no a00_002 fire clip");
        assert_eq!(
            wa.attack.as_ref().map(|a| a.frames),
            Some(40),
            "am7020 attack clip a00_006 is 40 frames"
        );

        let mut state = simw::WeaponArmState {
            phase: simw::WeaponArmPhase::Deployed,
            frame: 0.0,
            barrel: 0,
            deploy_frames: 300.0,
            stow_frames: 300.0,
        };
        state.on_fired();
        let events = wa.sync_state(&state, 1.0);
        assert_eq!(state.phase, simw::WeaponArmPhase::Firing);
        assert_eq!(wa.phase, WeaponArmPhase::Firing);
        assert_eq!(wa.active_clip().frames, 40);
        assert_eq!(wa.tae_anim, Some(wa.base + 6));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, pose::TaeFired::Ffx { .. })),
            "am7020 attack TAE anim 6 has no FFX; deploy anim 4 carries them"
        );

        let launch = BladeLaunch {
            hand_idx: 0,
            body_action: 221,
            physical: blade.physical,
            target: None,
            target_valid: true,
            hit_radius: blade.hit_radius,
            blade_radius: blade.blade_radius,
            max_hits: blade.max_hits,
            max_map_hits: blade.max_map_hits,
            near_hit_only: blade.near_hit_only,
            decay_power: blade.decay_power,
            decay_recoil: blade.decay_recoil,
            damage_type: arm.weapon_arm_gun.damage_type,
            damage_power: arm.weapon_arm_gun.damage_power,
            damage_recoil: arm.weapon_arm_gun.damage_recoil,
            trail_fx: arm.weapon_arm_gun.fx.bullet,
            hit_low_fx: arm.weapon_arm_gun.fx.hit_low,
            hit_hi_fx: arm.weapon_arm_gun.fx.hit_hi,
            hit_low_se: arm.weapon_arm_gun.hit_se.low,
            hit_hi_se: arm.weapon_arm_gun.hit_se.hi,
        };
        let mut motion = AcMotion::new(AcCtrlParam::calculate(design));
        assert!(motion.start_blade(launch));
        let mut pos = Vec3::ZERO;
        let collision = Collision::default();
        let mut saw_swing = false;
        for _ in 0..120 {
            step_tick(&mut motion, &InputFrame::default(), &mut pos, &collision);
            if motion.blade.as_ref().map(|b| b.phase) == Some(BladePhase::Swing) {
                saw_swing = true;
                break;
            }
        }
        assert!(
            saw_swing,
            "am7020 body BladeState must reach its swing hit window"
        );
    }

    /// Garage View used to call `WeaponArmRig::tick` with a fractional render delta. It now
    /// feeds the same 60 Hz accumulator, so 60/144/240 FPS reach `Deployed` within one tick.
    #[test]
    fn garage_weapon_arm_tick_is_frame_rate_independent() {
        fn anim(frames: u32) -> ani::Anim {
            ani::Anim {
                magic: ani::NAMED,
                frames,
                quantized: false,
                scale_quantized: false,
                euler: false,
                vectors: 0,
                keys: 0,
                bones: Vec::new(),
            }
        }
        fn rig(frames: u32) -> WeaponArmRig {
            WeaponArmRig {
                joints: Vec::new(),
                skeleton: anim(frames),
                stowed: anim(5),
                deploy: Some(anim(frames)),
                stow: Some(anim(frames)),
                deployed: Some(anim(60)),
                fire: None,
                ready: Some(anim(60)),
                attack: None,
                base: 0,
                tae: None,
                tae_anim: None,
                tae_frame: 0.0,
                tae_events: Vec::new(),
                phase: WeaponArmPhase::Stowed,
                frame: 0.0,
                blade_attack: false,
                blade_body: false,
                blade_frame: 0.0,
                blade_side: 0,
                blade_sweep: [Quat::IDENTITY; 2],
                blade_base: Vec::new(),
                accum: 0.0,
            }
        }
        fn duration(frames: u32, dt: f32) -> f32 {
            let mut rig = rig(frames);
            let mut elapsed = 0.0;
            for _ in 0..10_000 {
                rig.tick(true, false, false, dt * 60.0);
                elapsed += dt;
                if rig.phase == WeaponArmPhase::Deployed {
                    return elapsed;
                }
            }
            panic!("garage deploy did not finish for {frames} at dt {dt}");
        }
        for frames in [290, 300, 320] {
            let expected = frames as f32 / 60.0;
            for dt in [1.0 / 60.0, 1.0 / 144.0, 1.0 / 240.0] {
                let got = duration(frames, dt);
                assert!(
                    (got - expected).abs() <= 1.0 / 60.0 + 1e-4,
                    "garage {frames} frames at dt {dt}: {got} vs {expected}"
                );
            }
        }
    }

    /// Deterministic sampling of `am7020` `a00_004`: the blade-hinge bones must not jump
    /// when the stored quaternion crosses the 180-degree sign flip at f92/f93, and the deploy
    /// end must meet `a00_001`'s last frame at the `Deploying -> Deployed` boundary.
    #[test]
    fn melee_weapon_arm_7020_deploy_clip_is_continuous() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)
            .expect("design 6001")
            .data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built
            .placements
            .iter()
            .find(|p| p.column == "arms")
            .expect("arms placement");
        let (_, rig) = acvd_render::rigged_model(&disc, arms_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(&disc, arms_pl, &rig, &joints, leg_type);
        let wa = anims.weapon_arm.as_mut().expect("weapon_arm rig loaded");
        let deploy = wa.deploy.as_ref().expect("am7020 deploy clip");
        let deployed = wa.deployed.as_ref().expect("am7020 deployed clip");
        assert_eq!(deploy.frames, 300, "am7020 a00_004");
        assert_eq!(deployed.frames, 60, "am7020 a00_001");

        let angle = |a: [f32; 4], b: [f32; 4]| {
            let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3])
                .abs()
                .min(1.0);
            2.0 * dot.acos().to_degrees()
        };
        for name in ["l_armwepunit_06", "r_armwepunit_06"] {
            let bone = wa
                .skeleton
                .bones
                .iter()
                .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                .unwrap_or_else(|| panic!("{name} in am7020 skeleton"));
            let track = &deploy.bones[bone].track;
            let mut prev_q = None;
            let mut prev_t = None;
            for half in 0..(deploy.frames * 2) {
                let frame = half as f32 * 0.5;
                let q = track.rotation(frame).expect("rotation");
                let t = track.translation(frame).expect("translation");
                if let (Some(pq), Some(pt)) = (prev_q, prev_t) {
                    let step = angle(pq, q);
                    assert!(step < 45.0, "{name} rotation snap at f{frame}: {step} deg");
                    let dist = (Vec3::from(t) - Vec3::from(pt)).length();
                    assert!(dist < 1.0, "{name} translation snap at f{frame}: {dist} m");
                }
                prev_q = Some(q);
                prev_t = Some(t);
            }

            let last_deploy = deploy.frames.saturating_sub(1) as f32;
            let last_deployed = deployed.frames.saturating_sub(1) as f32;
            let qa = deploy.bones[bone].track.rotation(last_deploy).unwrap();
            let qb = deployed.bones[bone].track.rotation(last_deployed).unwrap();
            assert!(
                angle(qa, qb) < 10.0,
                "{name} deploy/deployed boundary rotation: {} deg",
                angle(qa, qb)
            );
            let ta = deploy.bones[bone].track.translation(last_deploy).unwrap();
            let tb = deployed.bones[bone]
                .track
                .translation(last_deployed)
                .unwrap();
            let boundary = (Vec3::from(ta) - Vec3::from(tb)).length();
            assert!(
                boundary < 0.05,
                "{name} deploy/deployed boundary translation: {boundary} m"
            );
        }

        // Drive the authoritative clock at 144 FPS and run the live presentation sync. The
        // transition must land on `a00_001`'s last frame, not frame 0. The traced 60 Hz
        // clip step makes the 300-frame clip take five seconds, independent of request +8.
        let mut state = simw::WeaponArmState::for_part(7020);
        let mut accum = 0.0;
        let mut request = true;
        let dt = 1.0 / 144.0;
        let mut elapsed = 0.0;
        for _ in 0..1000 {
            simw::advance_weapon_arm_clock(&mut state, &mut accum, dt, true, request, false, false);
            request = false;
            elapsed += dt;
            let _ = wa.sync_state(&state, dt * 60.0);
            if state.phase == simw::WeaponArmPhase::Deployed {
                break;
            }
        }
        assert_eq!(state.phase, simw::WeaponArmPhase::Deployed);
        assert_eq!(wa.phase, WeaponArmPhase::Deployed);
        assert_eq!(
            wa.frame,
            wa.deployed
                .as_ref()
                .map_or(0, |c| c.frames.saturating_sub(1)) as f32
        );
        assert!(
            (elapsed - 5.0).abs() <= 1.0 / 60.0,
            "144 FPS deploy took {elapsed} s"
        );
    }

    /// Ranged `am7420` uses the cat-10 9420 WEAPONSFX row: muzzle `f722` on the two primary
    /// arm muzzles (`101/102`), cartridge `f1269`; that model has no dedicated casing
    /// dummies, so the shot path falls back to those muzzles.
    #[test]
    fn ranged_weapon_arm_7420_muzzle_and_cartridge_path() {
        let g = gun(9420);
        assert_eq!(g.kind, Kind::Rigid);
        assert_eq!(g.fx.muzzle, 722);
        assert_eq!(g.fx.cartridge, 1269);
        assert_eq!(weapon_arm_muzzle_ids(7420), &[101, 102]);
        assert!(
            weapon_arm_cartridge_ids(7420).is_empty(),
            "am7420 has no dedicated casing dummies"
        );
        assert_eq!(
            weapon_arm_cartridge_ids(7220),
            &[111, 112, 113, 114, 115, 116],
            "am7220 missile tubes have the 111..116 casing/tube dummies"
        );
    }

    /// The hand-arm aim needs a `gun_$(LR)` `*_arm01` joint and its LockMin/MaxX from
    /// `param/jcondata.bin`; without them `apply_recoil` has nothing to turn.
    #[test]
    fn hand_arm_aim_notes_the_jcondata_shoulder() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 5001)
            .expect("design 5001")
            .data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built
            .placements
            .iter()
            .find(|p| p.column == "arms")
            .expect("arms placement");
        let (_, rig) = acvd_render::rigged_model(&disc, arms_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(&disc, arms_pl, &rig, &joints, leg_type);
        for hand in [Hand::Right, Hand::Left] {
            let aim = &anims.aim[hand as usize];
            assert!(
                aim.shoulder.is_some(),
                "{hand:?} arm aim must find a gun_$(LR) *_arm01 shoulder"
            );
            assert!(
                aim.limit > 1.0 && aim.limit <= 90.0,
                "{hand:?} aim limit {} must come from LockMin/MaxX",
                aim.limit
            );
            assert!(
                !aim.sniper,
                "the starter rifle must turn the gun_ arm, not the sniper_ control"
            );
            let shoulder = aim.shoulder.unwrap();
            assert!(
                anims
                    .recoil_bones
                    .iter()
                    .any(|b| b.entity == shoulder && b.hand == hand && !b.sniper),
                "{hand:?} shoulder must also be a gun recoil bone, or the turn is never written"
            );
        }
    }

    /// The 360 deploy switch closes the two hand slots through `0x82853660`, which only plays
    /// the hand weapon's own `a00_003` clip; it never reparents or hides the weapon. Returning
    /// to `Stowed` plays the authored `a00_001` clip again.
    #[test]
    fn weapon_arm_folds_and_reopens_hand_weapon_clips_in_place() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6009)
            .expect("design 6009")
            .data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let hand_pl = built
            .placements
            .iter()
            .find(|p| p.column == "armwep_r")
            .expect("right hand weapon placement");
        let (_, rig) = acvd_render::rigged_model(&disc, hand_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(&disc, hand_pl, &rig, &joints, leg_type);
        let hand = anims
            .rigs
            .iter()
            .find(|r| !r.bay)
            .expect("right hand weapon rig");
        assert_eq!(hand.playback.role, 0, "starts on a00_000");
        assert!(hand.playback.has(1), "has authored a00_001 deploy");
        assert!(hand.playback.has(3), "has authored a00_003 stow");

        anims.sync_weapon_arm_hand_weapons(true, 0.0);
        let hand = anims.rigs.iter().find(|r| !r.bay).unwrap();
        assert_eq!(hand.playback.role, 3, "deploy folds with a00_003");
        assert!(hand.playback.playing);

        anims.sync_weapon_arm_hand_weapons(true, 1.0);
        let hand = anims.rigs.iter().find(|r| !r.bay).unwrap();
        assert!(hand.playback.frame >= 1.0, "the fold clip advances");
        let end = hand.playback.frames[3] - 1.0;
        let fold_frames = hand.playback.frames[3] as usize;
        for _ in 0..fold_frames {
            anims.sync_weapon_arm_hand_weapons(true, 1.0);
        }
        let hand = anims.rigs.iter().find(|r| !r.bay).unwrap();
        assert!(!hand.playback.playing);
        assert_eq!(hand.playback.frame, end, "holds the authored folded pose");

        anims.sync_weapon_arm_hand_weapons(false, 0.0);
        let hand = anims.rigs.iter().find(|r| !r.bay).unwrap();
        assert_eq!(hand.playback.role, 1, "stow reopens with a00_001");
        assert!(hand.playback.playing);
        assert_eq!(hand.playback.frame, 0.0);
    }

    /// A stowed weapon arm must leave the main hand-arm chain to `pose::animate` and the
    /// hand-weapon aim/recoil path. The folded weapon-unit bones are the only ones the
    /// stowed `am*_a` clip still owns.
    #[test]
    fn stowed_weapon_arm_preserves_hand_aim_ik() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;

        fn step_stowed(
            mut anims: ResMut<WeaponAnims>,
            mut posed: Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
        ) {
            if let Some(wa) = anims.weapon_arm.as_ref() {
                wa.apply(&mut posed);
            }
            anims.apply_recoil(0.0, [false, false], &mut posed);
        }

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6009)
            .expect("design 6009")
            .data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built
            .placements
            .iter()
            .find(|p| p.column == "arms")
            .expect("arms placement");
        let (_, rig) = acvd_render::rigged_model(&disc, arms_pl.model.path, &|_| {
            assemble::place_of(&[], None)
        })
        .expect("rigged_model");
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let mut anims = WeaponAnims::default();
        anims.load(&disc, arms_pl, &rig, &joints, leg_type);
        assert!(
            !anims.weapon_arm_owns_chain(),
            "a stowed weapon arm must leave the arm chain to pose::animate and the hand aim IK"
        );
        let right_shoulder = anims.aim[Hand::Right as usize]
            .shoulder
            .expect("right gun shoulder");
        assert!(
            anims.aim[Hand::Left as usize].shoulder.is_some(),
            "left gun shoulder"
        );
        assert_eq!(
            anims.weapon_arm.as_ref().expect("weapon_arm rig").phase,
            WeaponArmPhase::Stowed
        );

        let mut main = Vec::new();
        let mut units = Vec::new();
        for &(entity, bone) in &anims.weapon_arm.as_ref().unwrap().joints {
            let name = anims.weapon_arm.as_ref().unwrap().skeleton.bones[bone]
                .rest
                .as_ref()
                .expect("bone rest")
                .name
                .as_str();
            if name.contains("_armwepunit") {
                units.push((entity, name.to_string()));
            } else if ["_arm01", "_arm02", "_arm03", "_arm04", "_arm05", "_armhand"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            {
                main.push((entity, name.to_string()));
            }
        }
        assert_eq!(units.len(), 28, "am7420 folded unit bones");
        assert_eq!(main.len(), 12, "both hand chains (arm01..armhand)");

        let body_pose = Transform::from_rotation(Quat::from_rotation_z(0.37));
        for &entity in &joints {
            world.entity_mut(entity).insert((body_pose, ClipJoint));
        }
        // Synthetic body pose stands in for `pose::animate`; only the stowed weapon unit
        // may replace it. The right shoulder is then aimed by the hand-weapon controller.
        let before: Vec<_> = main
            .iter()
            .map(|(e, _)| (*e, *world.get::<Transform>(*e).unwrap()))
            .collect();
        let unit_before: Vec<_> = units
            .iter()
            .map(|(e, _)| (*e, *world.get::<Transform>(*e).unwrap()))
            .collect();
        let aim = &mut anims.aim[Hand::Right as usize];
        aim.step(true, AIM_RAISE);
        aim.frame = Some(AimFrame {
            parent: Quat::IDENTITY,
            barrel: Vec3::NEG_Z,
            aim: Vec3::X,
        });
        anims.kick(Hand::Right, false);
        world.insert_resource(anims);

        let mut schedule = Schedule::default();
        schedule.add_systems(step_stowed);
        schedule.run(&mut world);

        for (entity, before_tf) in &before {
            let after = world.get::<Transform>(*entity).unwrap();
            if *entity == right_shoulder {
                assert_ne!(
                    after, before_tf,
                    "the right arm01 shoulder must take the hand-weapon aim turn"
                );
            } else {
                assert_eq!(
                    after, before_tf,
                    "main arm chain must keep the body pose while the weapon arm is stowed"
                );
            }
        }
        assert!(
            unit_before
                .iter()
                .all(|(entity, _)| *world.get::<Transform>(*entity).unwrap() != body_pose),
            "the folded weapon-unit bones must keep their stowed clip pose"
        );
    }

    fn weapon_arm_7020_for_test(disc: &Disc) -> Option<WeaponAnims> {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)?.data;
        let built = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let arms_pl = built.placements.iter().find(|p| p.column == "arms")?;
        let (_, rig) =
            acvd_render::rigged_model(disc, arms_pl.model.path, &|_| assemble::place_of(&[], None))
                .ok()?;
        let mut world = World::new();
        let joints: Vec<Entity> = (0..rig.bones.len())
            .map(|_| world.spawn_empty().id())
            .collect();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(disc, arms_pl, &rig, &joints, leg_type);
        anims.weapon_arm.as_ref()?;
        Some(anims)
    }

    fn blade_action_221(phase: acvd_sim::motion::BladePhase) -> acvd_sim::motion::BladeAction {
        blade_action_221_side(phase, 0)
    }

    fn blade_action_221_side(
        phase: acvd_sim::motion::BladePhase,
        hand_idx: usize,
    ) -> acvd_sim::motion::BladeAction {
        use acvd_sim::motion::{BladeAction, BladeLaunch};
        BladeAction {
            launch: BladeLaunch {
                hand_idx,
                body_action: 221,
                physical: true,
                target: None,
                target_valid: true,
                hit_radius: 10.0,
                blade_radius: 4.0,
                max_hits: 1,
                max_map_hits: 1,
                near_hit_only: false,
                decay_power: 0.5,
                decay_recoil: 0.5,
                damage_type: acvd_sim::damage::DamageType::Ke,
                damage_power: 1000.0,
                damage_recoil: 100.0,
                trail_fx: 0,
                hit_low_fx: 0,
                hit_hi_fx: 0,
                hit_low_se: 0,
                hit_hi_se: 0,
            },
            phase,
            timer: 0.0,
            anim_timer: 0.0,
            max_dash_ticks: 0.0,
            entry_speed_tick: 0.0,
            pitch: 0.0,
            target_pos: None,
            air_start: false,
            downward: false,
            trail_spawned: false,
            hit_entities: Vec::new(),
            hit_props: Vec::new(),
        }
    }

    /// Vendetta action 221: `a00_006` starts at BladePhase::Swing entry (frame 0), advances
    /// one 60 Hz frame per tick, holds its 40th frame through the body recovery, and only
    /// returns to the deployed arm after `BladeState` ends.
    #[test]
    fn weapon_arm_action_221_plays_a00_006_at_swing_start() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let mut anims = weapon_arm_7020_for_test(&disc).expect("am7020 weapon arm rig");
        let mut wa = anims.weapon_arm.take().expect("weapon_arm rig");
        assert_eq!(
            wa.attack.as_ref().map(|a| a.frames),
            Some(40),
            "allow the 40-frame a00_006 attack clip"
        );
        let mut state = simw::WeaponArmState::for_part(7020);
        state.phase = simw::WeaponArmPhase::Deployed;

        let mut blade = blade_action_221(acvd_sim::motion::BladePhase::Charge);
        let _ = wa.sync_state_blade(&state, Some(&blade), Some([Quat::IDENTITY; 2]), 1.0);
        assert_eq!(
            wa.phase,
            WeaponArmPhase::Deployed,
            "charge is not the attack"
        );
        assert_ne!(
            wa.active_clip().frames,
            40,
            "a00_006 must not start during charge"
        );

        blade.phase = acvd_sim::motion::BladePhase::Swing;
        let events = wa.sync_state_blade(&state, Some(&blade), Some([Quat::IDENTITY; 2]), 1.0);
        assert_eq!(wa.phase, WeaponArmPhase::Firing);
        assert_eq!(wa.frame, 0.0, "swing entry must show a00_006 frame 0");
        assert_eq!(wa.active_clip().frames, 40);
        assert_eq!(wa.tae_anim, Some(wa.base + 6));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, pose::TaeFired::Ffx { .. })),
            "am7020 attack TAE anim 6 has no FFX"
        );

        let _ = wa.sync_state_blade(&state, Some(&blade), Some([Quat::IDENTITY; 2]), 1.0);
        assert_eq!(wa.frame, 1.0);
        for _ in 0..100 {
            let _ = wa.sync_state_blade(&state, Some(&blade), Some([Quat::IDENTITY; 2]), 1.0);
        }
        assert_eq!(wa.frame, 39.0, "a00_006 must hold its 40th frame");

        blade.phase = acvd_sim::motion::BladePhase::Recovery;
        let _ = wa.sync_state_blade(&state, Some(&blade), Some([Quat::IDENTITY; 2]), 1.0);
        assert_eq!(
            wa.frame, 39.0,
            "recovery must not restart or stretch a00_006"
        );

        let _ = wa.sync_state_blade(&state, None, None, 1.0);
        assert_eq!(wa.phase, WeaponArmPhase::Deployed);
        assert_eq!(wa.frame, wa.deployed_end());

        // Body clip follow-through: `a01_120/121` can still be on screen after BladeState
        // ends, so keep the latest sweep applied until the call site reports that clip gone.
        let sweep = [Quat::from_rotation_y(0.7), Quat::from_rotation_y(-0.9)];
        let _ = wa.sync_state_blade(&state, None, Some(sweep), 1.0);
        assert!(
            wa.blade_body,
            "body clip follow-through must keep the sweep applied"
        );
        assert_eq!(wa.blade_sweep, sweep);
        let _ = wa.sync_state_blade(&state, None, None, 1.0);
        assert!(!wa.blade_body);
        assert_eq!(wa.blade_sweep, [Quat::IDENTITY; 2]);
    }

    /// Deterministic 210-tick Vendetta test. `a00_006` owns every non-root part bone: its
    /// static tracks hold the Deployed rack (`*_armroot`, `*_arm01..*_armhand`,
    /// `*_armwepunit_01..06`) and its moving `*_armwepunit_07` tracks slide the blade. The
    /// body `a01_156` clip rotates `c_center`/`core_01`, so the locked rack + stowed guns sweep
    /// as one unit while `*_armhand` keeps its relation to `*_armwepunit_01`.
    #[test]
    fn am7020_vendetta_locks_rack_and_blade_sweeps_45_deg_in_torso_space() {
        fn anim_local(clip: &ani::Anim, rest: &ani::Anim, bone: usize, frame: f32) -> Transform {
            let frame = frame.clamp(0.0, clip.frames.saturating_sub(1) as f32);
            let rest_bone = rest.bones.get(bone).and_then(|b| b.rest.as_ref());
            let track = clip.bones.get(bone).map(|b| &b.track);
            let rotation = track
                .and_then(|t| t.rotation(frame))
                .or_else(|| rest_bone.map(|r| ani::euler_quat(r.euler)))
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let translation = track
                .and_then(|t| t.translation(frame))
                .unwrap_or(rest_bone.map(|r| r.translation).unwrap_or([0.0; 3]));
            let scale = track
                .and_then(|t| t.scale(frame))
                .unwrap_or(rest_bone.map(|r| r.scale).unwrap_or([1.0; 3]));
            pose::to_transform(
                Vec3::from(translation),
                Quat::from_array(rotation),
                Vec3::from(scale),
            )
        }

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let body_binder = "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx";
        let body_rest = clip_from_disc(&disc, &format!("{body_binder}|a01_000.ani"))
            .expect("body a01_000 rest skeleton");
        let body_swing = clip_from_disc(&disc, &format!("{body_binder}|a01_156.ani"))
            .expect("physical blade body a01_156");
        assert_eq!(body_swing.frames, 210, "physical body swing length");

        let mut anims = weapon_arm_7020_for_test(&disc).expect("am7020 weapon arm rig");
        let mut wa = anims.weapon_arm.take().expect("weapon_arm rig");
        let attack = wa.attack.clone().expect("a00_006 attack clip");
        assert_eq!(attack.frames, 40, "a00_006 length");
        let base: Vec<Transform> = wa
            .joints
            .iter()
            .map(|&(_, bone)| wa.sample_joint_at(&attack, bone, 0.0))
            .collect();
        wa.phase = WeaponArmPhase::Firing;
        wa.blade_attack = true;
        wa.blade_base = base.clone();

        let bone = |name: &str| {
            wa.skeleton
                .bones
                .iter()
                .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                .unwrap_or_else(|| panic!("{name} in am7020 skeleton"))
        };
        let l_unit01 = bone("l_armwepunit_01");
        let l_unit06 = bone("l_armwepunit_06");
        let l_unit07 = bone("l_armwepunit_07");
        let l_hand = bone("l_armhand");
        let part_local = |wa: &WeaponArmRig, bone: usize| -> Transform {
            let index = wa
                .joints
                .iter()
                .position(|&(_, b)| b == bone)
                .unwrap_or_else(|| panic!("{bone} must be in the a00_006 joint map"));
            wa.blade_joint_transform(index, bone)
                .unwrap_or_else(|| panic!("{bone} must be owned by a00_006"))
        };
        let body_world = |name: &str, frame: f32| -> Transform {
            let mut index = body_rest
                .bones
                .iter()
                .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                .unwrap_or_else(|| panic!("{name} in body skeleton"));
            let mut chain = Vec::new();
            loop {
                chain.push(index);
                match body_rest.bones[index].rest.as_ref().and_then(|r| r.parent) {
                    Some(parent) => index = parent as usize,
                    None => break,
                }
            }
            chain.iter().rev().fold(Transform::IDENTITY, |world, &i| {
                world * anim_local(&body_swing, &body_rest, i, frame)
            })
        };
        let part_worlds = |wa: &WeaponArmRig, left: bool, body_frame: f32| -> Vec<Transform> {
            let mut worlds = vec![Transform::IDENTITY; wa.skeleton.bones.len()];
            let (root_index, root_name, first, last) = if left {
                (0, "l_kata", 1, 26)
            } else {
                (26, "r_kata", 27, wa.skeleton.bones.len())
            };
            worlds[root_index] = body_world(root_name, body_frame);
            for i in first..last {
                let Some(parent) = wa.skeleton.bones[i].rest.as_ref().and_then(|r| r.parent) else {
                    continue;
                };
                if !wa.joints.iter().any(|&(_, bone)| bone == i) {
                    continue;
                }
                worlds[i] = worlds[parent as usize] * part_local(wa, i);
            }
            worlds
        };

        let mut rel0: Option<Transform> = None;
        let mut dir0: Option<Vec3> = None;
        let mut max_sweep = 0.0f32;
        let mut max_rel_rot = 0.0f32;
        let mut max_rel_pos = 0.0f32;
        let mut unit07_moved = false;
        for tick in 0..210usize {
            wa.blade_frame = (tick as f32).min(attack.frames.saturating_sub(1) as f32);
            for (index, &(_, bone)) in wa.joints.iter().enumerate() {
                let name = wa.skeleton.bones[bone]
                    .rest
                    .as_ref()
                    .map(|r| r.name.as_str())
                    .unwrap_or("?");
                let got = wa
                    .blade_joint_transform(index, bone)
                    .unwrap_or_else(|| panic!("{name} must be owned by a00_006"));
                if name.ends_with("_armwepunit_07") {
                    unit07_moved |= (got.translation - base[index].translation).length() > 1.0;
                    continue;
                }
                let rot = quat_angle_deg(base[index].rotation.to_array(), got.rotation.to_array());
                let pos = (got.translation - base[index].translation).length();
                assert!(
                    rot <= 0.05 && pos <= 1e-4,
                    "{name} left the Deployed rack at tick {tick}: {rot:.3} deg / {pos:.5} m"
                );
            }

            let worlds = part_worlds(&wa, true, tick as f32);
            let rel = Transform::from_matrix(
                worlds[l_unit01].to_matrix().inverse() * worlds[l_hand].to_matrix(),
            );
            if let Some(r0) = rel0 {
                max_rel_rot = max_rel_rot.max(quat_angle_deg(
                    r0.rotation.to_array(),
                    rel.rotation.to_array(),
                ));
                max_rel_pos = max_rel_pos.max((r0.translation - rel.translation).length());
            } else {
                rel0 = Some(rel);
            }
            let dir =
                (worlds[l_unit07].translation - worlds[l_unit06].translation).normalize_or_zero();
            if let Some(d0) = dir0 {
                max_sweep = max_sweep.max(d0.angle_between(dir).to_degrees());
            } else {
                dir0 = Some(dir);
            }
        }
        assert!(unit07_moved, "left a00_006 hinge must slide the blade");
        assert!(
            max_sweep > 45.0,
            "the locked rack must sweep the blade >45 deg in torso space: {max_sweep:.2} deg"
        );
        assert!(
            max_rel_rot <= 0.01 && max_rel_pos <= 1e-4,
            "armhand must stay fixed to armwepunit_01: {max_rel_rot:.3} deg / {max_rel_pos:.5} m"
        );
        assert_eq!(wa.blade_frame, 39.0, "a00_006 holds its 40th frame");

        let c_center = body_rest
            .bones
            .iter()
            .position(|b| b.rest.as_ref().is_some_and(|r| r.name == "c_center"))
            .expect("c_center");
        let q0 = anim_local(&body_swing, &body_rest, c_center, 0.0).rotation;
        let mut body_sweep = 0.0f32;
        for frame in 0..body_swing.frames {
            let q = anim_local(&body_swing, &body_rest, c_center, frame as f32).rotation;
            body_sweep = body_sweep.max(quat_angle_deg(q0.to_array(), q.to_array()));
        }
        assert!(
            body_sweep > 45.0,
            "a01_156 c_center must own the torso sweep: {body_sweep:.2} deg"
        );

        let mut state = simw::WeaponArmState::for_part(7020);
        state.phase = simw::WeaponArmPhase::Deployed;
        let _ = wa.sync_state_blade(&state, None, None, 1.0);
        assert_eq!(wa.phase, WeaponArmPhase::Deployed);
        assert_eq!(wa.frame, wa.deployed_end());
    }

    /// am7020's TAE anim 1 (deploy) still emits its authored FFX/SE, while attack anim 6 is
    /// silent: the blade swing FFX/SE come from the blade params, not the arm TAE.
    #[test]
    fn am7020_attack_has_no_tae_events_but_deploy_events_still_fire() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let mut anims = weapon_arm_7020_for_test(&disc).expect("am7020 weapon arm rig");
        let mut wa = anims.weapon_arm.take().expect("weapon_arm rig");
        let mut state = simw::WeaponArmState::for_part(7020);
        let mut deploy_events = Vec::new();
        state.step(true, true, false, false);
        deploy_events.extend(wa.sync_state(&state, 0.0));
        for _ in 0..300 {
            state.step(true, false, false, false);
            deploy_events.extend(wa.sync_state(&state, 1.0));
            if state.phase == simw::WeaponArmPhase::Deployed {
                break;
            }
        }
        assert!(
            deploy_events
                .iter()
                .any(|e| matches!(e, pose::TaeFired::Ffx { .. } | pose::TaeFired::Sound { .. })),
            "am7020 deploy TAE must still fire: {deploy_events:?}"
        );

        let blade = blade_action_221(acvd_sim::motion::BladePhase::Swing);
        let mut attack_events =
            wa.sync_state_blade(&state, Some(&blade), Some([Quat::IDENTITY; 2]), 1.0);
        for _ in 0..60 {
            attack_events.extend(wa.sync_state_blade(
                &state,
                Some(&blade),
                Some([Quat::IDENTITY; 2]),
                1.0,
            ));
        }
        assert_eq!(wa.phase, WeaponArmPhase::Firing);
        assert!(
            attack_events
                .iter()
                .all(|e| !matches!(e, pose::TaeFired::Ffx { .. } | pose::TaeFired::Sound { .. })),
            "am7020 attack TAE anim 6 must stay silent: {attack_events:?}"
        );
    }

    /// Drive the authoritative sim blade clock: the arm attack clip must still be playing
    /// (last frame) on the final body recovery tick, and end only when `BladeState` ends.
    #[test]
    fn vendetta_swing_ends_with_body_recovery() {
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::ctrl::AcCtrlParam;
        use acvd_sim::collision::Collision;
        use acvd_sim::input::InputFrame;
        use acvd_sim::motion::{step_tick, AcMotion};
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let mut anims = weapon_arm_7020_for_test(&disc).expect("am7020 weapon arm rig");
        let mut wa = anims.weapon_arm.take().expect("weapon_arm rig");
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)
            .expect("design 6001")
            .data;
        let launch = blade_action_221(acvd_sim::motion::BladePhase::Charge).launch;
        let mut motion = AcMotion::new(AcCtrlParam::calculate(design));
        assert!(motion.start_blade(launch));
        let mut pos = Vec3::ZERO;
        let collision = Collision::default();
        let mut state = simw::WeaponArmState::for_part(7020);
        state.phase = simw::WeaponArmPhase::Deployed;
        let mut last_attack_frame = 0.0;
        let mut attack_ticks = 0u32;
        let mut saw_recovery = false;
        for _ in 0..260 {
            step_tick(&mut motion, &InputFrame::default(), &mut pos, &collision);
            let blade = motion.blade.as_ref();
            let last = blade.is_some();
            if let Some(b) = blade {
                if b.phase == acvd_sim::motion::BladePhase::Recovery {
                    saw_recovery = true;
                }
            }
            let _ = wa.sync_state_blade(&state, blade, blade.map(|_| [Quat::IDENTITY; 2]), 1.0);
            if blade.is_some_and(|b| {
                matches!(
                    b.phase,
                    acvd_sim::motion::BladePhase::Swing | acvd_sim::motion::BladePhase::Recovery
                )
            }) {
                attack_ticks += 1;
                last_attack_frame = wa.frame;
                assert_eq!(wa.phase, WeaponArmPhase::Firing);
            }
            if !last {
                assert!(
                    saw_recovery,
                    "BladeState must pass through recovery before ending"
                );
                // The body physical clip is 210 ticks while a00_006 is 40; the arm clip
                // advances at 1.0x and holds its last frame through the body reelback.
                assert!(
                    last_attack_frame >= 25.0 && last_attack_frame <= 39.0,
                    "a00_006 must advance through the swing and hold through recovery: {last_attack_frame}"
                );
                if last_attack_frame < 39.0 {
                    assert!(
                        (last_attack_frame - (attack_ticks.saturating_sub(1) as f32)).abs() < 1e-3,
                        "a00_006 advances one frame per 60 Hz swing tick"
                    );
                }
                assert_eq!(
                    wa.phase,
                    WeaponArmPhase::Deployed,
                    "the arm returns to deployed only after the body recovery finishes"
                );
                break;
            }
        }
    }

    /// `pose::animate` must not write the weapon-arm chain while the arm rig owns it, so the
    /// body blade clip cannot fight `a00_006`. Stowed, the same joints take the body pose and
    /// the hand-weapon aim/recoil IK (the `Stowed` aim fix).
    #[test]
    fn body_clip_does_not_write_weapon_arm_chain() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;
        use std::time::Duration;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)
            .expect("design 6001")
            .data;
        let built_parts = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let mut loaded = Vec::new();
        let mut known = vec![None; built_parts.placements.len()];
        for (index, p) in built_parts.placements.iter().enumerate() {
            let places = assemble::root_places(p, &built_parts.placements, &known);
            let (meshes, rig) = acvd_render::rigged_model(&disc, p.model.path, &|root| {
                assemble::place_of(&places, root)
            })
            .expect("rigged_model");
            known[index] = Some(assemble::Stored {
                places,
                frames: rig.frames.clone(),
            });
            loaded.push(pose::Loaded {
                index,
                placement: p,
                meshes,
                rig,
            });
        }
        let mut built = pose::build(&disc, &loaded).expect("pose::build");
        let motion = built.motion.take().expect("body motion");
        let mut world = World::new();
        let ac = world.spawn_empty().id();
        let entities = pose::spawn_for_test(&mut world, ac, &built);
        world.insert_resource(motion);
        let mut time = Time::<()>::default();
        time.advance_by(Duration::from_secs_f32(1.0 / 60.0));
        world.insert_resource(time);

        let arms_li = loaded
            .iter()
            .position(|l| l.placement.column == "arms")
            .expect("arms placement");
        let arm = &loaded[arms_li];
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(&disc, arm.placement, &arm.rig, &entities, leg_type);
        let armed: Vec<Entity> = anims
            .weapon_arm
            .as_ref()
            .expect("weapon_arm rig")
            .joints
            .iter()
            .map(|(entity, _)| *entity)
            .collect();
        anims.weapon_arm.as_mut().unwrap().phase = WeaponArmPhase::Deployed;
        world.insert_resource(anims);

        let sentinel = Transform::from_translation(Vec3::new(1.0, 2.0, 3.0))
            .with_rotation(Quat::from_rotation_z(0.37));
        let driven: Vec<Entity> = entities
            .iter()
            .copied()
            .filter(|e| world.get::<Driven>(*e).is_some())
            .collect();
        for &e in &driven {
            world.entity_mut(e).insert(sentinel);
        }
        let armed_driven: Vec<Entity> = armed
            .iter()
            .copied()
            .filter(|e| world.get::<Driven>(*e).is_some())
            .collect();
        assert!(
            !armed_driven.is_empty(),
            "the weapon-arm rig must overlap body-driven arm joints"
        );

        let mut schedule = Schedule::default();
        schedule.add_systems(pose::animate);
        schedule.run(&mut world);
        for &e in &armed_driven {
            assert_eq!(
                *world.get::<Transform>(e).unwrap(),
                sentinel,
                "pose::animate wrote a weapon-arm-owned joint while Deployed"
            );
        }
        let non_armed_changed = driven
            .iter()
            .filter(|e| !armed.contains(e))
            .any(|e| *world.get::<Transform>(*e).unwrap() != sentinel);
        assert!(
            non_armed_changed,
            "the body clip must still pose other joints"
        );

        // Stowed: the arm chain returns to the body clip (hand-weapon aim IK can write it).
        world
            .resource_mut::<WeaponAnims>()
            .weapon_arm
            .as_mut()
            .unwrap()
            .phase = WeaponArmPhase::Stowed;
        for &e in &driven {
            world.entity_mut(e).insert(sentinel);
        }
        schedule.run(&mut world);
        assert!(
            armed_driven
                .iter()
                .any(|e| *world.get::<Transform>(*e).unwrap() != sentinel),
            "a stowed weapon arm must leave the main arm chain to pose::animate"
        );
    }

    /// `blade_sweep` is indexed left 0 / right 1, matching `body_arm_sweep`'s `["l", "r"]`
    /// order. Deriving a bool from `starts_with("l_")` maps l -> 1 and r -> 0, putting each
    /// side's delta on the other arm; this test pins the explicit mapping.
    #[test]
    fn with_sweep_applies_each_side_to_its_own_armwepunit_01() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let mut wa = weapon_arm_7020_for_test(&disc)
            .expect("am7020 weapon arm rig")
            .weapon_arm
            .take()
            .expect("weapon_arm rig");
        let bone = |name: &str| {
            wa.skeleton
                .bones
                .iter()
                .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                .unwrap_or_else(|| panic!("{name} in am7020 skeleton"))
        };
        let left = bone("l_armwepunit_01");
        let right = bone("r_armwepunit_01");
        let other = bone("l_armwepunit_02");
        let left_sweep = Quat::from_rotation_y(0.6);
        let right_sweep = Quat::from_rotation_z(-0.4);
        wa.blade_sweep = [left_sweep, right_sweep];
        let rest = Transform::from_rotation(Quat::from_rotation_x(0.2));
        assert_eq!(
            wa.with_sweep(left, rest).rotation,
            left_sweep * rest.rotation,
            "blade_sweep[0] must own l_armwepunit_01"
        );
        assert_eq!(
            wa.with_sweep(right, rest).rotation,
            right_sweep * rest.rotation,
            "blade_sweep[1] must own r_armwepunit_01"
        );
        assert_ne!(
            wa.with_sweep(left, rest).rotation,
            right_sweep * rest.rotation,
            "l_armwepunit_01 must not take the right sweep"
        );
        assert_eq!(
            wa.with_sweep(other, rest),
            rest,
            "only *_armwepunit_01 takes the shoulder sweep"
        );
    }

    /// `body_arm_sweep` returns each side's `*_kata`-space `now * start^-1` delta, X-mirrored
    /// into Bevy exactly like `pose::to_transform`, and holds the last authored delta past the
    /// clip end: `BladeState` runs 210 ticks while `a01_120` is 135 frames, so the recovery
    /// must not fall back to identity.
    #[test]
    fn body_arm_sweep_is_bevy_mirrored_and_holds_past_the_clip() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let binder = "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx";
        let rest = clip_from_disc(&disc, &format!("{binder}|a01_000.ani")).expect("body rest");
        let clip = clip_from_disc(&disc, &format!("{binder}|a01_120.ani")).expect("a01_120");
        let end = clip.frames.saturating_sub(1) as f32;
        let last = WeaponArmRig::body_arm_sweep(&clip, &rest, end);
        let held = WeaponArmRig::body_arm_sweep(&clip, &rest, end + 200.0);
        assert_eq!(held, last, "recovery frames must hold the last body delta");
        let mut saw_split = false;
        for (side, prefix) in ["l", "r"].into_iter().enumerate() {
            let chain = |frame: f32| {
                let mut q = Quat::IDENTITY;
                for bone in ["arm01", "arm02"] {
                    let name = format!("{prefix}_{bone}");
                    let index = rest
                        .bones
                        .iter()
                        .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                        .unwrap_or_else(|| panic!("{name} in body skeleton"));
                    let rotation = clip
                        .bones
                        .get(index)
                        .and_then(|b| b.track.rotation(frame))
                        .or_else(|| {
                            rest.bones[index]
                                .rest
                                .as_ref()
                                .map(|r| ani::euler_quat(r.euler))
                        })
                        .expect("arm rotation");
                    q *= Quat::from_array(rotation);
                }
                q
            };
            let mirror = |d: Quat| Quat::from_xyzw(d.x, -d.y, -d.z, d.w);
            let start = chain(0.0);
            let mut max_delta = 0.0f32;
            for frame in 0..clip.frames {
                let sweep = WeaponArmRig::body_arm_sweep(&clip, &rest, frame as f32);
                let d = (chain(frame as f32) * start.inverse()).normalize();
                assert_eq!(
                    sweep[side],
                    mirror(d),
                    "{prefix}_arm01..arm02 delta must be X-mirrored into Bevy space at f{frame}"
                );
                max_delta = max_delta.max(sweep[side].angle_between(Quat::IDENTITY).to_degrees());
                saw_split |= sweep[0] != sweep[1];
            }
            assert!(
                max_delta > 10.0,
                "{prefix}_arm01..arm02 must animate a >10 deg kata-space sweep, got {max_delta:.1}"
            );
            let d_end = (chain(end) * start.inverse()).normalize();
            assert_eq!(
                last[side],
                mirror(d_end),
                "{prefix}_arm01..arm02 end delta must be X-mirrored into Bevy space"
            );
        }
        assert!(
            saw_split,
            "a01_120 authors separate left and right arm tracks"
        );
    }

    /// Vendetta `a00_006` translates only the `*_armwepunit_07` hinges. The 360 weapon-arm
    /// clip-set table (`0x83714048` row 7, key `(2,2)`) selects acmotion rows 309/311 ->
    /// body clips `a01_120/121`, whose `l/r_arm01..arm02` tracks carry the wide slash. The
    /// part rig transfers each side's X-mirrored kata-space delta to its own
    /// `*_armwepunit_01`, so the whole deployed arm (units 01..07 + folded stowed-gun chain)
    /// sweeps while `*_armhand` keeps its rack relation to unit 01. A Right click must carry
    /// `r_armwepunit_07` across the torso front toward the left, and a Left click the mirror.
    #[test]
    fn vendetta_blade_crosses_the_front_and_rack_stays_locked() {
        use crate::assemble;
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        use acvd_data::generated::assembly::AC_ASSEMBLY_DESIGN_ST_SLOTS;
        use std::time::Duration;

        fn apply_weapon_arm(
            anims: Option<Res<WeaponAnims>>,
            mut posed: Query<(&mut Transform, Option<&Driven>), With<ClipJoint>>,
        ) {
            if let Some(wa) = anims.as_ref().and_then(|a| a.weapon_arm.as_ref()) {
                wa.apply(&mut posed);
            }
        }

        fn world_tf(world: &World, entity: Entity) -> Transform {
            let mut m = Mat4::IDENTITY;
            let mut at = Some(entity);
            while let Some(e) = at {
                if let Some(tf) = world.get::<Transform>(e) {
                    m = tf.to_matrix() * m;
                }
                at = world.get::<ChildOf>(e).map(|c| c.parent());
            }
            Transform::from_matrix(m)
        }

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)
            .expect("design 6001")
            .data;
        let built_parts = assemble::assemble(AC_ASSEMBLY_DESIGN_ST_SLOTS, design);
        let mut loaded = Vec::new();
        let mut known = vec![None; built_parts.placements.len()];
        for (index, p) in built_parts.placements.iter().enumerate() {
            let places = assemble::root_places(p, &built_parts.placements, &known);
            let (meshes, rig) = acvd_render::rigged_model(&disc, p.model.path, &|root| {
                assemble::place_of(&places, root)
            })
            .expect("rigged_model");
            known[index] = Some(assemble::Stored {
                places,
                frames: rig.frames.clone(),
            });
            loaded.push(pose::Loaded {
                index,
                placement: p,
                meshes,
                rig,
            });
        }
        let mut built = pose::build(&disc, &loaded).expect("pose::build");
        let mut motion = built.motion.take().expect("body motion");
        motion
            .play(&disc, 120, false, 1.0, [0.0; 8])
            .expect("weapon-arm body clip 310 (acmotion row 310)");

        let mut world = World::new();
        let ac = world.spawn_empty().id();
        let entities = pose::spawn_for_test(&mut world, ac, &built);
        for &e in &entities {
            world.entity_mut(e).insert(ClipJoint);
        }

        let arms_li = loaded
            .iter()
            .position(|l| l.placement.column == "arms")
            .expect("arms placement");
        let first = built.first_joint(arms_li).expect("arms joint range");
        let arm_entities: Vec<Entity> =
            entities[first..first + loaded[arms_li].rig.bones.len()].to_vec();
        let leg_type = part_field(design.legs as i64, 3, "leg_type") as u8;
        let mut anims = WeaponAnims::default();
        anims.load(
            &disc,
            loaded[arms_li].placement,
            &loaded[arms_li].rig,
            &arm_entities,
            leg_type,
        );
        let state = simw::WeaponArmState::for_part(7020);
        let torso_bone = motion
            .skeleton
            .bones
            .iter()
            .position(|b| b.rest.as_ref().is_some_and(|r| r.name == "c_center"))
            .expect("c_center body bone");
        world.insert_resource(anims);
        world.insert_resource(motion);
        let mut time = Time::<()>::default();
        time.advance_by(Duration::from_secs_f32(1.0 / 60.0));
        world.insert_resource(time);
        let mut schedule = Schedule::default();
        schedule.add_systems((pose::animate, apply_weapon_arm).chain());

        let socket = |name: &str| {
            let anims = world.resource::<WeaponAnims>();
            let wa = anims.weapon_arm.as_ref().expect("weapon arm rig");
            wa.joints
                .iter()
                .find(|(_, bone)| {
                    wa.skeleton.bones[*bone]
                        .rest
                        .as_ref()
                        .is_some_and(|r| r.name == name)
                })
                .map(|(entity, _)| *entity)
                .unwrap_or_else(|| panic!("{name} socket"))
        };
        let right_unit01 = socket("r_armwepunit_01");
        let right_unit06 = socket("r_armwepunit_06");
        let right_unit07 = socket("r_armwepunit_07");
        let left_unit01 = socket("l_armwepunit_01");
        let left_unit06 = socket("l_armwepunit_06");
        let left_unit07 = socket("l_armwepunit_07");
        let left_hand = socket("l_armhand");
        let torso = entities
            .iter()
            .copied()
            .find(|e| {
                world
                    .get::<Driven>(*e)
                    .is_some_and(|d| d.bone == torso_bone)
            })
            .expect("c_center entity");
        let units01 = [right_unit01, left_unit01];

        let mut results = [(0.0f32, 0.0f32, 0.0f32); 2];
        let mut tips = [(Vec3::ZERO, Vec3::ZERO, Vec3::ZERO, 0usize, false); 2];
        for side in 0..2 {
            let blade = blade_action_221_side(acvd_sim::motion::BladePhase::Swing, side);
            {
                let mut anims = world.resource_mut::<WeaponAnims>();
                let wa = anims.weapon_arm.as_mut().expect("weapon arm rig");
                wa.blade_attack = false;
                wa.blade_body = false;
                wa.blade_frame = 0.0;
                wa.phase = WeaponArmPhase::Deployed;
                wa.frame = 0.0;
            }
            world.resource_mut::<Motion>().frame = 0.0;
            let rest_torso = world_tf(&world, torso).rotation;
            let mut dirs: [Option<Vec3>; 2] = [None, None];
            let mut max_sweep = [0.0f32; 2];
            let mut max_unit01 = [0.0f32; 2];
            let mut base_unit01: [Option<Quat>; 2] = [None, None];
            let mut max_rel_rot = 0.0f32;
            let mut max_rel_pos = 0.0f32;
            let mut max_torso = 0.0f32;
            let mut rel0: Option<Mat4> = None;
            let mut tip_start: Option<Vec3> = None;
            let mut tip_end = Vec3::ZERO;
            let mut tip_extreme = Vec3::ZERO;
            let mut tip_extreme_frame = 0usize;
            let mut tip_crossed_front = false;
            for tick in 0..=140 {
                let sweep = {
                    let m = world.resource::<Motion>();
                    WeaponArmRig::body_arm_sweep(&m.clip, &m.skeleton, tick as f32)
                };
                {
                    let mut anims = world.resource_mut::<WeaponAnims>();
                    let wa = anims.weapon_arm.as_mut().expect("weapon arm rig");
                    let _ = wa.sync_state_blade(&state, Some(&blade), Some(sweep), 1.0);
                }
                world.resource_mut::<Motion>().frame = tick as f32;
                world
                    .resource_mut::<Time<()>>()
                    .advance_by(Duration::from_secs_f32(1.0 / 60.0));
                schedule.run(&mut world);

                let torso_tf = world_tf(&world, torso);
                max_torso = max_torso.max(quat_angle_deg(
                    rest_torso.to_array(),
                    torso_tf.rotation.to_array(),
                ));
                let inv_torso = torso_tf.rotation.inverse();
                for (s, (unit06, unit07)) in
                    [(right_unit06, right_unit07), (left_unit06, left_unit07)]
                        .into_iter()
                        .enumerate()
                {
                    let hilt = world_tf(&world, unit06).translation;
                    let tip = world_tf(&world, unit07).translation;
                    let dir = inv_torso * (tip - hilt).normalize_or_zero();
                    if let Some(d0) = dirs[s] {
                        max_sweep[s] = max_sweep[s].max(d0.angle_between(dir).to_degrees());
                    } else {
                        dirs[s] = Some(dir);
                    }
                    if s == side {
                        let tip_local = inv_torso * (tip - torso_tf.translation);
                        match tip_start {
                            Some(start) => {
                                let toward_other = if side == 0 {
                                    tip_local.x < tip_extreme.x
                                } else {
                                    tip_local.x > tip_extreme.x
                                };
                                if toward_other {
                                    tip_extreme = tip_local;
                                    tip_extreme_frame = tick;
                                }
                                // The pressed blade must cross the torso centre line in
                                // front of the body (Bevy forward is -Z).
                                if start.x * tip_local.x < 0.0 && tip_local.z < 0.0 {
                                    tip_crossed_front = true;
                                }
                            }
                            None => {
                                tip_start = Some(tip_local);
                                tip_extreme = tip_local;
                            }
                        }
                        tip_end = tip_local;
                    }
                    let local = world
                        .get::<Transform>(units01[s])
                        .expect("unit01 transform")
                        .rotation;
                    match base_unit01[s] {
                        Some(base) => {
                            max_unit01[s] = max_unit01[s]
                                .max(quat_angle_deg(base.to_array(), local.to_array()));
                        }
                        None => base_unit01[s] = Some(local),
                    }
                }
                let rel = world_tf(&world, left_unit01).to_matrix().inverse()
                    * world_tf(&world, left_hand).to_matrix();
                if let Some(r0) = rel0 {
                    let prev = Transform::from_matrix(r0);
                    let now = Transform::from_matrix(rel);
                    max_rel_rot = max_rel_rot.max(quat_angle_deg(
                        prev.rotation.to_array(),
                        now.rotation.to_array(),
                    ));
                    max_rel_pos = max_rel_pos.max((prev.translation - now.translation).length());
                } else {
                    rel0 = Some(rel);
                }
            }
            results[side] = (max_sweep[side], max_unit01[side], max_sweep[1 - side]);
            tips[side] = (
                tip_start.expect("pressed blade tip sampled"),
                tip_end,
                tip_extreme,
                tip_extreme_frame,
                tip_crossed_front,
            );
            assert!(
                max_rel_rot <= 0.5 && max_rel_pos <= 0.005,
                "side {side}: armhand must stay fixed to armwepunit_01: {max_rel_rot:.3} deg / {max_rel_pos:.5} m"
            );
            assert!(
                max_torso > 20.0,
                "side {side}: body clip must still twist c_center, got {max_torso:.1} deg"
            );
        }
        for (side, label, blade, target) in [
            (0, "right", "r_armwepunit_07", "left"),
            (1, "left", "l_armwepunit_07", "right"),
        ] {
            let (sweep, unit01, other) = results[side];
            assert!(
                sweep > 45.0,
                "Vendetta {label} blade direction must sweep >45 deg in torso space, got {sweep:.1} deg"
            );
            assert!(
                unit01 > 45.0,
                "Vendetta {label} deployed armwepunit_01 must rotate >45 deg, got {unit01:.1} deg"
            );
            assert!(
                other > 10.0,
                "Vendetta {label} opposite blade arm must cock back, got {other:.1} deg"
            );
            let (start, end, extreme, extreme_frame, crossed) = tips[side];
            let start_side = start.x.signum();
            assert_ne!(
                start_side, 0.0,
                "Vendetta {label} blade must start off the torso centre line: {start:?}"
            );
            assert!(
                extreme.x * start_side < 0.0,
                "Vendetta {label} click must swing {blade} toward the {target}: start {start:?}, extreme {extreme:?} at f{extreme_frame}, end {end:?}"
            );
            assert!(
                crossed,
                "Vendetta {label} click must swing {blade} across the front of the torso: start {start:?}, extreme {extreme:?} at f{extreme_frame}, end {end:?}"
            );
        }
    }

    /// Hit rows resolve to the disc FX + SE pairs: laser 746/9028/9521, physical blade/pile
    /// 500/9027/9700, kick 135/9027/9202. The SE ids are the three pairs called out by the 360
    /// `bullethitseparam` blade/pile/kick rows.
    #[test]
    fn melee_hit_fx_and_se_rows_match_360() {
        let (laser_fx, laser_se) = fx_and_hit_se_for(50210);
        assert_eq!(laser_fx.hit_low, 746);
        assert_eq!(laser_fx.hit_hi, 746);
        assert_eq!(laser_se.low, 9028);
        assert_eq!(laser_se.hi, 9521);

        let (phys_fx, phys_se) = fx_and_hit_se_for(52810);
        assert_eq!(phys_fx.hit_low, 500);
        assert_eq!(phys_se.low, 9027);
        assert_eq!(phys_se.hi, 9700);

        let (kick_fx, kick_se) = fx_and_hit_se_for(99000);
        assert_eq!(kick_fx.hit_low, 135);
        assert_eq!(kick_se.low, 9027);
        assert_eq!(kick_se.hi, 9202);
    }

    /// Every melee FFX id used by the blade/pile/kick hit path exists in the common effects
    /// binder, so no swing/hit spawns a missing effect.
    #[test]
    fn every_melee_ffx_id_exists_in_disc() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        for id in [135, 500, 746, 4104, 4211, 4216] {
            let path = format!("sfx/acv_commoneffects.ffxbnd|f{id:07}.ffx");
            let bytes = vfs::open(&disc, &path)
                .unwrap_or_else(|e| panic!("missing melee FFX {id} at {path}: {e:#}"));
            acvd_formats::ffx::read(&bytes).unwrap_or_else(|e| panic!("bad FFX {id}: {e:#}"));
        }
    }

    /// The trail FFX transform is rebuilt from the animated hardpoint every swing tick, so a
    /// rotating hand moves the tip instead of leaving the effect at the swing-start point.
    #[test]
    fn blade_trail_follows_animated_tip() {
        let hilt = GlobalTransform::from(Transform::from_translation(Vec3::new(2.0, 5.0, -3.0)));
        let turned = GlobalTransform::from(
            Transform::from_translation(Vec3::new(2.0, 5.0, -3.0))
                .with_rotation(Quat::from_rotation_y(0.9)),
        );
        let a = blade_trail_transform(&hilt, 10.0);
        let b = blade_trail_transform(&turned, 10.0);
        let expected = Vec3::new(2.0, 5.0, -3.0) + Quat::from_rotation_y(0.9) * Vec3::NEG_Z * 10.0;
        assert!(
            (a.translation - Vec3::new(2.0, 5.0, -13.0)).length() < 1e-4,
            "tip must extend along the weapon -Z: {:?}",
            a.translation
        );
        assert!(
            (b.translation - expected).length() < 1e-4,
            "the tip must follow the animated hardpoint rotation: {:?} vs {expected:?}",
            b.translation
        );
        let seg = blade_segment(&hilt, 10.0);
        assert!((seg.hilt - Vec3::new(2.0, 5.0, -3.0)).length() < 1e-4);
        assert!((seg.length() - 10.0).abs() < 1e-4);
        assert!((seg.tip - Vec3::new(2.0, 5.0, -13.0)).length() < 1e-4);
        let seg_turned = blade_segment(&turned, 10.0);
        assert!(
            (seg_turned.tip - expected).length() < 1e-4,
            "the FFX hilt..tip follows the animated hardpoint"
        );
        assert!(
            (a.translation - b.translation).length() > 5.0,
            "a swinging hand must move the trail tip"
        );
    }

    /// The am7020 weapon arm's melee preload list carries the `shoot=80` swing cue and its
    /// `9027/9700` contact SEs (`acweaponsoundparam` -> `bullethitseparam`).
    #[test]
    fn melee_preload_cues_include_swing_and_hit_events() {
        use acvd_data::generated::ac_unit::PARAM_ACASSEMBLYDRAWING_BIN;
        let design = &find(PARAM_ACASSEMBLYDRAWING_BIN, 6001)
            .expect("design 6001")
            .data;
        let cues = Armament::from_design(design).melee_preload_cues();
        assert!(cues.contains(&"w00000080".to_string()), "{cues:?}");
        assert!(cues.contains(&"w00009027".to_string()), "{cues:?}");
        assert!(cues.contains(&"w00009700".to_string()), "{cues:?}");
    }

    fn clip_from_disc(disc: &Disc, path: &str) -> Option<ani::Anim> {
        let data = vfs::open(disc, path).ok()?;
        ani::read(&data).ok()
    }

    fn quat_angle_deg(a: [f32; 4], b: [f32; 4]) -> f32 {
        let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3])
            .abs()
            .min(1.0);
        2.0 * dot.acos().to_degrees()
    }

    #[test]
    fn melee_animation_tracks_have_no_single_frame_jumps() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let clips = [
            "model/ac/parts/arm/am7020/am7020_a.bnd.dcx|a00_004.ani",
            "model/ac/parts/arm/am7020/am7020_a.bnd.dcx|a00_006.ani",
            "model/ac/parts/hand/hr0150/hr0150_a.bnd.dcx|a00_010.ani",
            "model/ac/parts/hand/hr0150/hr0150_a.bnd.dcx|a00_011.ani",
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_020.ani",
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_021.ani",
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_022.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_100.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_105.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_110.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_300.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_301.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_302.ani",
            "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx|a01_303.ani",
        ];
        for path in clips {
            let Some(clip) = clip_from_disc(&disc, path) else {
                continue;
            };
            for (bone, b) in clip.bones.iter().enumerate() {
                let track = &b.track;
                let mut prev_q: Option<[f32; 4]> = None;
                let mut prev_t: Option<Vec3> = None;
                for half in 0..=clip.frames * 2 {
                    let frame = half as f32 * 0.5;
                    let q = track.rotation(frame).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                    let t = track
                        .translation(frame)
                        .map(Vec3::from)
                        .unwrap_or(Vec3::ZERO);
                    if let (Some(pq), Some(pt)) = (prev_q, prev_t) {
                        let rot = quat_angle_deg(pq, q);
                        let dt = (t - pt).length();
                        assert!(
                            rot <= 30.0,
                            "{path} bone {bone} rotation jump {rot:.1} deg at f{frame}"
                        );
                        assert!(
                            dt <= 0.5,
                            "{path} bone {bone} translation jump {dt:.2} m at f{frame}"
                        );
                    }
                    prev_q = Some(q);
                    prev_t = Some(t);
                }
            }
        }
    }

    /// The hand-blade sub-rig is selected by the weapon's own TAE, not by a BladePhase ->
    /// binder-entry guess. `own000150.tae` anim 4 starts `a00_010` at f5 and `a00_011` at
    /// f105; `own002810.tae` anim 4 starts `a00_020` at f0 and `a00_021` at f120. Both clips
    /// play to their authored last frame; the first extension is never cut by the 12-tick
    /// BladeState swing window, and the last retraction is allowed to finish after the body
    /// action ends.
    #[test]
    fn hand_blade_clips_follow_authored_tae_cues() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let load = |path: &str| clip_from_disc(&disc, path).expect(path);
        let tae_of = |part: u32| -> Vec<(u32, u32)> {
            let path = format!("tae/ac/weapon/armunit/own{part:06}.tae");
            let data = vfs::open(&disc, &path).unwrap_or_else(|e| panic!("{path}: {e:#}"));
            let tae = tae::read(&data).expect("TAE");
            let anim = tae.animation(4).expect("weapon anim 4");
            anim.events
                .iter()
                .filter(|e| e.kind == 109)
                .filter_map(|e| Some((e.start_frame, e.param_u32(0)?)))
                .collect()
        };
        assert_eq!(
            tae_of(150),
            vec![(5, 10), (105, 11)],
            "hr0150 authored extension/retraction cues"
        );
        assert_eq!(
            tae_of(2810),
            vec![(0, 20), (120, 21)],
            "hr2810 authored extension/swing cues"
        );

        let make = |binder: &str, cues: &[(u32, u32)]| -> WeaponRig {
            let skeleton = load(&format!(
                "model/ac/parts/hand/{binder}/{binder}_a.bnd.dcx|a00_000.ani"
            ));
            let mut clips: [Option<ani::Anim>; 3] = [None, None, None];
            let mut blade_cues = Vec::new();
            let mut ids: Vec<u32> = Vec::new();
            for &(start, id) in cues {
                if !ids.contains(&id) {
                    ids.push(id);
                    let role = ids.len() - 1;
                    clips[role] = Some(load(&format!(
                        "model/ac/parts/hand/{binder}/{binder}_a.bnd.dcx|a00_{id:03}.ani"
                    )));
                    blade_cues.push(BladeCue {
                        start: start as f32,
                        role,
                    });
                }
            }
            WeaponRig {
                hand: Hand::Right,
                bay: false,
                retired: false,
                playback: Playback::new(false, [0; 4]),
                body: false,
                joints: Vec::new(),
                skeleton,
                clips: [None, None, None, None],
                blade_clips: clips,
                blade_cues,
                blade_clock: 0.0,
                blade_active: false,
                blade_role: None,
                blade_frame: None,
                blade_applied: None,
                blade_prev: Vec::new(),
                blade_blend: 1.0,
            }
        };

        let cues15 = tae_of(150);
        let mut pile = make("hr0150", &cues15);
        for clock in 1..5 {
            pile.play_blade(clock as f32, 1.0);
            assert_eq!(pile.blade_role, None, "hr0150 waits for f5");
        }
        pile.play_blade(5.0, 1.0);
        assert_eq!(pile.blade_role, Some(0));
        assert_eq!(pile.blade_frame, Some(0.0));
        pile.play_blade(18.0, 1.0);
        assert_eq!(
            pile.blade_role,
            Some(0),
            "hr0150 must still be extending at BladeState swing end"
        );
        pile.play_blade(34.0, 1.0);
        assert_eq!(pile.blade_frame, Some(29.0), "a00_010 reaches frame 29");
        pile.play_blade(104.0, 1.0);
        assert_eq!(pile.blade_frame, Some(29.0), "a00_010 holds its last frame");
        pile.play_blade(105.0, 1.0);
        assert_eq!(pile.blade_role, Some(1), "a00_011 starts at authored f105");
        pile.play_blade(134.0, 1.0);
        assert_eq!(pile.blade_frame, Some(29.0), "a00_011 reaches frame 29");
        pile.finish_blade(1.0);
        assert_eq!(pile.blade_role, None, "the finished pile returns to normal");

        let cues28 = tae_of(2810);
        let mut blade = make("hr2810", &cues28);
        blade.play_blade(1.0, 1.0);
        assert_eq!(blade.blade_role, Some(0), "a00_020 starts at f0");
        blade.play_blade(13.0, 1.0);
        assert_eq!(blade.blade_frame, Some(13.0), "a00_020 reaches frame 13");
        blade.play_blade(18.0, 1.0);
        assert_eq!(
            blade.blade_role,
            Some(0),
            "a00_020 must not be chopped into a00_021 at BladeState swing end"
        );
        blade.play_blade(119.0, 1.0);
        assert_eq!(
            blade.blade_frame,
            Some(13.0),
            "a00_020 holds its authored extension pose"
        );
        blade.play_blade(120.0, 1.0);
        assert_eq!(blade.blade_role, Some(1), "a00_021 starts at authored f120");
        blade.play_blade(239.0, 1.0);
        assert_eq!(blade.blade_frame, Some(119.0), "a00_021 reaches frame 119");
        blade.finish_blade(1.0);
        assert_eq!(
            blade.blade_role, None,
            "a00_021 is allowed to finish after the body action ends"
        );
        assert_eq!(
            load("model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_022.ani").frames,
            45,
            "a00_022 remains the authored third-stage/retraction clip"
        );

        // The physical blade body action is 210 ticks (`a01_154..157`, BladeState gates are
        // only the 12-tick hit window and 30-tick recovery). Drive the live weapon TAE clock
        // across that whole span: a00_020 holds f0..119, a00_021 starts at f120 and reaches
        // its 120th frame 30 ticks after the body action ends. anim 6's a00_000 reset event is
        // not part of the weapon TAE anim 4 timeline, so it must not shortcut the sequence.
        let mut sequence = make("hr2810", &cues28);
        for clock in 0..210u32 {
            sequence.play_blade(clock as f32, 1.0);
            if clock < 120 {
                assert_eq!(sequence.blade_role, Some(0), "a00_020 at TAE clock {clock}");
                assert_eq!(
                    sequence.blade_frame,
                    Some((clock as f32).min(13.0)),
                    "a00_020 frame at TAE clock {clock}"
                );
            } else {
                assert_eq!(sequence.blade_role, Some(1), "a00_021 at TAE clock {clock}");
                assert_eq!(
                    sequence.blade_frame,
                    Some((clock - 120) as f32),
                    "a00_021 frame at TAE clock {clock}"
                );
            }
        }
        assert_eq!(
            sequence.blade_role,
            Some(1),
            "a00_021 is still playing when the 210-tick body a01_156 clip ends"
        );
        assert_eq!(sequence.blade_frame, Some(89.0));
        for _ in 0..29 {
            sequence.finish_blade(1.0);
        }
        assert_eq!(
            sequence.blade_frame,
            Some(118.0),
            "a00_021 is allowed to run to its authored last frame after BladeState"
        );
        sequence.finish_blade(1.0);
        assert_eq!(
            sequence.blade_role, None,
            "only after a00_021 finishes does the hand rig fall back to a00_000"
        );
    }

    #[test]
    fn weapon_arm_attack_missing_translation_tracks_use_rest_not_zero() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let mut anims = weapon_arm_7020_for_test(&disc).expect("am7020 weapon arm rig");
        let wa = anims.weapon_arm.as_mut().expect("weapon_arm rig");
        let attack = wa.attack.clone().expect("a00_006 attack clip");
        wa.frame = 0.0;
        for name in ["l_armhand", "r_armhand", "l_arm02", "r_arm02"] {
            let bone = wa
                .skeleton
                .bones
                .iter()
                .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                .unwrap_or_else(|| panic!("{name} skeleton bone"));
            let tf = wa.sample_joint(&attack, bone);
            assert!(
                tf.translation.length() > 0.1,
                "{name} was zeroed by a missing a00_006 translation track: {:?}",
                tf.translation
            );
        }
    }

    #[test]
    fn weapon_arm_attack_entry_matches_deployed_pose() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let load = |path: &str| clip_from_disc(&disc, path).expect(path);
        let deployed = load("model/ac/parts/arm/am7020/am7020_a.bnd.dcx|a00_001.ani");
        let attack = load("model/ac/parts/arm/am7020/am7020_a.bnd.dcx|a00_006.ani");
        for bone in 0..deployed.bones.len().min(attack.bones.len()) {
            let a = deployed.bones[bone]
                .track
                .rotation(deployed.frames.saturating_sub(1) as f32)
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let b = attack.bones[bone]
                .track
                .rotation(0.0)
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            assert!(
                quat_angle_deg(a, b) <= 30.0,
                "arm attack entry bone {bone} rotation snaps {:.1} deg",
                quat_angle_deg(a, b)
            );
            let ta = deployed.bones[bone]
                .track
                .translation(deployed.frames.saturating_sub(1) as f32)
                .map(Vec3::from)
                .unwrap_or(Vec3::ZERO);
            let tb = attack.bones[bone]
                .track
                .translation(0.0)
                .map(Vec3::from)
                .unwrap_or(Vec3::ZERO);
            assert!(
                (ta - tb).length() <= 0.5,
                "arm attack entry bone {bone} translation snaps {:.2} m",
                (ta - tb).length()
            );
        }
    }

    #[test]
    fn blade_extension_clips_have_rotation_continuity() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let clips = [
            "model/ac/parts/arm/am7020/am7020_a.bnd.dcx|a00_006.ani",
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_020.ani",
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_021.ani",
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_022.ani",
            "model/ac/parts/hand/hr0150/hr0150_a.bnd.dcx|a00_010.ani",
            "model/ac/parts/hand/hr0150/hr0150_a.bnd.dcx|a00_011.ani",
        ];
        for path in clips {
            let Some(clip) = clip_from_disc(&disc, path) else {
                continue;
            };
            for (bone, b) in clip.bones.iter().enumerate() {
                let track = &b.track;
                let mut prev_q: Option<[f32; 4]> = None;
                let mut prev_t: Option<Vec3> = None;
                for half in 0..=clip.frames * 2 {
                    let frame = half as f32 * 0.5;
                    let q = track.rotation(frame).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                    let t = track
                        .translation(frame)
                        .map(Vec3::from)
                        .unwrap_or(Vec3::ZERO);
                    if let (Some(pq), Some(pt)) = (prev_q, prev_t) {
                        let rot = quat_angle_deg(pq, q);
                        assert!(
                            rot < 60.0,
                            "{path} bone {bone} rotation snap {rot} deg at f{frame}"
                        );
                        let dt = (t - pt).length();
                        assert!(
                            dt < 1.0,
                            "{path} bone {bone} translation snap {dt} m at f{frame}"
                        );
                    }
                    prev_q = Some(q);
                    prev_t = Some(t);
                }
            }
        }
    }

    /// Programmatic audit of the disc `.ani` tracks behind the melee contract: each body
    /// `acmotion` clip carries the torso/arm chain, while `am7020` `a00_006` carries only the
    /// left/right `*_armwepunit_07` blade-hinge translation and leaves every other bone on its
    /// 1-key bind track. The latter must never overwrite the moving body tracks.
    #[test]
    fn disc_melee_ani_tracks_match_the_360_body_subrig_split() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let load = |path: &str| clip_from_disc(&disc, path).expect(path);
        let bone = |clip: &ani::Anim, name: &str| -> usize {
            clip.bones
                .iter()
                .position(|b| b.rest.as_ref().is_some_and(|r| r.name == name))
                .unwrap_or_else(|| panic!("{name} bone"))
        };
        let stats = |clip: &ani::Anim, index: usize| -> (usize, f32, f32) {
            let Some(first) = clip.bones[index].track.keys.first() else {
                return (0, 0.0, 0.0);
            };
            let q = |k: &ani::Key| {
                if clip.euler {
                    ani::euler_quat(k.rotation)
                } else {
                    ani::quat(k.rotation)
                }
            };
            let first_q = q(first);
            let mut max_ang = 0.0f32;
            let mut max_pos = 0.0f32;
            for k in &clip.bones[index].track.keys[1..] {
                let kq = q(k);
                let dot = first_q
                    .iter()
                    .zip(kq)
                    .map(|(a, b)| a * b)
                    .sum::<f32>()
                    .abs()
                    .clamp(0.0, 1.0);
                max_ang = max_ang.max(2.0 * dot.acos().to_degrees());
                if let (Some(a), Some(z)) = (k.translation, first.translation) {
                    let d = Vec3::new(a[0][0] - z[0][0], a[0][1] - z[0][1], a[0][2] - z[0][2]);
                    max_pos = max_pos.max(d.length());
                }
            }
            (clip.bones[index].track.keys.len(), max_ang, max_pos)
        };
        let moves = |clip: &ani::Anim, index: usize| {
            let (_, ang, pos) = stats(clip, index);
            ang > 1.0 || pos > 0.001
        };

        let body = "model/ac/motion/motion_ow_disarm/acv_2_ver0000/acv_2_ver0000_a.bnd.dcx";
        let body_skel = load(&format!("{body}|a01_000.ani"));
        for (id, frames) in [
            (150, 115),
            (151, 115),
            (152, 115),
            (153, 115),
            (154, 210),
            (155, 210),
            (156, 210),
            (157, 210),
            (172, 210),
            (173, 210),
            (174, 135),
            (175, 115),
            (176, 115),
        ] {
            let clip = load(&format!("{body}|a01_{id:03}.ani"));
            assert_eq!(clip.frames, frames, "a01_{id:03} authored length");
            let c_center = bone(&body_skel, "c_center");
            let (keys, ang, _) = stats(&clip, c_center);
            assert!(
                keys > 1 && ang > 20.0,
                "a01_{id:03} must carry the moving torso track, keys={keys} ang={ang:.1} deg"
            );
            let moving = (0..clip.bones.len()).filter(|&i| moves(&clip, i)).count();
            assert!(
                moving >= 40,
                "a01_{id:03} must move the body skeleton, only {moving} moving tracks"
            );
        }

        // The Vendetta physical right-hand body clip owns the whole arm chain; a00_006 only
        // extends/retracts the blade hinge.
        let vendetta = load(&format!("{body}|a01_156.ani"));
        for name in [
            "r_kata",
            "r_arm01",
            "r_arm02",
            "r_arm03",
            "r_arm04",
            "r_armhand",
        ] {
            let index = bone(&body_skel, name);
            assert!(
                moves(&vendetta, index),
                "a01_156 must move {name}; a00_006 must not own the main arm chain"
            );
        }

        let arm = "model/ac/parts/arm/am7020/am7020_a.bnd.dcx";
        let arm_skel = load(&format!("{arm}|a00_000.ani"));
        let attack = load(&format!("{arm}|a00_006.ani"));
        assert_eq!(attack.frames, 40, "am7020 a00_006 authored length");
        let moving: Vec<&str> = (0..attack.bones.len())
            .filter(|&i| moves(&attack, i))
            .map(|i| {
                arm_skel.bones[i]
                    .rest
                    .as_ref()
                    .map_or("?", |r| r.name.as_str())
            })
            .collect();
        assert_eq!(
            moving,
            vec!["l_armwepunit_07", "r_armwepunit_07"],
            "a00_006 may only move the two blade hinges"
        );
        let right = bone(&arm_skel, "r_armwepunit_07");
        let (keys, ang, pos) = stats(&attack, right);
        assert_eq!(keys, 36, "r_armwepunit_07 translation keys");
        assert!(ang <= 1.0, "a00_006 must not rotate the blade hinge");
        assert!(
            (pos - 2.7069).abs() < 0.01,
            "r_armwepunit_07 extends 2.7069 m, got {pos:.4} m"
        );
        let static_tracks = (0..attack.bones.len())
            .filter(|&i| !moves(&attack, i))
            .count();
        assert_eq!(
            static_tracks, 50,
            "a00_006 still carries 50 static 1-key bind tracks"
        );
        for name in [
            "l_kata",
            "r_kata",
            "l_arm01",
            "l_arm02",
            "l_armhand",
            "r_arm01",
            "r_arm02",
            "r_armhand",
        ] {
            let index = bone(&arm_skel, name);
            assert!(
                !moves(&attack, index),
                "a00_006 static {name} must not overwrite the moving body track"
            );
        }

        for (binder, entry, frames, moving_min) in [
            ("hr0150", "a00_010.ani", 30, 1),
            ("hr0150", "a00_011.ani", 30, 2),
            ("hr2810", "a00_020.ani", 14, 4),
            ("hr2810", "a00_021.ani", 120, 4),
            ("hr2810", "a00_022.ani", 45, 4),
        ] {
            let path = format!("model/ac/parts/hand/{binder}/{binder}_a.bnd.dcx|{entry}");
            let clip = load(&path);
            assert_eq!(clip.frames, frames, "{binder} {entry} authored length");
            let moving = (0..clip.bones.len()).filter(|&i| moves(&clip, i)).count();
            assert!(
                moving >= moving_min,
                "{binder} {entry} moving tracks {moving} < {moving_min}"
            );
        }
    }

    /// `hr0150` `a00_010` is the pile extension clip: the `pile` bone advances 0.7717 m.
    #[test]
    fn pile_extension_clip_advances_0_77m() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let skel = clip_from_disc(
            &disc,
            "model/ac/parts/hand/hr0150/hr0150_a.bnd.dcx|a00_000.ani",
        )
        .expect("hr0150 skeleton");
        let clip = clip_from_disc(
            &disc,
            "model/ac/parts/hand/hr0150/hr0150_a.bnd.dcx|a00_010.ani",
        )
        .expect("hr0150 a00_010");
        let bone = skel
            .bones
            .iter()
            .position(|b| b.rest.as_ref().is_some_and(|r| r.name == "pile"))
            .expect("pile bone");
        let track = &clip.bones[bone].track;
        let first = track.translation(0.0).expect("first key");
        let max = (0..=clip.frames)
            .filter_map(|f| track.translation(f as f32))
            .map(|t| (Vec3::from(t) - Vec3::from(first)).length())
            .fold(0.0f32, f32::max);
        assert!(
            (max - 0.7717).abs() < 0.02,
            "pile extension must advance 0.7717 m, got {max}"
        );
    }

    /// `hr2810` `a00_021` is the physical-blade swing: the `blade` bone rotates and the
    /// `blade_joint_01` mechanism extends, so the hand weapon's blade actually swings.
    #[test]
    fn physical_blade_attack_clip_rotates_blade() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let Ok(disc) = Disc::open(&vfs::default_disc(&root)) else {
            return;
        };
        let skel = clip_from_disc(
            &disc,
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_000.ani",
        )
        .expect("hr2810 skeleton");
        let clip = clip_from_disc(
            &disc,
            "model/ac/parts/hand/hr2810/hr2810_a.bnd.dcx|a00_021.ani",
        )
        .expect("hr2810 a00_021");
        let blade = skel
            .bones
            .iter()
            .position(|b| b.rest.as_ref().is_some_and(|r| r.name == "blade"))
            .expect("blade bone");
        let q0 = clip.bones[blade]
            .track
            .rotation(0.0)
            .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let max_rot = (0..=clip.frames)
            .filter_map(|f| clip.bones[blade].track.rotation(f as f32))
            .map(|q| quat_angle_deg(q0, q))
            .fold(0.0f32, f32::max);
        assert!(
            max_rot > 45.0,
            "physical blade swing must rotate the blade bone, got {max_rot} deg"
        );
        let joint = skel
            .bones
            .iter()
            .position(|b| b.rest.as_ref().is_some_and(|r| r.name == "blade_joint_01"))
            .expect("blade_joint_01");
        let t0 = clip.bones[joint].track.translation(0.0).expect("first key");
        let max_tr = (0..=clip.frames)
            .filter_map(|f| clip.bones[joint].track.translation(f as f32))
            .map(|t| (Vec3::from(t) - Vec3::from(t0)).length())
            .fold(0.0f32, f32::max);
        assert!(max_tr > 0.5, "blade mechanism must extend, got {max_tr} m");
    }
}

/// Network visual projectile driven only by a server `FireEvent`; damage is authoritative on the
/// server and arrives as `DamageEvent`/`ProjectileHit`/`ProjectileExpire`.
#[derive(Component)]
pub(crate) struct NetProjectile {
    pub id: u32,
    pub flight: NetFlight,
    /// Impact / delete FFX and hit cue ids from the firing row (server hit/expire placement).
    pub hit_fx: i32,
    pub hit_low_fx: i32,
    pub hit_hi_fx: i32,
    pub hit_se: i16,
    pub delete_fx: i32,
    /// Sub-tick accumulator so visuals step at exactly 60 Hz regardless of render rate.
    pub acc: f32,
    /// Retired by a server hit/expire this frame; `step_net_projectiles` must not despawn again.
    pub dead: bool,
}

pub(crate) enum NetFlight {
    Projectile(simw::Projectile),
    Missile(simw::Missile),
}

impl NetFlight {
    pub fn position(&self) -> Vec3 {
        match self {
            Self::Projectile(p) => p.position,
            Self::Missile(m) => m.position,
        }
    }

    pub fn velocity(&self) -> Vec3 {
        match self {
            Self::Projectile(p) => p.velocity,
            Self::Missile(m) => m.velocity,
        }
    }

    pub fn set_state(&mut self, position: Vec3, velocity: Vec3) {
        match self {
            Self::Projectile(p) => {
                p.position = position;
                p.velocity = velocity;
            }
            Self::Missile(m) => {
                m.position = position;
                m.velocity = velocity;
            }
        }
    }

    fn step(&mut self) -> bool {
        match self {
            Self::Projectile(p) => p.step_tick().is_some(),
            Self::Missile(m) => m.step_tick(None).is_some(),
        }
    }
}

/// Spawns the deterministic visual round for one `FireEvent` using the shooter's gun row:
/// muzzle FFX + cartridge + sound, a glowing tracer, and the bullet follow FFX.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_net_projectile(
    commands: &mut Commands,
    assets: &Tracers,
    cues: &mut Cues,
    sources: &mut Assets<AudioSource>,
    event: &acvd_proto::FireEvent,
    gun: &simw::Gun,
) {
    if gun.kind == simw::Kind::Skip {
        return;
    }
    let origin = Vec3::new(
        acvd_proto::dequantize_coord(event.muzzle_pos[0]),
        acvd_proto::dequantize_coord(event.muzzle_pos[1]),
        acvd_proto::dequantize_coord(event.muzzle_pos[2]),
    );
    let dir = acvd_proto::dequantize_dir3(event.aim_dir).normalize_or_zero();
    if dir == Vec3::ZERO {
        return;
    }
    if gun.shoot > 0 {
        sound::shot(commands, cues, sources, gun.shoot, origin);
    }
    if gun.fx.muzzle > 0 {
        commands.spawn((
            Sfx::new(gun.fx.muzzle),
            Transform::from_translation(origin)
                .looking_to(-dir, Vec3::Y)
                .with_scale(Vec3::splat(MUZZLE_SCALE)),
        ));
    }
    if gun.fx.cartridge > 0 {
        commands.spawn((
            Sfx::new(gun.fx.cartridge),
            Transform::from_translation(origin).looking_to(-dir, Vec3::Y),
        ));
    }
    let shot = simw::Shot {
        id: acvd_sim::ids::ProjectileId(event.projectile_id),
        slot: acvd_sim::world::weapon_slot_of(event.weapon_slot),
        position: origin,
        dir,
        target: None,
        gun: *gun,
        seed: event.seed,
        barrel: event.barrel,
        group_index: 0,
        group_count: 1,
    };
    let owner = acvd_sim::ids::NetId(event.shooter.get());
    let (flight, material) = if gun.kind == simw::Kind::Missile {
        (
            NetFlight::Missile(simw::Missile::from_shot(&shot, owner)),
            assets.enemy_missile.clone(),
        )
    } else {
        let material = match gun.kind {
            simw::Kind::Energy => assets.enemy_energy.clone(),
            _ => assets.enemy_rigid.clone(),
        };
        (
            NetFlight::Projectile(simw::Projectile::from_shot(&shot, owner, event.fire_tick)),
            material,
        )
    };
    let tf = Transform::from_translation(origin).looking_to(dir, Vec3::Y);
    if gun.fx.bullet > 0 {
        commands
            .spawn((
                NetProjectile {
                    id: event.projectile_id,
                    flight,
                    hit_fx: gun.fx.hit,
                    hit_low_fx: gun.fx.hit_low,
                    hit_hi_fx: gun.fx.hit_hi,
                    hit_se: gun.hit_se.hi.max(gun.hit_se.low),
                    delete_fx: gun.fx.delete_fx,
                    acc: 0.0,
                    dead: false,
                },
                Mesh3d(assets.mesh.clone()),
                MeshMaterial3d(material),
                tf,
                Visibility::default(),
            ))
            .with_child((Sfx::new(gun.fx.bullet), Transform::default()));
    } else {
        commands.spawn((
            NetProjectile {
                id: event.projectile_id,
                flight,
                hit_fx: gun.fx.hit,
                hit_low_fx: gun.fx.hit_low,
                hit_hi_fx: gun.fx.hit_hi,
                hit_se: gun.hit_se.hi.max(gun.hit_se.low),
                delete_fx: gun.fx.delete_fx,
                acc: 0.0,
                dead: false,
            },
            Mesh3d(assets.mesh.clone()),
            MeshMaterial3d(material),
            tf,
            Visibility::default(),
        ));
    }
}

/// Steps visual network projectiles at 60 Hz and despawns them when their own flight ends.
pub(crate) fn step_net_projectiles(
    time: Res<Time>,
    mut commands: Commands,
    mut rounds: Query<(Entity, &mut NetProjectile, &mut Transform)>,
) {
    let dt = time.delta_secs().min(0.25);
    for (entity, mut round, mut tf) in &mut rounds {
        if round.dead {
            continue;
        }
        round.acc = (round.acc + dt).min(1.0);
        let mut alive = true;
        while round.acc >= acvd_sim::tick::TICK_DT {
            round.acc -= acvd_sim::tick::TICK_DT;
            if !round.flight.step() {
                alive = false;
                break;
            }
        }
        if !alive {
            round.dead = true;
            commands.entity(entity).try_despawn();
            continue;
        }
        let position = round.flight.position();
        let velocity = round.flight.velocity();
        tf.translation = position;
        if velocity.length_squared() > 1.0e-6 {
            tf.look_to(velocity.normalize(), Vec3::Y);
        }
    }
}
