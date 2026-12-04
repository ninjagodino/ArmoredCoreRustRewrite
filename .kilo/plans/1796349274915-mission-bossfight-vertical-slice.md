# Mission & Bossfight Vertical Slice — Headless-First, Co-op-Ready

Status: implementation-ready plan. No source files were edited. All findings below are from
`acvd-index`/sheet evidence already in the repo, static reading of `private/` dumps, and the
existing crate sources. Where a fact is not yet proven, the plan marks it **Phase 0 must verify**.

Constraints honored: Xbox 360 only, no Xenia, no `--shot`, no `rg`; all new game facts go to
`sheets/*.csv` with 360 evidence. Cargo commands must set `CARGO_TARGET_DIR` first.

---

## 0. Bounded workspace & disc audit

### 0.1 What already exists

| Area | Current state | Evidence |
|---|---|---|
| Disc / archives | 360 XDVDFS + BHD5 + BHF3 + BND3 + DCX, named paths, `vfs::Disc` with `|entry` paths | `crates/acvd-formats/src/vfs.rs` |
| Mission XML | **No parser.** `examples/acv_maps.rs` scans raw XML with `split("<Chr>")` etc. `roxmltree` is a workspace dependency but unused. | `crates/acvd-formats/examples/acv_maps.rs:57-90`; `Cargo.toml:20` |
| Mission binders | `bind/mission/ch%04d.bnd` are in `vfs::BUNDLES`; `mission/ch3100.xml` already reads in a disc test | `crates/acvd-formats/src/vfs.rs:45-46,603` |
| Mission definition schema | `<AreaList><Normal>` with `<Env>`, `<Event>` (`.evd`), `<Message>`, `<VoiceBankName>`, `<Submission>`, `<SubmissionRwd>`, `<Mtd>`, `<MapBgm>`, `<MapSe>`, `<SphereModel>`, `<Area><Chr>/<Map>` | `private/tmp/ch0101.xml`; `private/tmp/ch6000.xml` |
| Mission map catalog | 97 ACV mission binders, map/Chr/Env/Nav survey | `docs/open.md:418-458`; `examples/acv_maps.rs`; `private/tmp/acv_missions.json` |
| EVD mission scripts | **No reader.** `sheets/formats.csv:15` says `.evd ... todo`; `docs/open.md:853` lists mission events as open. | `sheets/formats.csv`; `docs/open.md` |
| Lua 5.0 scripts | 1,303 chunks under `script/` in `script.bhd`; decompiled tree in `private/lua360/script`; header `1b 4c 75 61 50` = Lua 5.0 big-endian | `docs/archive.md:616-623`; `private/tmp/lc_strings.txt:1`; `private/tmp/acv_scripts.txt` |
| Lua VM | **None in Rust.** No `lua.rs`, no VM crate. | `crates/acvd-formats/src/lib.rs`; crate list |
| Enemy spawn | `acvd-game::targets` spawns kind-2 MSB parts from `{map}_{layout}.msb`; `TargetHealth` from enemy params; `EnemyWeaponSpec`, `LaunchEnemySpec` in `acvd-sim::weapons` | `crates/acvd-game/src/targets.rs:1-200,949`; `crates/acvd-sim/src/weapons.rs:720-938` |
| Enemy AI | `acvd-game/src/ai.rs` (2,158 lines) drives AC TEST targets; `EnemyAi::step` is already mostly pure, but the ECS `update` is Bevy-coupled | `crates/acvd-game/src/ai.rs:285-319,1333-1430` |
| Enemy projectiles | Spawned as Bevy entities by `acvd-game::weapons::spawn_enemy_shot`; sim `Projectile`/`Missile` are player-owned (`owner: NetId`) | `crates/acvd-game/src/weapons.rs:2039-2118`; `crates/acvd-sim/src/weapons.rs:2619-2731` |
| COM / subtitles | `ComLine { offset, seconds }` Bevy message; `subtitle.rs` draws retail `MissionText`; `voice.rs` maps offsets to `aisys.fmg`/FSB | `crates/acvd-game/src/voice.rs:273-279,335-439`; `subtitle.rs:1-23` |
| Headless sim | `acvd-sim` is GPU-free; `SimWorld::step` handles ACs/projectiles/missiles/destructibles | `crates/acvd-sim/src/lib.rs`; `world.rs:185-343` |
| Headless map load | `collision::load_map`, `map::load_destructibles`, `map::start`, `WaterReturnPoints` already used by the server | `crates/acvd-server/src/server.rs:1321-1352`; `crates/acvd-sim/src/map.rs` |
| Multiplayer | `acvd-proto` 28 B `AcRecord`, 1100 B max packet, interest grid, 2-packet splitter; `acvd-server` authoritative 60 Hz; `acvd-game --listen` starts an in-process server thread | `acvd-proto/src/messages.rs:13-24,288-292`; `acvd-server/src/snapshot.rs`; `interest.rs`; `acvd-game/src/net/session.rs:512-562` |
| Solo path | Without `NetRuntime`, `acvd-game` steps the AC client-side; online uses server prediction/reconciliation | `crates/acvd-game/src/net/mod.rs:1-6` |
| Headless gate | `tools/check-headless.ps1` defaults to `acvd-sim,acvd-server`; forbidden list includes `bevy/wgpu/winit/cpal/rodio/image/acvd-render` | `tools/check-headless.ps1:1-18` |

### 0.2 The central audit finding: mission flow is EVD, Lua is AI

The user-facing requirement says "mission Lua scripts". The 360 data says otherwise:

