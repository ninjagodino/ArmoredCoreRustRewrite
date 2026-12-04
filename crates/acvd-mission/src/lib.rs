//! Headless mission orchestration: mission XML → EVD/Lua → `SimWorld` spawns/results.
//!
//! Phase 0 keeps the data types and the runtime seam here; the EVD executor, Lua host and wave
//! tracking land in Phases 1b/3. The crate deliberately has no Bevy dependency.

use acvd_formats::mission::MissionDef;

/// A deterministic mission-side identity (the `acvd-sim` NPC id is assigned at spawn).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MissionNpcId(pub u16);

/// Everything the presentation layer needs to build one NPC rig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpcSpawnSpec {
    /// MSB part name (`e0020_0000`) or event entity name (`ATK01`).
    pub name: String,
    /// FLVER/network model name (`e0020`).
    pub model: String,
    /// Behaviour name (`EnemyCommonSt.behavior_name`).
    pub behavior: String,
    /// AI script path (`script/enemy/<logic>.lc`); empty for the default.
    pub logic: String,
    /// `AcAssemblyDesignSt` id for AC-model enemies.
    pub design_id: Option<u16>,
    pub team: u8,
    pub max_ap: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectiveState {
    Hidden,
    Active,
    Complete,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DespawnReason {
    Killed,
    WaveCleared,
    MissionEnd,
}

/// Compact, presentation-neutral mission events.
#[derive(Debug, Clone, PartialEq)]
pub enum MissionEvent {
    NpcSpawned {
        npc: MissionNpcId,
        spec: NpcSpawnSpec,
        pos: [f32; 3],
        yaw: f32,
    },
    NpcDespawned {
        npc: MissionNpcId,
        reason: DespawnReason,
    },
    ObjectiveUpdate {
        id: u32,
        text_bank: u32,
        text_id: i32,
        state: ObjectiveState,
    },
    ComLine {
        offset: u32,
        text_bank: Option<u32>,
        seconds: Option<f32>,
    },
    BossPhase {
        npc: MissionNpcId,
        phase: u8,
        hp_ratio: f32,
    },
    MissionResult {
        success: bool,
        text_id: i32,
        message: Option<u32>,
    },
}

/// One declarative mission step (the EVD fallback uses these; the EVD executor emits them too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissionStep {
    SpawnGroup {
        group: String,
        entities: Vec<u32>,
    },
    WaitGroupDead {
        group: String,
    },
    WaitTimer {
        ticks: u32,
    },
    Objective {
        id: u32,
        text_id: i32,
    },
    ComLine {
        offset: u32,
    },
    BossPhase {
        phase: u8,
    },
    Complete,
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissionState {
    Loading,
    Running,
    Complete,
    Failed,
}

/// A loaded mission: the XML definition plus its resolved variants.
#[derive(Debug, Clone)]
pub struct Mission {
    pub def: MissionDef,
}

impl Mission {
    pub fn new(def: MissionDef) -> Self {
        Self { def }
    }
}

/// The mission state machine. Owned by `acvd-server` (or by tests), not by `SimWorld`.
#[derive(Debug, Clone)]
pub struct MissionRuntime {
    pub mission: Mission,
    pub state: MissionState,
    pub player_count: u8,
}

impl MissionRuntime {
    pub fn new(mission: Mission) -> Self {
        Self {
            mission,
            state: MissionState::Loading,
            player_count: 1,
        }
    }

    /// NPC AP multiplier for co-op: `1 + 0.5 * (players - 1)`, capped at four players.
    pub fn ap_scale(player_count: u8) -> f32 {
        1.0 + 0.5 * (player_count.clamp(1, 4) as f32 - 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ap_scale_is_clamped_to_four_players() {
        assert_eq!(MissionRuntime::ap_scale(1), 1.0);
        assert_eq!(MissionRuntime::ap_scale(2), 1.5);
        assert_eq!(MissionRuntime::ap_scale(4), 2.5);
        assert_eq!(MissionRuntime::ap_scale(9), 2.5);
    }
}
