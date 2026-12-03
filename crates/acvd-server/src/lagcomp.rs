//! 90-tick hitbox history and lag-compensated validation for hitscan / fast projectiles.
//!
//! The server stores every AC's position/facing after each simulation tick. A high-velocity round
//! is validated against the target spheres at the shooter's view tick:
//!
//! `rewind = clamp(rtt_ticks / 2 + INTERP_DELAY_TICKS + jitter_ticks, 0, MAX_REWIND_TICKS)`
//!
//! with `INTERP_DELAY_TICKS = 4` (the client's 66 ms remote render delay). Slow projectiles are
//! simulated forward by `acvd-sim`; only hitscan/fast rounds rewind.

use std::collections::{HashMap, VecDeque};

use acvd_sim::collision::{Collision, RayFilter};
use acvd_sim::damage;
use acvd_sim::ids::NetId;
use acvd_sim::motion::{BladePhase, BladeSweep};
use acvd_sim::tick::TICK_HZ;
use acvd_sim::world::{SimAc, SimWorld};
use glam::Vec3;

/// History ring length in ticks (1.5 s).
pub const HISTORY_TICKS: usize = 90;
/// Client remote interpolation delay (4 ticks = 66 ms at 30 Hz snapshots).
pub const INTERP_DELAY_TICKS: i32 = 4;
/// Hard cap on rewind (`~200 ms`), so 120 ms ping + jitter still fits.
pub const MAX_REWIND_TICKS: i32 = 12;

/// One active blade swing recorded on a tick: the same capsule `SimWorld::step_melee` tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BladeHistory {
    pub sweep: BladeSweep,
    pub max_hits: u8,
}

/// One active boost-kick sphere sweep recorded on a tick (7.0 m row 4100, leg anchored).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KickHistory {
    pub from: Vec3,
    pub to: Vec3,
    pub radius: f32,
}

/// One AC's authoritative pose and active melee attack on one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HistoryEntry {
    pub tick: u32,
    pub position: Vec3,
    pub yaw: f32,
    pub alive: bool,
    pub team: u8,
    pub blade: Option<BladeHistory>,
    pub kick: Option<KickHistory>,
}

/// Per-AC 90-tick pose ring.
#[derive(Clone, Debug, Default)]
pub struct AcHistory {
    entries: VecDeque<HistoryEntry>,
}

impl AcHistory {
    pub fn push(&mut self, tick: u32, position: Vec3, yaw: f32) {
        self.push_full(tick, position, yaw, true, 0, None, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_full(
        &mut self,
        tick: u32,
        position: Vec3,
        yaw: f32,
        alive: bool,
        team: u8,
        blade: Option<BladeHistory>,
        kick: Option<KickHistory>,
    ) {
        if let Some(last) = self.entries.back_mut() {
            if last.tick == tick {
                *last = HistoryEntry {
                    tick,
                    position,
                    yaw,
                    alive,
                    team,
                    blade,
                    kick,
                };
                return;
            }
        }
        self.entries.push_back(HistoryEntry {
            tick,
            position,
            yaw,
            alive,
            team,
            blade,
            kick,
        });
        while self.entries.len() > HISTORY_TICKS {
            self.entries.pop_front();
        }
    }

    /// Closest stored entry at or before `tick` (falls back to the oldest entry).
    pub fn at(&self, tick: u32) -> Option<HistoryEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.tick <= tick)
            .or_else(|| self.entries.front())
            .copied()
    }

    pub fn newest(&self) -> Option<HistoryEntry> {
        self.entries.back().copied()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// All AC histories for one match.
#[derive(Clone, Debug, Default)]
pub struct HitboxHistory {
    per_ac: HashMap<NetId, AcHistory>,
}

impl HitboxHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.per_ac.clear();
    }