* `mission/chXXXX.xml` names `<Event>$(MissionEventScript)/chXXXX.evd</Event>` (mission event
  script) and `<Message>chXXXX</Message>` (mission text bank). It does **not** name a `.lc`.
* The compiled Lua chunks live under `script/` (`script.bnd`), not `mission/`: per-map/per-entity
  AI scripts such as `script/enemy/e6010.lc`, `script/ch0101/ac_0301.lc`, and the shared AI
  library `script/include/{constdefine,include,misc,evaluations,DefaultMemberAI,OpBuilder,operations}.lc`.
* Mission wave/objective/COM flow is therefore **EVD + XML + MSB + FMG**, while Lua drives
  per-entity AI. The `event_include/chXXXX_*.lua` files are constant tables loaded by scripts
  (`ch0101_ENEMY_ALL = 101501`, `ch0101_ENEMY_AC = 101502`), not the mission VM.

**Consequence for the plan:** build both a headless EVD event runtime (mission orchestration) and a
headless Lua 5.0 VM (AI). Do not pretend the `.lc` chunks are mission scripts.

### 0.3 Target 1 audit: `ch0101` is the cleanest first Order mission

`private/tmp/ch0101.xml`:

```xml
<AreaList>
  <Normal>
    <Env>$(MapModelData)/ch_env/m3103_env.msb</Env>
    <Event>$(MissionEventScript)/ch0101.evd</Event>
    <Message>ch0101</Message>
    <VoiceBankName>order</VoiceBankName>
    <Submission>$(Common)/mission/submission/ch0101.bin</Submission>
    <SubmissionRwd>$(Common)/mission/submission/ch0101.rwd</SubmissionRwd>
    <Mtd>$(Common)/material/m3103_Mtd.bnd</Mtd>
    <MapBgm>011</MapBgm>
    <MapSe>310</MapSe>
    <SphereModel>o4026</SphereModel>
    <Area>
      <Chr>$(MapModelData)/ch_mission/ch0101_m3103.msb</Chr>
      <Map>$(MapModelData)/m3103/m3103_map.msb</Map>
    </Area>
  </Normal>
</AreaList>
```

`private/lua360/script/event_include/ch0101_EntityID.lua` gives 9 wave enemies + 2 ACs:

```
ch0101_ENEMY_AC=101001, ch0101_ENEMY_AC2=101002,
ch0101_ATK01..ATK09 = 101003..101011
```

`ch0101_EventGroup.lua` gives two wave groups: `ch0101_ENEMY_ALL=101501`,
`ch0101_ENEMY_AC=101502`. `ch0101_PointID.lua` gives 3 route/area points. This is a compact
"waves then AC" Order mission, with one unique AI script (`script/ch0101/ac_0301.lua`) and the
standard MT scripts for the rest. It is the recommended Target 1.

Alternates if `ch0101` proves incomplete: `ch0000/ch0090` (Chapter 0, `script/ch00/*` has
`stage_tank`, `stage_heli`, `leader_ac`, `boss`) or `ch6000` (AC TEST). Do not use `ch6000` as the
story slice; it is the garage test harness.

### 0.4 Target 2 audit: boss candidates and a name mismatch

The currently readable ACV base-game mission set contains:

| Mission | Map/MSB | Boss content | Evidence |
|---|---|---|---|
| `mission_3000` | `m2100/m2100_boss.msb` | `e6010` flying-wing, single entity | `private/tmp/acv_missions.json:358-379`; `private/tmp/acv_enemies.txt:1864` |
| `mission_3002` | `m0750/m0750_boss.msb` | `e6050`..`e6055` multi-part Devastator + `e3080` escorts | `private/tmp/acv_missions.json:380-387`; `private/tmp/acv_enemies.txt:1405-1430,1425-1430` |

`script/enemy/e6010.lua` is 12 lines: `DefaultSetup`, targeting cone, `IniOp_Nothing`. Its actual
motion is TAE/route-driven; `private/tmp/acv_e6010` has model/anim parts and the existing
`--test bomber` showcase/probes already frame it. `e6050` has no boss Lua script under
`script/enemy/`; its multi-part phase logic is EVD/skeletal, and it ships `_b`/`_b_h` broken
variants (`private/tmp/acv_e6050`).

`N-WGIX/v` and `To-605A` were **not found** in the ACV base-game mission XML/MSB/script/name audit
(`private/tmp`, `acv_enemies.txt`, `sheets/symbols.csv`); they are likely Verdict Day-era names.
Verdict Day mission loading is Phase 5, so they are out of scope for this slice unless the user
supplies a VD mission id/XML to re-audit.

**Recommendation:** first boss = **`e6010`** (one entity, trivial script, existing model/TAE probe,
smallest presentation surface). Second boss = **`e6050` Devastator** (multi-part/phases, higher
risk). **`N-WGIX/v` / `To-605A` = defer to VD mission loading.**

### 0.5 Lua C-API inventory (bounded, from the actual scripts)

Target 1 unique script `script/ch0101/ac_0301.lua` (184 lines) calls:

* Lifecycle / include: `RegistInitializeFuncitonName`, `LoadAIStdScriptFile`, `LoadLuaFile`,
  `DefaultSetup`, `AIUtil.CallAIMethod`.
* Global state: `AddGlobalValue`, `GetGlobalValue`, `ModifyGlobalValue`,
  `AddSharedGlobalValue`, `GetSharedGlobalValue`, `ModifySharedGlobalValue`.
* Layer setup: `SetPathFollowMode_HorizontalApproach`, `AddMoveLayer`,
  `AddInitialShootLayer`, `AddLayer_EveryFrame`, `AddInitialLayer`, `SetBoostState`,
  `SetFlyMode`, `SetAltitudeParam`, `SetMoveMode`, `SetWeaponPurge`.