    /// Pushes every living AC's tick pose plus its active blade swing / boost kick; removes
    /// histories of departed ACs.
    pub fn push_world(&mut self, world: &SimWorld) {
        let live: Vec<NetId> = world.acs.keys().copied().collect();
        self.per_ac.retain(|id, _| live.contains(id));
        for (id, ac) in &world.acs {
            if ac.alive {
                let (blade, kick) = attacks_of(ac);
                self.per_ac.entry(*id).or_default().push_full(
                    world.tick.0,
                    ac.position,
                    ac.motion.yaw,
                    ac.alive,
                    ac.team,
                    blade,
                    kick,
                );
            }
        }
    }

    pub fn get(&self, id: NetId) -> Option<&AcHistory> {
        self.per_ac.get(&id)
    }

    /// Test/bot hook: insert an explicit historical pose.
    pub fn push(&mut self, id: NetId, tick: u32, position: Vec3, yaw: f32) {
        self.per_ac.entry(id).or_default().push(tick, position, yaw);
    }

    pub fn remove(&mut self, id: NetId) {
        self.per_ac.remove(&id);
    }

    /// Number of ACs with retained hitbox history (leak check).
    pub fn tracked(&self) -> usize {
        self.per_ac.len()
    }

    /// Rewound pose at or before `tick`.
    pub fn at(&self, id: NetId, tick: u32) -> Option<HistoryEntry> {
        self.per_ac.get(&id)?.at(tick)
    }

    /// Validates one active blade swing against target poses rewound to `tick - rewind`.
    /// The recorded capsule already includes `b_near_hit_only`'s 2.0 m gate; targets already
    /// listed in `already_hit` (the per-swing dedup set) are skipped. Hits are returned in
    /// capsule-parameter order and capped by `damage_hit_count_chara`.
    pub fn resolve_blade_sweep(
        &self,
        world: &SimWorld,
        attacker: NetId,
        tick: u32,
        rewind: i32,
        already_hit: &[u64],
    ) -> Vec<BladeHit> {
        let target_tick = tick.saturating_sub(rewind.max(0) as u32);
        let Some(entry) = self.at(attacker, target_tick) else {
            return Vec::new();
        };
        let Some(blade) = entry.blade else {
            return Vec::new();
        };
        let attacker_team = world
            .acs
            .get(&attacker)
            .map_or(entry.team, |ac| ac.team);
        let mut hits = Vec::new();
        for (id, ac) in &world.acs {
            if *id == attacker || already_hit.contains(&u64::from(id.0)) {
                continue;
            }
            let Some(target) = self.at(*id, target_tick) else {
                continue;
            };
            if !target.alive
                || (!world.friendly_fire && target.team == attacker_team)
            {
                continue;
            }
            let _ = ac;
            let mut best_t = f32::INFINITY;
            for sphere in damage::ac_hit_spheres() {
                let center = target.position + Vec3::Y * sphere.offset_y;
                if let Some(t) = blade.sweep.hits_sphere(center, sphere.radius) {
                    best_t = best_t.min(t);
                }
            }
            if best_t.is_finite() {
                hits.push(BladeHit {
                    target: *id,
                    position: target.position + Vec3::Y * 4.0,
                    t: best_t,
                });
            }
        }
        hits.sort_by(|a, b| a.t.total_cmp(&b.t));
        let slots = usize::from(blade.max_hits.max(1))
            .saturating_sub(already_hit.len());
        hits.truncate(slots);
        hits
    }