* Queries: `GetToTargetDistance`, `GetToTargetDistanceXZ`, `IsOnGround`, `GetMyEnergyRate`,
  `IsInTargetPartialSphere`, `IsSniperMode`, `GetBulletRestMySelf`, `GetMyApRate`,
  `GetCautionState`, `SelfIsLocked`, `GetCommonParam`, `IsInWater`, `IsNoMoved`, `IsBootOn`.
* Operations: `Op_Nothing`, `Op_RoundKeepDist`, `Op_KeepDist`, `Op_Follow`,
  `Op_MoveTargetRelation`, `Op_Jump`, `Op_WallJump`, `Op_QuickBoost`, `Op_SetSniperMode`,
  `Op_ReleaseSniperMode`, `Op_ShootNoHit`, `Op_ShootRifle`, `Op_ShootMachinegun`,
  `Op_ShootMssl`, `Op_FollowRoute`, `Op_FollowRoute3D`.
* Opaque values / constants: `OperationIdentifier`, `WEAPON_ID__*`, `SHOOT_LOCK_TYPE_*`,
  `BOOST_SETTING_ON`, `FLY_MODE_FALL`, `MOVE_MODE_DASH`, `ADJUST_ALTITUDE_BASE__*`, `LOST`,
  `CAUTION`, `CURR_DLLUA_INSTANCE`, `g_ALL_AI_TABLE`.
* Object methods: `context:GetAiContext`, `aicontext:GetSelfID`, `context:GetOperationFactory`,
  `context:GetSelectionOperationFactory`, `factory:CreateNothing`, `CreateShootInRange`,
  `SetInitialOpEndless`, `CreateMoveOperationLayer`, `CreateShootOperationLayer`, etc. The
  Lua-level `Op_*` wrappers are defined in `script/include/operations.lua` and `OpBuilder.lua`.

Target 2 `script/enemy/e6010.lua` calls only: `LoadAIStdScriptFile`, `LogAI`, `DefaultSetup`,
`Targetting_CatchUpWithConeInSide`, `IniOp_Nothing`, `RegistInitializeFuncitonName`.

**Phase 0 gate:** every name above must get a `sheets/lua_api.csv` row with either a 360 string
address + binding thunk (via `acvd-index q const <name>`, `q name`, `q callers`/`q func`) or an
explicit "engine host function, no script string" proof. Existing examples of binding-thunk
evidence: `0x8368e160` (`AiacChip_getFlashPanicType_lua`), `0x8368e260` (`GetNoHitRate`) in
`sheets/symbols.csv`. No name is allowed to remain unclassified before Phase 1b.

### 0.6 Multiplayer audit

* `AcRecord` is already 28 B, `MAX_SNAPSHOT_BYTES = 1100`, splitter caps two packets/tick.
* `InterestManager` is an XZ grid over `world.acs` with 150 m / 400 m / 800 m tiers.
* `Server` owns `SimWorld` + `Collision`; `acvd-game --listen` spawns
  `acvd_server::run_with_bots` on `127.0.0.1` and connects the game as a client
  (`net/session.rs:512-562`). This is the right seam for **solo == co-op**.
* There is no `NpcRecord`, no NPC interest, no mission sync, no `MapChange`.
* `acvd-protocol` version is 3; any snapshot change must bump it and update golden tests.

**Sven Co-op note:** this repo has no Sven Co-op (Half-Life mod) code. In this plan "Sven Co-op
multiplayer" means the project's own drop-in co-op on `acvd-server` (listen or dedicated), using
the existing UDP transport, interest grid, and 1100 B splitter. Literal Sven Co-op integration is
out of scope and would be a separate decision.

---

## 1. Architecture

### 1.1 Crate graph (target)

```
acvd-formats   (disc + mission XML + EVD IR; no Bevy)
acvd-data      (generated sheets; unchanged discipline)
acvd-proto     (glam + bytes only; AcRecord + NpcRecord + mission wire)
acvd-sim       (GPU-free: ACs, NPCs, AI, projectiles, damage, collision)
acvd-lua       (NEW, GPU-free: Lua 5.0 big-endian undump + VM)
acvd-mission   (NEW, GPU-free: MissionDef/EVD executor/MissionRuntime/Lua host)
acvd-server    (authoritative: SimWorld + MissionRuntime + snapshots)
acvd-net       (transport; unchanged)
acvd-game      (Bevy presentation only; no mission/Lua execution)
acvd-render    (GPU; unchanged)
```

Add `acvd-lua` and `acvd-mission` to `tools/check-headless.ps1` defaults.

### 1.2 Headless separation (hard requirement)

* Mission loader, EVD runtime, Lua 5.0 VM, `SimNpc`, enemy AI/weapon loop, and objective state
  machine live in `acvd-mission` + `acvd-sim` + `acvd-lua`.
* `acvd-game` is a **presentation adapter**: it consumes compact events and maps them to Bevy
  models/rigs/HUD/audio. It never runs Lua/EVD for a mission, including solo.
* `acvd-game` already depends on `acvd-server`; mission mode uses the in-process listen server
  path (`--listen`) even for one player. This gives identical solo/co-op authority and zero
  script desync. The legacy direct solo path stays for garage/AC TEST until a later unification.

### 1.3 Authority / tick order (deterministic)

Per 60 Hz tick:

1. `MissionRuntime::pre_step(world, player_count)` — evaluate EVD/Lua state, spawn waves, boss
   phases, objective changes; emit `MissionEvent`s.
2. `SimWorld::step_with_water(inputs, collision, ...)` — step player ACs and `SimNpc`s, enemy
   projectiles/missiles, damage, destructibles; emit `SimEvent`s.
3. `MissionRuntime::post_step(world, sim_events)` — consume `Killed`/`NpcKilled`, advance wait
   groups, emit `ComLine`/`ObjectiveUpdate`/`MissionResult`.

`SimWorld` stays generic; `MissionRuntime` does not own `SimWorld`. `acvd-server::Server` owns
both and calls the three steps. `acvd-mission` tests instantiate both directly.

### 1.4 Event model (compact, presentation-neutral)

```rust
enum MissionEvent {
    NpcSpawned { npc: NpcId, spec: NpcSpawnSpec, pos: [f32;3], yaw: f32 },
    NpcDespawned { npc: NpcId, reason: DespawnReason },
    ObjectiveUpdate { id: u32, text_bank: u32, text_id: i32, state: ObjectiveState },
    ComLine { offset: u32, text_bank: Option<u32>, seconds: Option<f32> },
    BossPhase { npc: NpcId, phase: u8, hp_ratio: f32 },
    MissionResult { success: bool, text_id: i32, message: Option<u32> },
}
```

`NpcSpawned` is reliable (clients need the spec); `NpcDespawned`, `ObjectiveUpdate`, `ComLine`,
`BossPhase`, `MissionResult` are reliable. Per-tick NPC transforms are the separate compact
`NpcRecord` (unreliable snapshot).

### 1.5 Lua 5.0 execution decision (recommended: pure-Rust bytecode VM)

| Option | Pros | Cons | Decision |
|---|---|---|---|
| **Pure-Rust Lua 5.0 bytecode VM (`acvd-lua`)** | Reads big-endian 5.0 directly; no C/unsafe; deterministic; sandboxable; WASM/server friendly; can run the exact shipped `.lc` | Must implement 5.0 undump + opcodes + tables/metatables/upvalues; semantic gaps are possible | **Recommended** |
| FFI to vendored Lua 5.0 C | Full semantics quickly; mature | C toolchain; big-endian chunk patch/byte-swap; unsafe; nondeterministic stdlibs; harder sandbox | Reject |
| Existing Rust Lua crate (`mlua`/`rlua`/`lua-in-rust`) | Reuses a VM | None supports Lua 5.0 bytecode; 5.1+ opcode/format differs; would need a converter and lose fidelity | Reject |
| Parse decompiled Lua source instead of bytecode | No undump | Depends on the decompiler, source drift, not the shipped artifact; still needs a VM | Fallback only |

`acvd-lua` scope for the slice:

* Undump: Lua 5.0 header (`\x1bLuaP`), endianness, int/size_t/instruction/number sizes,
  nested prototypes, constants, upvalues, debug info; validate/convert to host order.
* VM: `MOVE LOADK LOADBOOL LOADNIL GETUPVAL GETGLOBAL GETTABLE SETGLOBAL SETUPVAL SETTABLE
  NEWTABLE SELF ADD SUB MUL DIV POW UNM NOT CONCAT JMP EQ LT LE TEST CALL TAILCALL RETURN
  FORLOOP FORPREP TFORPREP TFORLOOP SETLIST CLOSE CLOSURE VARARG`.
* Values: nil/boolean/number/string/table/closure/userdata-token. Tables preserve insertion
  order for deterministic `pairs`/`ipairs`.
* Metatables: `__index` (table and function), `__newindex`, arithmetic/comparison, `__call`,
  `__concat`, `__tostring`.
* Base library: `assert type pairs ipairs next setmetatable getmetatable tostring tonumber error
  pcall select unpack rawget rawset rawequal`; minimal `string`/`math`/`table` only as scripts use.
* Host boundary: `Host` trait with `call(name, args) -> Value`; `context`/`aicontext`/`factory`
  are Lua tables with function fields bound to host closures (supports `:` calls without
  implementing C userdata). `OperationIdentifier(n)` returns a host token.
* No coroutines unless the Phase 0 scan finds a use; no IO, no clock, no `os`, no `debug`.
* Fail-fast on unsupported opcode/name: return an error with the chunk name, line, and opcode;
  the headless test fails with that context rather than silently diverging.

Conformance gates: `acvd-lua` tests undump + run `script/enemy/e6010.lc` (trivial) and
`script/ch0101/ac_0301.lc` with a recording host; compare the recorded host-call trace to a
checked-in expected trace (generated once from the same VM and reviewed).

### 1.6 EVD execution decision

EVD is currently undecoded. Phase 0 must produce an `EvdProgram` IR and an opcode table from
`event/mission/ch0101.evd` (and `ch0110.evd` as a second sample). The runtime only needs the
subset reached by `ch0101`:

* spawn a group (`ch0101_ENEMY_ALL` / `ch0101_ENEMY_AC`),
* wait for group dead / timer / area trigger,
* set objective / play COM line,
* boss phase (Target 2),
* mission complete/fail.

If the EVD opcode set proves too large for the slice, the **fallback** is a declarative
`sheets/mission_steps.csv` for `ch0101` (same `MissionRuntime` executor), with the EVD byte
offsets/strings as evidence. This preserves real XML/MSB/entity data and the headless state
machine; only the EVD bytecode execution is deferred. Do not replace the event architecture.

---

## 2. Phases and gates

### Phase 0 — XML/EVD/Lua audit & spikes (no gameplay changes)

Deliverables:

1. `sheets/missions.csv`: `mission_id,variant,map,chr,env,evd,message,voice_bank,bgm,se,notes,evidence`.
   Rows for `ch0101`, `ch6000`, `mission_3000`, `mission_3002`.