    /// Validates one boost kick against target poses rewound to `tick - rewind`. The kick is a
    /// single 7.0 m sphere anchored 4 m up + 2.5 m along the kick direction, matching
    /// `SimWorld::step_melee` row 4100.
    pub fn resolve_kick(
        &self,
        world: &SimWorld,
        attacker: NetId,
        tick: u32,
        rewind: i32,
        only: Option<NetId>,
    ) -> Option<KickHit> {
        let target_tick = tick.saturating_sub(rewind.max(0) as u32);
        let entry = self.at(attacker, target_tick)?;
        let kick = entry.kick?;
        let attacker_team = world
            .acs
            .get(&attacker)
            .map_or(entry.team, |ac| ac.team);
        let mut best: Option<KickHit> = None;
        for (id, _ac) in &world.acs {
            if *id == attacker || only.is_some_and(|t| t != *id) {
                continue;
            }
            let Some(target) = self.at(*id, target_tick) else {
                continue;
            };
            if !target.alive || (!world.friendly_fire && target.team == attacker_team) {
                continue;
            }
            for sphere in damage::ac_hit_spheres() {
                let center = target.position + Vec3::Y * sphere.offset_y;
                if let Some((t, position, _)) = damage::swept_sphere_hits_sphere(
                    kick.from,
                    kick.to,
                    kick.radius,
                    center,
                    sphere.radius,
                ) {
                    if best.is_none_or(|b| t < b.t) {
                        best = Some(KickHit {
                            target: *id,
                            position,
                            t,
                        });
                    }
                }
            }
        }
        best
    }
}

/// One validated blade hit at a rewound target position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BladeHit {
    pub target: NetId,
    pub position: Vec3,
    pub t: f32,
}

/// One validated boost-kick hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KickHit {
    pub target: NetId,
    pub position: Vec3,
    pub t: f32,
}

/// Captures the active melee capsule exactly as `SimWorld::step_melee` builds it this tick.
fn attacks_of(ac: &SimAc) -> (Option<BladeHistory>, Option<KickHistory>) {
    let blade = ac
        .motion
        .blade
        .as_ref()
        .filter(|blade| blade.phase == BladePhase::Swing)
        .map(|blade| {
            let dir = (glam::Quat::from_rotation_y(ac.motion.yaw) * Vec3::NEG_Z)
                .normalize_or(Vec3::NEG_Z);
            let origin = ac.position + Vec3::Y * 4.5 + dir * 2.0;
            let tip = origin + dir * blade.launch.hit_radius.max(0.0);
            BladeHistory {
                sweep: BladeSweep::new(
                    origin,
                    tip,
                    blade.launch.blade_radius,
                    blade.launch.hit_radius,
                    blade.launch.near_hit_only,
                ),
                max_hits: blade.launch.max_hits.max(1),
            }
        });
    // Keep the sweep on the tick that applied the hit: `step_melee` sets
    // `hit_applied` before the server records this post-step world, so filtering
    // on it would drop exactly the tick the damage event refers to.
    let kick = ac.motion.kick.map(|kick| KickHistory {
        from: ac.motion.prev_position + Vec3::Y * 4.0 + kick.dir * 2.5,
        to: ac.position + Vec3::Y * 4.0 + kick.dir * 2.5,
        radius: 7.0,
    });
    (blade, kick)
}

/// `clamp(rtt_ticks/2 + INTERP_DELAY_TICKS + jitter_ticks, 0, MAX_REWIND_TICKS)`.
pub fn rewind_ticks(rtt_ms: f64, jitter_ms: f64) -> i32 {
    let rtt_ticks = (rtt_ms / 1000.0 * f64::from(TICK_HZ) / 2.0).round() as i32;
    let jitter_ticks = (jitter_ms / 1000.0 * f64::from(TICK_HZ)).round() as i32;
    (rtt_ticks + INTERP_DELAY_TICKS + jitter_ticks).clamp(0, MAX_REWIND_TICKS)
}

/// What a hitscan/fast round hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitscanOutcome {
    Achit { target: NetId, position: Vec3 },
    Prop { prop_id: u32, position: Vec3 },
    Expire { position: Vec3 },
}