2. `sheets/lua_api.csv`: `api_name,kind,scripts,string_addr,binding_thunk,notes,evidence`.
   Every name in §0.5, classified.
3. `sheets/evd_ops.csv`: `opcode,name,args,semantics,evidence` for the `ch0101` subset.
4. `crates/acvd-formats/src/mission.rs`: XML loader with macro expansion + tests for
   `ch0101.xml`/`ch6000.xml` (skip when the ACV disc is absent, like `test_disc_v`).
5. `crates/acvd-formats/src/evd.rs`: header/string/event/op reader spike for `ch0101.evd`;
   document the EVD layout in `sheets/formats.csv`.
6. `crates/acvd-lua`: undump + VM skeleton; runs `e6010.lc` and `ac0301.lc` with a recording host.
7. `acvd-mission` crate skeleton + `tools/check-headless.ps1` includes `acvd-lua,acvd-mission`.
8. Audit commands (bounded output, no `rg`): `acvd-index q const <name>`, `q name`,
   `q callers`, `q func` for each Lua binding; `select-string` on the decompiled scripts for
   names; never dump whole scripts.

Gate:

```powershell
$env:CARGO_TARGET_DIR = "$PWD\target"; $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo test -p acvd-formats mission
cargo test -p acvd-formats evd
cargo test -p acvd-lua
.\tools\check-headless.ps1 -Packages acvd-sim,acvd-server,acvd-mission,acvd-lua
cargo run --release -p acvd-sheets -- preflight
.\target\release\acvd-index.exe audit
```

Stop if `ac0301.lc` cannot execute its first `InitialSetup` call, or if the EVD spike cannot
produce the `ch0101` group spawn sequence. Either is a real blocker, not a reason to fake data.

### Phase 1 — Headless `SimNpc` + Target 1 end-to-end

Split into 1a (sim plumbing) and 1b (mission/Lua/EVD).

**1a — `CombatantId` + `SimNpc` + AI move**

* `acvd-sim/src/ids.rs`: add `NpcId(u16)` and `CombatantId::{Player(NetId), Npc(NpcId)}`.
* `acvd-sim/src/weapons.rs`: `Projectile.owner`, `Missile.owner`, `Shot.shooter`, and damage
  events use `CombatantId`; add an enemy-shot spawn path from `AiShot` (reuse the existing
  `Projectile`/`Missile`/`Glue` types; no Bevy).
* `acvd-sim/src/npc.rs`: `SimNpc { id, spec, position, yaw, velocity, health, ai, team, alive,
  pose, boss_phase }`, `NpcSpec { model, behavior, logic, design_id, archetype, max_ap }`.
* Move the pure parts of `acvd-game::ai` (`EnemyAi`, `AiWeaponSlot`, `Archetype`, `AtkPathCost`,
  `AiShot`, `AiStepOutput`, `EnemyWeaponChip` logic) and `TargetHealth` into `acvd-sim`.
  `acvd-game::ai::update` becomes a thin adapter that reads `SimNpc` and writes Bevy
  transforms/animations/SFX.
* `acvd-sim/src/world.rs`: `npcs: BTreeMap<NpcId, SimNpc>`; `spawn_npc`, `step_npcs`,
  `npc_record_of`; resolve player/NPC damage symmetrically (NPC bullets damage ACs, AC bullets
  damage NPCs).
* `acvd-sim/src/events.rs`: `NpcSpawned`, `NpcDespawned`, `NpcKilled`, `NpcDamaged`; target/
  attacker types become `CombatantId`.

Gate 1a: deterministic tests `npc_ai_steps`, `enemy_projectile_damages_player`,
`player_projectile_kills_npc`, `npc_records_roundtrip`.

**1b — Mission runtime for `ch0101`**

* `acvd-mission/src/runtime.rs`: load `MissionDef`, resolve `<Area>`, load the Chr MSB, spawn
  `ch0101_ENEMY_ALL` (ATK01..09) and `ch0101_ENEMY_AC`/`AC2` at their MSB placements; drive
  objectives/COM/win/fail.
* `acvd-mission/src/evd_vm.rs`: execute the `ch0101` EVD subset into `MissionStep`s.
* `acvd-mission/src/lua_host.rs`: host bindings for the `ac_0301.lua` op set; MTs may temporarily
  use the existing `EnemyAi` archetypes while the Lua op set is expanded. The AC must run through
  the Lua VM to prove the host boundary.
* Player health: mission failure on AC destruction; co-op respawn/fail policy is a
  `ServerConfig`/mission flag, not hard-coded.
* Npc AP scaling: `scale = 1.0 + 0.5 * (player_count - 1)`, clamped to 4 players; store the
  curve in `sheets/missions.csv` as a design value with a note (no 360 evidence yet).

Gate 1b: `cargo test -p acvd-mission -- mission_ch0101` asserts:

* real XML + Chr MSB loaded;
* `NpcSpawned` for ATK01..09 then ENEMY_AC/AC2;
* `ObjectiveUpdate` and `ComLine` events in order;
* player shots destroy NPCs through `EnemyWeaponSpec`-derived stats and sim projectiles;
* `MissionResult { success: true }`;
* a second run produces an identical event trace (determinism);
* a player-death script produces `MissionResult { success: false }`.

Also run `cargo test --workspace`, `check-headless.ps1`, `acvd-index audit`.

### Phase 2 — Playable Target Mission 1

* `acvd-game/src/mission.rs`: presentation plugin. Consume `MissionEvent` + `NpcRecord`; spawn
  Bevy NPC rigs via the refactored `targets::spawn_npc`, drive animations/FFX/SFX, HUD objective,
  COM subtitle/voice, Mission Complete/Fail screen.
* Mission text: load `lang/en/text/mission/<Message>.fmg` (for `ch0101`) in addition to
  `aisys.fmg`; map EVD text ids/voice offsets to `ComLine { offset, text_bank, ... }`.
* `acvd-game --mission ch0101` implicitly enables the listen server (solo loopback) unless
  `--connect` is given. `--listen --mission ch0101` is the co-op host. No new client-side sim.
* `targets.rs`/`ai.rs` are adapters; no second AI implementation remains.

Gate: event→presentation mapping tests; mission runs to completion in `cargo test` and in
`acvd-game --listen --mission ch0101`. Visual validation is deferred to the implementation task
and must follow AGENTS (max 2 `--shot` captures; no Xenia, no `--wait` sweeps). This planning task
does not run `--shot`.

### Phase 3 — Playable Target Bossfight (`e6010` first)

* `MissionRuntime` boss mode: spawn `e6010` at `m2100_boss.msb`, run its route/TAE presentation
  state, emit `BossPhase` and `MissionResult`.
* Host addition: `IsBootOn`/`GetCautionState`/`SetAltitudeParam`/`Op_ShootMssl` are the only
  `e6010.lua` needs; the rest is route/TAE.
* HUD boss bar and phase COM lines.
* Second boss `e6050` (multi-part) is a separate follow-up using the same `SimNpc`/`BossPhase`
  pipeline; do not block `e6010` on it.

Gate: headless `boss_e6010` test (spawn, route tick, phase event, kill → result); playable
in-game. `npc_ap_scales_with_player_count` test.

### Phase 4 — Sven Co-op `NpcRecord` + server-authoritative mission sync

* `acvd-proto`:
  - `NpcRecord` (20 B target): `npc_id:u8, pos:[u16;3], yaw:u16, ap:u8, flags:u8, pose:u8,
    model:u8, boss_phase:u8, target:u8, pitch:u8, reserved:u8`.
  - `NpcSpawn` reliable: `npc_id, palette_id, model_id, max_ap, team, boss, pos, yaw`.
  - `NpcDespawn`, `MissionEventWire` (compact tags), `MapChange { epoch, map_id, mission_id }`.
  - Extend `SnapshotPacket` with `npcs`; extend `WorldState` with `npc_spawns` + mission state;
    bump `PROTOCOL_VERSION` to 4; golden tests for every size.
* `acvd-server`:
  - `RecordSet` builds AC + NPC records; `snapshot::build` packs local state + ACs + NPCs into
    ≤2 packets, ≤1100 B each. Deterministic overflow rule: drop far NPCs first, then reduce.
  - `InterestManager` gets an NPC grid; boss/locked NPC always tier 0.
  - `Server` owns `MissionRuntime`; steps pre/world/post; sends mission events reliably; late
    join gets `WorldState` with NPC spawns + mission state; `MapChange` handshake pauses ticks,
    waits for client acks (timeout), then swaps map/mission and sends the new `WorldState`.
  - Player-count AP scaling is applied at spawn; no client-side scaling.
* `acvd-game/src/net`:
  - `NpcSpawn`/`NpcDespawn`/`MissionEvent`/`MapChange` handling; remote NPC interpolation; map
    asset reload on `MapChange`.
  - Assert/test that a `--connect` client never constructs a `MissionRuntime`/Lua VM.
* Budget test: 24 clients + 64 NPCs, visible worst case; assert max packet ≤1100 B, ≤2 packets,
  no missing local state.

Gate: `cargo test -p acvd-server --release -- --ignored soak --test-threads=1` 3/3;
`cargo test --workspace`; `check-headless.ps1`; `acvd-index audit`.

### Phase 5 — Verdict Day mission loading (out of scope)

Reserve seams: `MissionId`/`MissionDef` are disc-path-driven, `MapChange` carries `map_id`,
`NpcSpawn` uses a palette, and the EVD/Lua VMs are version-agnostic. Re-audit VD
`mission/chXXXX.xml`/EVD/scripts when that task is picked. `N-WGIX/v`/`To-605A` are candidates
for this phase, not Phase 3.

---

## 3. File-level change map

### Workspace / tools

| File | Change |
|---|---|
| `Cargo.toml` | add `crates/acvd-lua`, `crates/acvd-mission` to members; add `roxmltree` to `acvd-formats`; add deps to `acvd-server` |
| `crates/acvd-formats/Cargo.toml` | `roxmltree.workspace = true` |
| `crates/acvd-lua/Cargo.toml` | new: `anyhow`, `bytes` |
| `crates/acvd-mission/Cargo.toml` | new: `acvd-formats`, `acvd-sim`, `acvd-data`, `acvd-proto`, `acvd-lua`, `glam`, `anyhow` |
| `crates/acvd-server/Cargo.toml` | `acvd-mission = { path = "../acvd-mission" }` |
| `tools/check-headless.ps1` | default `Packages = @("acvd-sim","acvd-server","acvd-mission","acvd-lua")` |

### `acvd-formats`

| File | Change |
|---|---|
| `src/mission.rs` | new: `MissionId`, `MissionDef`, `MissionVariant`, `MissionArea`, `MacroTable`, `read`/`read_from_disc`; `roxmltree` parse; validate disc paths |
| `src/evd.rs` | new: `EvdProgram`, `EvdEvent`, `EvdOp`, `read`, `strings`; EVD header/string/op tables |
| `src/lib.rs` | `pub mod mission; pub mod evd;` |
| `examples/acv_maps.rs` | optional: replace ad-hoc `<Chr>` splitting with `mission`/`msb` helpers; not required for the slice |
| `src/vfs.rs` | tests for `mission/ch0101.xml` and bundle EVD paths; no API change unless macro expansion needs it |