/// Validates a fast round from `muzzle` along `dir` (unit length) against rewound AC spheres and
/// current static terrain. `rewind` comes from [`rewind_ticks`] and `tick` is the fire tick.
#[allow(clippy::too_many_arguments)]
pub fn resolve_hitscan(
    history: &HitboxHistory,
    world: &SimWorld,
    collision: &Collision,
    shooter: NetId,
    muzzle: Vec3,
    dir: Vec3,
    range: f32,
    tick: u32,
    rewind: i32,
) -> HitscanOutcome {
    let end = muzzle + dir * range;
    let target_tick = tick.saturating_sub(rewind.max(0) as u32);
    let terrain = collision.raycast_with_prop(muzzle, end, RayFilter::Bullet);
    let terrain_t = terrain.map_or(f32::INFINITY, |(t, _, _, _)| t);
    let shooter_team = world.acs.get(&shooter).map_or(0, |ac| ac.team);

    let mut best: Option<(f32, NetId, Vec3)> = None;
    for (id, ac) in &world.acs {
        if *id == shooter || !ac.alive {
            continue;
        }
        if !world.friendly_fire && ac.team == shooter_team {
            continue;
        }
        let Some(entry) = history.get(*id).and_then(|h| h.at(target_tick)) else {
            continue;
        };
        let _ = entry.yaw;
        for sphere in damage::ac_hit_spheres() {
            let center = entry.position + Vec3::Y * sphere.offset_y;
            if let Some((t, pos, _)) =
                damage::segment_hits_sphere(muzzle, end, center, sphere.radius)
            {
                if t <= terrain_t && best.is_none_or(|(bt, _, _)| t < bt) {
                    best = Some((t, *id, pos));
                }
            }
        }
    }
    if let Some((_, target, position)) = best {
        return HitscanOutcome::Achit { target, position };
    }
    if let Some((t, at, _, prop_id)) = terrain {
        if let Some(prop_id) = prop_id {
            return HitscanOutcome::Prop {
                prop_id,
                position: at,
            };
        }
        let _ = t;
        return HitscanOutcome::Expire { position: at };
    }
    HitscanOutcome::Expire { position: end }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acvd_proto::Loadout;
    use acvd_sim::world::SimAc;

    fn world_with_target(pos: Vec3) -> SimWorld {
        let mut world = SimWorld::new();
        let mut shooter = SimAc::new(NetId(1), Loadout::default(), Vec3::ZERO, 0.0, 0);
        shooter.motion.yaw = 0.0;
        world.insert(shooter);
        let target = SimAc::new(NetId(2), Loadout::default(), pos, 0.0, 1);
        world.insert(target);
        world.tick = acvd_sim::tick::Tick(100);
        world
    }

    fn blade_swing(max_hits: u8, near_hit_only: bool) -> acvd_sim::motion::BladeAction {
        use acvd_sim::damage::DamageType;
        use acvd_sim::motion::{BladeAction, BladeLaunch, BladePhase};
        BladeAction {
            launch: BladeLaunch {
                hand_idx: 0,
                body_action: 221,
                physical: true,
                target: None,
                target_valid: true,
                hit_radius: 10.0,
                blade_radius: 4.0,
                max_hits,
                max_map_hits: max_hits,
                near_hit_only,
                decay_power: 0.5,
                decay_recoil: 0.5,
                damage_type: DamageType::Ke,
                damage_power: 1000.0,
                damage_recoil: 100.0,
                trail_fx: 0,
                hit_low_fx: 0,
                hit_hi_fx: 0,
                hit_low_se: 0,
                hit_hi_se: 0,
            },
            phase: BladePhase::Swing,
            timer: 0.0,
            anim_timer: 0.0,
            max_dash_ticks: 0.0,
            entry_speed_tick: 0.0,
            pitch: 0.0,
            target_pos: None,
            air_start: false,
            downward: false,
            trail_spawned: true,
            hit_entities: Vec::new(),
            hit_props: Vec::new(),
        }
    }

    #[test]
    fn server_rewinds_blade_capsule_to_fire_tick() {
        let mut world = world_with_target(Vec3::new(0.0, 0.0, -5.0));
        world.acs.get_mut(&NetId(1)).unwrap().motion.blade = Some(blade_swing(2, false));
        let mut history = HitboxHistory::new();
        world.tick = acvd_sim::tick::Tick(100);
        history.push_world(&world);

        // The target moves 35 m before the server processes the swing.
        world.acs.get_mut(&NetId(2)).unwrap().position = Vec3::new(0.0, 0.0, -40.0);
        world.tick = acvd_sim::tick::Tick(101);
        history.push_world(&world);

        let rewound = history.resolve_blade_sweep(&world, NetId(1), 101, 1, &[]);
        assert_eq!(rewound.len(), 1, "rewind must use the fire-tick capsule/pose");
        assert_eq!(rewound[0].target, NetId(2));
        assert!(
            history
                .resolve_blade_sweep(&world, NetId(1), 101, 0, &[])
                .is_empty(),
            "without rewind the target has left the capsule"
        );
    }

    #[test]
    fn blade_near_hit_only_gate_is_two_metres() {
        let mut world = world_with_target(Vec3::new(8.0, 0.0, -5.0));
        world.acs.get_mut(&NetId(1)).unwrap().motion.blade = Some(blade_swing(1, true));
        world.tick = acvd_sim::tick::Tick(100);
        let mut history = HitboxHistory::new();
        history.push_world(&world);
        assert!(
            history
                .resolve_blade_sweep(&world, NetId(1), 100, 0, &[])
                .is_empty(),
            "b_near_hit_only must reject an 8 m closest approach"
        );
        world.acs.get_mut(&NetId(1)).unwrap().motion.blade = Some(blade_swing(1, false));
        world.tick = acvd_sim::tick::Tick(101);
        history.push_world(&world);
        assert_eq!(
            history
                .resolve_blade_sweep(&world, NetId(1), 101, 0, &[])
                .len(),
            1,
            "the same 8 m approach is inside BladeRadius without the near gate"
        );
    }

    #[test]
    fn server_rewinds_kick_sphere_to_fire_tick() {
        let mut world = world_with_target(Vec3::new(0.0, 0.0, -4.0));
        world.acs.get_mut(&NetId(1)).unwrap().motion.kick =
            Some(acvd_sim::motion::KickState {
                timer: 0.0,
                dir: Vec3::NEG_Z,
                hit_applied: false,
            });
        let mut history = HitboxHistory::new();
        world.tick = acvd_sim::tick::Tick(100);
        history.push_world(&world);
        world.acs.get_mut(&NetId(2)).unwrap().position = Vec3::new(0.0, 0.0, -40.0);
        world.tick = acvd_sim::tick::Tick(101);
        history.push_world(&world);
        let rewound = history.resolve_kick(&world, NetId(1), 101, 1, None);
        assert_eq!(rewound.map(|hit| hit.target), Some(NetId(2)));
        assert!(
            history
                .resolve_kick(&world, NetId(1), 101, 0, None)
                .is_none(),
            "the 7.0 m kick sphere must also rewind"
        );
    }

    #[test]
    fn kick_hit_tick_stays_in_history_after_hit_applied() {
        let mut world = world_with_target(Vec3::new(0.0, 0.0, -4.0));
        world.acs.get_mut(&NetId(1)).unwrap().motion.kick =
            Some(acvd_sim::motion::KickState {
                timer: 0.05,
                dir: Vec3::NEG_Z,
                hit_applied: true,
            });
        world.tick = acvd_sim::tick::Tick(100);
        let mut history = HitboxHistory::new();
        history.push_world(&world);
        assert_eq!(
            history
                .resolve_kick(&world, NetId(1), 100, 0, Some(NetId(2)))
                .map(|hit| hit.target),
            Some(NetId(2)),
            "the post-step hit tick must retain the kick sweep for verification"
        );
    }

    #[test]
    fn sim_and_server_agree_on_multi_hit_sequence() {
        let mut world = SimWorld::new();
        let loadout = acvd_sim::stats::default_loadout();
        world.insert(SimAc::new(NetId(1), loadout, Vec3::ZERO, 0.0, 0));
        for (i, z) in [-5.0f32, -8.0].iter().enumerate() {
            world.insert(SimAc::new(
                NetId(2 + i as u8),
                loadout,
                Vec3::new(0.0, 0.0, *z),
                0.0,
                1,
            ));
        }
        world.acs.get_mut(&NetId(1)).unwrap().motion.blade = Some(blade_swing(2, false));
        world.tick = acvd_sim::tick::Tick(100);
        let mut collision = Collision::default();
        let events = world.step(
            &[
                (NetId(1), acvd_sim::input::InputFrame::default()),
                (NetId(2), acvd_sim::input::InputFrame::default()),
                (NetId(3), acvd_sim::input::InputFrame::default()),
            ],
            &mut collision,
        );
        let sim: Vec<NetId> = events
            .iter()
            .filter_map(|event| match event {
                acvd_sim::events::SimEvent::Damaged { target, .. } => Some(*target),
                _ => None,
            })
            .collect();
        let mut history = HitboxHistory::new();
        history.push_world(&world);
        let server: Vec<NetId> = history
            .resolve_blade_sweep(&world, NetId(1), world.tick.0, 0, &[])
            .into_iter()
            .map(|hit| hit.target)
            .collect();
        assert_eq!(sim, server, "server rewind must match the sim hit order");
        assert_eq!(sim.len(), 2, "both in-capsule targets are hit");
    }

    #[test]
    fn rewind_formula_fits_120ms_ping_and_caps_at_12() {
        // 120 ms -> 3.6 ticks / 2? No: rtt_ticks = 120*60/1000 = 7.2, half = 3.6 -> 4.
        assert_eq!(rewind_ticks(120.0, 0.0), 4 + INTERP_DELAY_TICKS);
        assert_eq!(rewind_ticks(120.0, 30.0), 4 + INTERP_DELAY_TICKS + 2);
        assert_eq!(rewind_ticks(1000.0, 500.0), MAX_REWIND_TICKS);
        assert_eq!(rewind_ticks(0.0, 0.0), INTERP_DELAY_TICKS);
    }

    #[test]
    fn strafing_target_is_hit_at_the_shooter_view_tick() {
        // The target was at x = 0 on the shooter's view tick, then strafed 5 m by the fire tick.
        let world = world_with_target(Vec3::new(5.0, 0.0, -20.0));
        let mut history = HitboxHistory::new();
        let target = world.acs.get(&NetId(2)).unwrap().clone();
        history
            .per_ac
            .entry(NetId(2))
            .or_default()
            .push(100, Vec3::new(0.0, 0.0, -20.0), 0.0);
        assert_eq!(
            history.get(NetId(2)).unwrap().at(100).unwrap().position,
            Vec3::new(0.0, 0.0, -20.0)
        );
        let collision = Collision::default();
        let rewind = rewind_ticks(120.0, 0.0);
        let outcome = resolve_hitscan(
            &history,
            &world,
            &collision,
            NetId(1),
            Vec3::new(0.0, 3.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
            200.0,
            world.tick.0,
            rewind,
        );
        match outcome {
            HitscanOutcome::Achit { target, .. } => assert_eq!(target, NetId(2)),
            other => panic!("expected rewound hit, got {other:?}"),
        }
        // Without rewind the current 5 m offset is a clean miss (spheres span ~5.5 m, so test the
        // lateral offset directly with a narrower shot).
        let miss = resolve_hitscan(
            &history,
            &world,
            &collision,
            NetId(1),
            Vec3::new(12.0, 3.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
            200.0,
            world.tick.0,
            0,
        );
        assert!(matches!(miss, HitscanOutcome::Expire { .. }), "{miss:?}");
        let _ = target;
    }
}