### `acvd-lua` (new)

| File | Change |
|---|---|
| `src/lib.rs` | `LuaVm`, `Value`, `Table`, `Closure`, `Host`, `LuaError` |
| `src/undump.rs` | Lua 5.0 big-endian undump |
| `src/vm.rs` | opcode dispatch, call frames, upvalues, metatables |
| `src/stdlib.rs` | base/table/string/math subset |
| `src/host.rs` | host-call trait + token values |
| `tests/undump.rs`, `tests/vm.rs`, `tests/ch0101.rs` | header/opcode/conformance traces |

### `acvd-sim`

| File | Change |
|---|---|
| `src/ids.rs` | `NpcId`, `CombatantId` |
| `src/ai.rs` | new: moved `EnemyAi`/`AiWeaponSlot`/`Archetype`/`AtkPathCost`/`AiShot`/`AiStepOutput`/`EnemyWeaponChip` logic; no Bevy |
| `src/npc.rs` | new: `SimNpc`, `NpcSpec`, `NpcHealth` (from `TargetHealth`), spawn/step |
| `src/events.rs` | NPC events; `CombatantId` targets/attackers |
| `src/weapons.rs` | `CombatantId` ownership; enemy-shot spawn/step; keep `EnemyWeaponSpec` |
| `src/world.rs` | `npcs` map, `spawn_npc`, `step_npcs`, `npc_record_of`, symmetric damage |
| `src/lib.rs` | `pub mod ai; pub mod npc;` |
| tests | 1a gates above |

### `acvd-mission` (new)

| File | Change |
|---|---|
| `src/lib.rs` | `Mission`, `MissionRuntime`, `MissionState`, `MissionEvent`, `MissionStep`, `NpcSpawnSpec` |
| `src/runtime.rs` | pre/post step, group spawning, objectives, win/fail, AP scaling |
| `src/evd_vm.rs` | EVD → `MissionStep` subset (fail-fast) |
| `src/lua_host.rs` | `acvd-lua` host bindings for `ac_0301.lua` + `e6010.lua` |
| `src/groups.rs` | `GroupId`, wave tracking |
| `tests/ch0101.rs`, `tests/evd_ch0101.rs`, `tests/lua_ac0301.rs` | Phase 1 gates |

### `acvd-proto`

| File | Change |
|---|---|
| `src/ids.rs` | wire `NpcId` (u8 or u16) |
| `src/messages.rs` | `NpcRecord`, `NpcSpawn`, `NpcDespawn`, `MissionEventWire`, `MapChange`; `SnapshotPacket.npcs`; `WorldState.npc_spawns` + mission state; `PROTOCOL_VERSION = 4` |
| `src/lib.rs` | re-exports |
| `tests/golden.rs` | sizes: `NpcRecord == 20` (or 24), packet budgets |

### `acvd-server`

| File | Change |
|---|---|
| `src/config.rs` | `mission: Option<String>`, `mission_variant`, `mission_player_scale` |
| `src/server.rs` | own `Option<MissionRuntime>`; pre/world/post step; mission events; NPC record set; mission fail policy |
| `src/snapshot.rs` | `RecordSet.npcs`; pack NPC records; deterministic overflow |
| `src/interest.rs` | NPC grid + visibility tiers; boss/locked promotion |
| `src/main.rs` | `--mission`, `--boss`, `--mission-variant` |
| `tests/mission_sync.rs`, `tests/npc_interest.rs` | Phase 4 gates |

### `acvd-game`

| File | Change |
|---|---|
| `src/mission.rs` | new presentation plugin: NPC spawn/despawn, HUD objective, boss bar, result screen |
| `src/targets.rs` | split `spawn` into reusable `spawn_npc(spec)`; use `sim::npc::NpcHealth` |
| `src/ai.rs` | remove moved state/step; keep Bevy adapter (`update`) reading `SimNpc` |
| `src/subtitle.rs` | mission FMG bank + `ComLine` from mission events |
| `src/voice.rs` | mission dialogue offset/text-id mapping; keep `ComLine` |
| `src/hud.rs` | objective text, boss bar, mission complete/fail |
| `src/main.rs` | `--mission <id>`, `--boss <id>`, `--mission-variant`; mission mode implies `--listen` unless `--connect` |
| `src/net/session.rs` | `NpcSpawn`/`NpcDespawn`/`MissionEvent`/`MapChange` handling; remote NPC records |
| `src/net/view.rs` | remote NPC presentation/interpolation |

### Sheets / docs

| File | Change |
|---|---|
| `sheets/missions.csv` | new: mission defs, variants, boss rows, AP scale, evidence |
| `sheets/lua_api.csv` | new: Lua C-API host names, 360 string/thunk evidence |
| `sheets/evd_ops.csv` | new: EVD opcode table for the `ch0101` subset |
| `sheets/mission_steps.csv` | only if the EVD fallback is used; declarative steps + EVD evidence |
| `sheets/systems.csv` | update `missions`, `events`, `scripts` status |
| `sheets/formats.csv` | update `.evd` row when read; `.xml` mission row when parsed |
| `sheets/symbols.csv` | append newly named 360 binding functions |
| `docs/open.md` / `docs/archive.md` | task end: status, addresses, dead ends |

---

## 4. Wire details (Phase 4)

### 4.1 `NpcRecord` (20 B target)

```
npc_id:u8  pos:[u16;3]  yaw:u16  ap:u8  flags:u8  pose:u8  model:u8
boss_phase:u8  target:u8  pitch:u8  reserved:u8
```

Flags: alive, engaged, staggered, boss, team. `pos` uses the same `PosQuantizer` as `AcRecord`.
`ap` is `(ap / max_ap * 255)`. `target` is the player NetId or 0. `model` indexes the mission
palette sent in `NpcSpawn`/`WorldState`. 64 NPCs = 1,280 B, so two 1100 B packets cover the
worst case; the splitter must pack local state first.

### 4.2 Budget and interest

* Keep `MAX_SNAPSHOT_BYTES = 1100`, max two packets/tick.
* Reuse the AC interest tiers for NPCs; cull beyond 800 m; promote boss/locked/damaged NPCs to
  near. Far NPCs use a reduced record (position/yaw/flags only) if the packet is full.
* Golden test: 24 clients + 64 NPCs, visible worst case, assert packet sizes and no missing local
  state.

### 4.3 `MapChange`

Reliable `MapChange { epoch, map_id, mission_id }`; clients load the new map assets, ack; server
pauses ticks, swaps `Collision` + `MissionRuntime`, sends `WorldState` (players, NPC spawns,
mission state, destructibles), resumes. Late join always receives the current epoch. A timeout
aborts the transition and keeps the old world.

### 4.4 Server-only execution

The Lua VM/EVD runtime live only in `acvd-server`/`acvd-mission`. Clients receive `NpcSpawn` +
`NpcRecord` + `MissionEvent` and never execute scripts. Add a test that a `--connect` session
has no `MissionRuntime` (compile-time separation where possible, runtime assert otherwise).

---

## 5. Verification gates (all phases)

```powershell
$env:CARGO_TARGET_DIR = "$PWD\target"; $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo test --workspace
cargo test -p acvd-lua
cargo test -p acvd-mission -- mission_ch0101 --nocapture
cargo test -p acvd-server --release -- --ignored soak --test-threads=1
.\tools\check-headless.ps1 -Packages acvd-sim,acvd-server,acvd-mission,acvd-lua
cargo run --release -p acvd-sheets -- preflight
.\target\release\acvd-index.exe audit
py tools\param_coverage.py
```

Additional gates:

* `cargo test -p acvd-mission -- boss_e6010` (Phase 3).
* `cargo test -p acvd-server mission_sync npc_interest` (Phase 4).
* Determinism: two runs of the `ch0101` headless test produce identical event traces.
* `acvd-index audit` must stay at 0 mismatches / 0 PS3 citations; `acvd-sheets preflight` 0 errors.
* No Xenia, no `--shot` in Phases 0-1. Phase 2/3 visual checks are deferred to the implementation
  task and must follow AGENTS (max 2 `--shot`; no Xenia unless the user explicitly approves).

---

## 6. Risks and mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| EVD format unknown / larger than the slice | **High** | Phase 0 spike with hard gate; fallback to `sheets/mission_steps.csv` using the same `MissionRuntime`, real XML/MSB/entity data; never fake the event architecture |
| Lua 5.0 VM semantic gaps (metatables, varargs, string lib) | **High** | Bytecode-only VM; conformance trace for `e6010.lc` + `ac0301.lc`; fail-fast on unsupported opcode/name; expand op set with coverage tests |
| `CombatantId` refactor touches projectiles/events/damage/server | **High** | Do it in 1a before AI extraction; mechanical changes; add round-trip tests for player↔NPC damage; keep `NetId` conversions at the wire boundary |
| AI extraction from Bevy breaks AC TEST | Medium | Move pure `EnemyAi` first; keep `acvd-game::ai` adapter and existing tests; only then switch mission NPCs to it |
| Lua host scheduler fidelity (`Op_*` layer/candidacy semantics) | Medium | Start with the `ac_0301` op set; document simplifications; use traces from the 360 scripts; do not claim parity beyond the tested set |
| Co-op packet budget with NPCs | Medium | 20 B `NpcRecord`, interest tiers, two-packet split, reduced far records; 24-client/64-NPC budget test |
| Solo/co-op divergence | Medium | Mission mode always uses the in-process listen server; no client Lua; same `MissionRuntime` and `SimWorld`; determinism test |
| Hard-coded game constants | Medium | All new facts go to `sheets/missions.csv`/`lua_api.csv`/`evd_ops.csv` with 360 evidence; no constants without a sheet row or address comment |
| `N-WGIX/v`/`To-605A` unavailable in ACV data | Low | Defer to Phase 5 (VD mission loading); recommend `e6010`/`e6050` for the slice |
| Private/generated files committed | Low | Follow AGENTS: never `git add -f`; stage only touched source/plan/sheet files |

---

## 7. Explicit decisions / non-goals

* **Target 1 = `ch0101`** (Order mission, 9 wave enemies + 2 ACs, one unique Lua AI script).
* **Target 2 = `e6010` first**, `e6050` second; `N-WGIX/v`/`To-605A` deferred to VD loading.
* **Lua = pure-Rust `acvd-lua` VM**, not FFI/existing crates. EVD = separate event runtime.
* **Mission flow is EVD, not Lua.** The plan does not mislabel `.lc` as mission scripts.
* **Solo = in-process listen server**, not the legacy client-authoritative solo path, for mission
  mode. Garage/AC TEST keep their current path.
* **No source edits in this planning task.** The next step is an implementation-capable agent
  executing Phase 0, then Phase 1a/1b, with the gates above.
* **Out of scope:** Verdict Day mission loading, literal Sven Co-op mod integration, full 360
  AI parity for every `script/enemy/*.lc`, and visual polish beyond the event-driven presentation.
