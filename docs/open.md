# Status and task list

Each chat takes **one** open task, works it, and updates this file before ending: move it to
`docs/archive.md` with a one-line summary, record findings (360 addresses, file layouts, dead ends)
under the task, and add any new tasks it uncovered. Per-system data/runtime status also lives in
`sheets/systems.csv`; keep both in step.

Runtime probes are agent-driven: `run.ps1 PROBES -Recipe tools\xenia\recipes\ac_test.txt` boots
the disc, drives the menus into AC TEST with the scripted controller and plays the recipe's
walk / look / boost / glide / quick-boost / jump steps (`docs/xenia-probes.md`; recipes
`walkabout`, `boost_vfx`, `boost_glide`). Firing is `trigger R 1 SEC` / `RB`; no committed recipe
fires yet, so the first firing run should confirm the binding with a weapon probe. The m4000
start point faces a wall. Recipes below
replace the older "user at the controls" runs; ask the user only for states no recipe reaches
(a specific story mission). For booster/FX test runs use preset design **5010**, not 5001:
5001 has no front boosters (`l2_boost`, core dummy 25/26), so front-nozzle FX never spawn.

## Open

- **PARAM coverage — localized orphan review**: `AcProfileInfo` (`lang/jp/param/acprofileinfo.bin`), `AcTextInfo` (`lang/jp/param/actextinfo.bin`), and `MissionInfo` (`lang/jp/param/missioninfo.bin` + `trial_missioninfo.bin`) are the only 0-hit tables left in the automated sweep (29 `UNWIRED` fields). They are `lang/*` tables, so prove the localization loader path on the 360 (or the exact reason they are dead) before adding ignore rows; the four paramlist XMLs, regulation binders, Lua, and fixed `ACV2.pe` strings do not enumerate the `lang/$(Lang)/param` loader.
- **PARAM coverage sweep (arms/legs/core)**: batch 2 closed the remaining `GrowParts*` siblings (`GrowPartsPatternParamSt` 30, `GrowPartsBladeParamSt` 6, `GrowPartsBulletParamSt` 6) as the same World Mode server parts-growth envelope (`0x82341080`/`0x82341100` pack into `0x82341618`, pattern `0x82330e08` -> `0x82341328`, server sync `0x82aeb2e0`) and resolved `AcCtrlParam` (59 derived write-only intermediates, each tied to a wired terminal field; `ow_cooltime_lv*`/`ow_mode_time` are the unbuilt OW cooldown display). Also fixed `param_coverage.py` truncating every file at the first `#[cfg(test)]`, which had hidden live garage/weapons accesses. Batch 3 wired all 18 `ColoringSetSt` RGB fields as Garage Paint > Presets `COLOR SET <id>` rows (360 `GetColorSet` `0x8248d9c8` -> `0x8248c928` RGB->RGBA, `SetColorSet` `0x8248da48`). Batch 4 closed `EmblemPieceParamSt` (10) and its sibling `EmblemCategoryInfoSt` (3) as the unbuilt emblem piece-editor catalog. The piece table is ParamFile id `0x4f` (`EmblemPieceParam_ref 0x823320f0` -> ref ctor `0x82498cb8`; field getters `0x82498ce0` category, `0x82498cf8` group, `0x82498d10` piece_id+existing, `0x82498d40` price, `0x82498d58` disp_index, `0x82498d70`/`d98`/`dc0`/`e18` init_type 0-3, `0x82498de8` achievement, `0x82498e00` disable_edit, `0x82498e40`/`e68` DLC-team, `0x82498e90` piece_id). Consumed only by the editor piece-list builder `0x82718730` (filters init_type/b_disable_edit/b_dlc_team_emblem, sorts by disp_index), the piece DB `0x82621858`/`0x82621988`, and the shop price lookup `0x8272dc00` -> `0x826222d0`. The category table is ParamFile id `0x50`, stored beside pieces by `0x82621858`, with row ids enumerated by `0x826218c0`; no direct field reader exists in `ACV2.pe`. The rewrite's Emblem tab only selects whole `image/emblem/im*.tpf` textures (no piece composition), so all 13 are ignored with those addresses. Batch 5 closed `CustomGaragePartsSt` (5) as the unbuilt garage decoration purchase/placement catalog (ParamFile id `0x52`; consumers `0x824927a0`/`0x82492890`/`0x824933b0`/`0x82493c40`/`0x824947a8`/`0x82494508`, getters `0x824922e0`/`0x82492300`/`0x824923b0`, scene 2500 `0x826266a8`) and the shared `CustomGarageSt` siblings (price `0x82492530`, init_type `0x824921f8`, thumbnails `0x82492120`/`0x82492140` ignored; `camera_look_at_move_dist` wired via `0x8249c530` -> `0x825d0be8` XZ clamp). `arms/legs/core` is now 4 unwired (160 wired, 157 ignored); batch 6 resolved all 4 `Assemble` tuning fields: `en_drain_scale` (+0x14) and `en_output_scale` (+0x20) are folded into the generated `AcCtrlParam` EN fields (`0x82868f40`/`0x82868f80`, callers `0x8286bd68`/`0x8286be50`), and `fcs_sight_base_x/y` (+0x324/+0x320) only feed the 360 lock-cursor angular scale matrix (`0x829d4e40` -> sight +0x20/+0x24 -> `0x829d2120`) while the rewrite cursor uses world projection. Batch 7 closed the last 4 `arms/legs/core` fields and all 18 `damage/defense` fields. `PartsShopLineup` `level_min`/`parts_category`/`parts_id` are the shop catalog's level filter, clamped category and part id (`0x82315678` ParamFile `0x66` -> `0x82ad4d58`: `lhz 0(row)` vs player level at `0x82ad4dd4`, `lbz 2(row)` -> `0x8249a140`, `lhz 4(row)` -> `sth +0x5c` -> `0x82ad4f70`); the rewrite has no parts-shop scene, so 3 are ignored. `AcAssemblyDesignSt.squad_number` (`+0x54`) is copied into the live design by `0x82331a48`/`0x82331b18` and read only by the online player-list builder `0x825b2318` (`0x825b2434` -> `0x824bdba0`); the rewrite has no match player list/squad editor and its wire loadout drops it, so 1 is ignored. `damage/defense`: `Damage.recoil_scale` (`+0x00`) is now read as the generated `DAMAGE.recoil_scale` in `acvd-sim::damage` (360 `0x82984438` -> `lfs 0(r3)` at `0x82984518` -> `fmuls`); 4 `AcvDestroyParamSt` debris fields are wired in `debris.rs` (`destroy_motion_type` gate `0x82c85974`, `rotation_rate` `+0x34` -> record `+0xe` at `0x82d0a4c0`, `b_spread_from_parent` `+0x14` -> record bit 31 at `0x82d0a4e4`, `b_apply_bullet_force` `+0x37` -> record bit 29 at `0x82d0a528`), while `b_sfx_dir_outside`/`tae_scenario_id` (unbuilt debris SFX-direction/TAE layers), `DestroyApSt.b_obj_break_bullet_enable` (no obj-break bullet class; `0x82c01c30` <- `0x8283adc0` -> `0x829ad168`), and the 10 `EnemyBreakRewardDataSt` chapters (ParamFile `0x3c`; typed getter `0x82330cc8` has no callers/xrefs and no code reads the rows; debriefing economy unbuilt) are ignored. `arms/legs/core` and `damage/defense` are now 0 unwired; next `--next` is `sfx/tae` (76), then `weapons/bullets` (165). `SystemColorSt` (`colorpalette.bin`) shares the AcColor bind registration (`0x82463ce8`) but is a separate system-colour family for the paint PAL grid + FE/menu/HUD colours and remains UNWIRED. Batch 8 (sfx/tae turbo) closed 68 fields: 17 StaticDrawParam HUD fields now use the named `STATIC_DRAW_PARAM`, EnemyAnimeIntpolationDataSt wired 6 (jump/land/blade ignored), SfxSeSetSt.sound_category formats the destroy cue via `Sound_formatCue 0x82b47758`/`0x8371c688`, and EventMessageSt/TextMap (17), MapSfx water (4), AcAnimParam (2), MoviePlayInfoSt (9), DrawAutoBlinkParamSt (5), DrawSelfillumeParamSt (4) and fe_locksight_scale are ignored with 360 proof. `sfx/tae` was then 8 unwired (54 wired / 65 ignored). Batch 9 (sfx/tae + weapons/bullets turbo) closed `SfxLimitparamSt` (8) as the options-only SFX-density/impact-repeat table: `system/paramlist.xml` entry 23, rows 0-3 デフォルト/やや少なめ/少なめ/最低限, density byte at `0x8294f6e8` selecting the sibling `MapSfxparam` row (`0x829493f0` -> `0x82330c68` id `0x41`); the rewrite has no density option or repeat-frame/range gate. `sfx/tae` is now 4 unwired (the 4 `DrawSelfillumeParamSt` rows were removed by the audit below). Commit `9a9c8b7` wired the 11 `BullethitParamSt` map columns (`stone2`..`bottom_water2`) as `map_hit_fx` per `GroundSurface` (360 `0x829ee2c8` switches on HMD material id `0x82b9da38`, table `0x8371d460`, and returns the row's `(bullet, map)` pair; terrain/missile impacts use the map half) but also over-ignored 90 live combat fields to hit a quota. Fixed by `tooling: rescue live combat fields from 9a9c8b7 and split dead vs deferred coverage`: the 27 `BulletMissileSt`, 26 `EnemyWeaponSt`, 11 `BulletExplosionSt`, and 12 AC/shield/building/spark `BullethitParamSt` rows were removed so those fields return to UNWIRED; the 14 `BulletStatusErrorSt` status/jam fields stay as `deferred` (real 360 status-error table; only `hit_radius` is read as a blast fallback, the jam/performance effects are unbuilt). `sheets/param_ignore.csv` is now `struct,field,kind,reason,evidence` with `kind` strictly `dead` (0 `ACV2.pe` consumers, orphaned table, or already derived into a wired field) or `deferred` (real 360 system whose scene/mode is unbuilt); `param_coverage.py` prints `pad`/`dead`/`deferred`/`wired`/`unwired` separately. The `57c7678` audit kept the 2 `AcAnimParam` weapon-arm blend-length rows as `dead` (they duplicate the wired `WEAPON_ARM_*_BLEND_FRAMES` 10/80 constants) and removed the 4 `DrawSelfillumeParamSt` rows to UNWIRED (real 360 self-illumination pass, not unused/duplicate). `weapons/bullets` was 104 unwired + 19 deferred. Batch 10 closed `EnemyWeaponSt` (26): `param/enemy/enemyweapon.bin` rows are 0x44 bytes (paramlist resource 31 -> ParamFile id 0x1f), resolved by `0x829514e0` and returned per slot by `0x82951750`; getters `0x82950300..0x82950688` give poly/jcon/lock/virtual-target, equip/release/charge anims, cone, stiff, blade wave, self-hit, curved fire, name/anime group, and bullet-direction columns. Units: `ShootConeAngle`/force-bend angles are degrees scaled by `0x8371c0e8` (deg2rad) in `0x82950b98`/`0x82950bc8`/`0x82950bf0`; `BulletDir_ZeroErrorLockFrame` is frames scaled by `0x82004408` (1/60) in `0x829505d8`; `ShootStiffFrame` is joint frames passed by `0x8293f390` to `0x82bf1660`; snipe follow speeds are degrees/frame clamped in `0x829e6810`; the bullet-direction chain `0x8291f7c8` picks target-point radius (mode 0), un-direction range, bias, snipe rate (mode 5), zero-error lock (mode 6), and `0x8296d798` gates curved fire on attack type 3. Wired as `acvd-sim::weapons::EnemyWeaponSpec` + `EnemyAi` aim/fire state (virtual target, lock dir, cone/bend acceptance, target-point scatter with lock decay, snipe follow/rate, stiff timer, auto-shoot, equip/release/charge clip playback) with 9 sim + 3 game tests. Batch 11 closed `BullethitParamSt` (12 AC/shield/building/spark columns): `BullethitParam_surfacePair` `0x829ee2c8` switches on the HMD material id from `HmdMaterial_id` `0x82b9da38` (table `0x8371d460`, jump table `0x829ee304`: 7 shield_low, 10 wet_ac, 11 dry_ac, 12 virtual/ac_hi, 13 building, 14 shield_hi, 15 spark) and returns the `(bullet, map)` i16 pair; `0x8298a4f8` keeps the bullet half for target hits (FX `0x82b88a78`, cue `0x82b47758`/`0x82c4cb50`) while `0x82992950` keeps both and the map path `0x829930d0` -> `0x82992f48`/`0x82993000` uses the map half. Wired as `acvd-sim::collision::HmdMaterial` (id/surface mapping + pair selection) and per-material target-hit FX/cues in `acvd-game::weapons`; `GroundSurface` gained `Building`/`Spark` (groundsfxparam default column for ids 13/15, `0x829ee1d0` +0x16) and `HitSe` carries the `bullethitseparam` row so map cues use the `_2` column. `weapons/bullets` is now 66 unwired + 19 deferred (181 wired); next `--next` is `BulletExplosionSt` (9). Batch 12 closed `BulletExplosionSt` (9): `0x8298f7b0` (jump table `0x8298f7f8`) dispatches behavior 4 to the explosion ball `0x828e7428`/`0x828e75e8`; `0x828e7278` grows the sphere `InitRadius + (MaxRadius - InitRadius) * clamp(elapsed/DamageFrame 0..1)` from `+0x20/+0x24/+0x28`; `0x828e72e0` decays damage as `max(clamp(1 - elapsed/DamageFrame 0..1), MinEffectRate * 0.01)` (`0x820026d0` = 0.01, `+0x3d`) and branches on `DamageHitCount` `+0x3c`; `0x8298fd00` reads `+0x3c` into hit-sphere ctor `0x8298fea0`, and `0x829a8a28` enforces the per-target hit count; case 4 at `0x8298f90c` reads `FlashRange +0x30`/`FlashTime +0x34` into flash ctor `0x828e73b0` (`0x828e77a0` range = flash*0.5); `0x8298f730` maps `bWireThrough +0x6` to the `0x20100004` collision mask; `0x8298e458` passes `MinEffectRate` to area-damage ctor `0x823823e0`. Wired all six live fields into `acvd-sim::weapons::ImpactBlast` (radius growth, damage schedule `explosion_hits`, wire filter) + `acvd-sim::world::apply_blast` + the Bevy blast helpers; 3 ignored with proof (`damage_frame_decay_rate` dead: only generic impact class `0x820a2218`/`0x828dd528` reads `+0x2c`, not behavior 4; `DecayDiffsibility`/`DecayPenetrability` deferred: AP path `0x8298be98`->`0x827ca448` uses power/recoil only, no spread/penetration system). `weapons/bullets` is now 55 unwired + 21 deferred + 1 dead (189 wired); next `--next` was `AiacWeaponChipParameter` (8). Batch 13 closed `AiacWeaponChipParameter` (8): `ParamFile id 0x59` (system/paramlist.xml resource 89 `airesource/AIAcWeaponChipParameter.bin`; typed getter `0x82330db8` -> `0x82330c68`). `MTAiWeaponState` ctor helper `0x823c7ff0` selects one row per weapon through `0x8239fc28` (AI config `+0x52..+0x5e` = `AC_AI_PARAM_ST.wep_ctrl_lv_*`, all shipped rows 110 rifle / 210 charge / 310 missile / 410 rigid blade / 510 EN blade / 610 lockable stance / 710 no-lock stance) and copies the 0x40-byte row into the `AiWeaponCapability` slot at `+0x118` (slot getter `0x823c7638`; vtable `0x820162a8` slot 0x4c; slot header vtable/type word `0x82016100`). Script getters `0x8368e160` GetFlashPanicType, `0x8368e260` GetNoHitRate, `0x8368e2c8`/`0x8368e330` GetNoShootTimeMin/Max, `0x8368e398` GetNoHitRadius, `0x8368e468` GetPurgeDist, `0x8368e878` GetChargeRate, `0x8368eae8` GetSnipeCheckType feed `OpBuilder.lua`/`DefaultMemberAI.lua`/`operations.lua`. Wired 7 into `acvd-sim::weapons::EnemyWeaponChip` + `EnemyAi` weapon slots: `nohit_rate`/`nohit_rad` deliberate-miss roll + radial aim offset, `no_shoot_min/max` post-burst `Op_Nothing` idle, `purge_dist` `WeaponPurge`/`Unaim` latch, `charge_rate` `CreateShootCharge` hold fraction, `snipe_check_type` `IsSideWeaponLosOk` gate using a second side-weapon LOS ray; `chip_for_gun` selects the row per gameplay category. `type_flash_panic` is `deferred` (flash-error status subsystem absent; `BulletExplosionSt` flash fields drive lens flare VFX only). 3 sim + 5 game tests cite the addresses. `weapons/bullets` is now 47 unwired + 22 deferred + 1 dead (196 wired); next `--next` is `WeaponsoundParamSt` (7). Batch 14 closed `WeaponsoundParamSt` (7): `0x82892790` loads the ParamFile 0x15 row, `0x82891e18` fills the 10-halfword default block, and `0x82891e68` copies the row cues; the AcSfxCtrl ctor `0x82893890` copies the block to +0x740 and `0x82893ec0` reads +0x740..+0x74c, `0x82891ce8` selects fly_loop (+0xC), after_accel (+0xE) or after_accel_follow (+0x10) from the thrust sign, and `0x82893624` loads se_range_type (+0x752) which `0x82834580` stores at the SE event +0 (`0x828345dc`) before `0x82835030` forwards it to `0x82b88a78`. Wired the 7 fields onto `acvd-sim`/`acvd-game` `Gun`: reload/magazine_reload are scheduled `reload_frame` 60 Hz ticks after the shot (`start_reload`/`tick_reload_cue`, empty magazine uses magazine_reload), charged is a one-shot full-charge cue (hands + OW `ChargeComplete`), fly_loop starts as a looping voice parented to each Projectile/Missile, after_accel_follow plays at missile boost ignition, and se_range_type rides every voice as `sound::CueRange`. 1 sim + 4 game tests. `weapons/bullets` is now 34 unwired + 28 deferred + 1 dead (203 wired); next `--next` is `BulletAriseSt` (6). Batch 15 closed `AiWeaponGrowCalcPointSt` (6) as deferred UNAC AI growth: `param/aigrowweapon.bin` + `param/def/aiweapongrowcalcpoint.def` sit in the `system/paramlist.xml` AI-growth-evaluation ResourceList with `aigrowparam.bin` and `aiextendexptable.bin`; ParamFile ids 0x5e/0x5f are only registered by the SVFW message param-id-table builder `0x82933660` (table `0x83912420`, helper `0x82933620`, factory `0x829360b0` message types 0x131/0x133) and no typed row getter `0x82330c68` call site uses the literal id 0x5f. The family is the AiExtend menu/network progression: `AiExtendScene LoadThread` `0x82082d30` -> `0x827a5168`, `AiExtendSceneManager.cpp` `0x82082e40`, `AiExtendLevelUpReward` load `0x827a3818`, `SVFWRequestMessage.RequestGetAiExtend/Response/UpdateAiExtend` `0x82182520`/`0x82182548`/`0x82182578` -> `0x8323dbf0`/`0x8323dc30`/`0x8323dd90`, and `AIGROWUSE_base` `0x8203dfa4` -> `0x825585a0`. The rewrite has no AiExtend/AI-growth save progression (`acvd-game::ai` is enemy/test-AC combat AI with AIAC chips), so all 6 stay deferred. Batch 16 closed `AtkPathCostCalcParam` (4) as live ATK AI path cost: `0x8239f548` returns `AiCommonParamSt.PathCostCalcParamID` (+0x8a), `0x823f9be0` fetches the type-0x58 row through `0x82330c68` and `0x823f7f70` copies it to path +0x54; terminal `0x823f22e8` applies `sqrt(dx^2+dz^2)*VerticalCostRate + OnWaterCostScale*abs(dir.y)*dy`, then `SkyCost` (class 2) or `GroundCost` (class 1). Wired as `acvd-game::ai::AtkPathCost` (AiCommon id chain + nav waypoint cost pruning) with 2 tests. Batch 17 closed `BulletGlueSt` (4): `0x828e7f38` starts the 0x20-byte glue controller (vtable `0x820a35e0`, row at +0x8) and `0x828e8848` dispatches states 0 attached `0x828e8038`, 1 search/fire `0x828e8758`, 2 wait-payload `0x828e8430`, 3 flight `0x828e8218`, 4 teardown `0x828e82e8`. `GluedProximityFuseRange` +0x30 is armed by `0x828ef760` (`range`, `range * 0.5` at `0x8202081c`) into physics sphere `0x82b8dd58`; `SearchVolAng` +0x34 is scaled by `0x8371c0e8` (deg2rad) and `SearchVolDist` +0x38 is copied to the volume query in `0x828e8488`; `ShootInterval` +0x45 is scaled by `0x82004408` (1/60) in `0x828de278` and `0` writes `-1.0` (`0x82000fc8`) for a single salvo, while `OnceShootCount` +0x44 children of `ShootBulletID` +0x40 launch at `ShootSpeed` +0x46 (`0x828de0c8`). Wired as `acvd-sim::weapons::GlueSpec`/`Glue` (flight, attach, fuse, cone search, salvo timer) and `acvd-game::weapons::GlueProjectile` + `step_glue` (enemy glue spawn, terrain/AC attach, payload/salvo children); the stale `BulletGlue_ctor` symbol at `0x829c33b8` was corrected to `BulletActorTransform_copy`. 5 sim + 1 game tests. `weapons/bullets` 24 -> 20 unwired (212 wired, 28 deferred, 6 dead); next `--next` is `BulletBladeSt` (3). Batch 18 
closed `BulletBladeSt` (3): `DamageHitCount_Map` +0x22 is live — behavior-5 impact dispatch `0x8298fd00` reads it next 
to chara +0x20 into hit-shape ctor `0x8298fea0` (+0x34/+0x35), and `0x829a8a28` rejects a map victim once its 
per-swing count reaches the limit. Wired as `BladeSpec`/`BladeLaunch::max_map_hits` + `BladeAction::try_hit_prop` 
(distinct map-object gate) and `acvd-game::step_melee` props (Entity tracking, per-swing map cap, decay from the 
second prop); 2 sim + 1 game tests. `DecayDiffsibility` +0x18 / `DecayPenetrability` +0x1c are `dead`: the blade 
damage terminal `0x828a9a08` -> `0x828742d8` -> `0x82874190` -> `0x827d0858` reads only the hit-record type byte and 
+4 power/+8 recoil (no +0xc/+0x10 read), and the `0x828a3138` 0x34-byte wrapper copy is the weapon-sub damage record 
built by `0x8247eea8` -> `0x829c1220`, not the bulletblade spread/penetration columns. Batch 19 closed 
`BulletLaunchEnemySt` (3 name columns): `param/enemy/bullet/bulletlaunchenemy.bin` rows are the 
`ENEMY_GENERATE_PARAM.ene_bullet_id` targets (6000..6200 plus sentry 8000+); the Gene spawn path `0x8295bce8` reads 
BehaviorName +0x20 / ModelName +0x30 / LogicName +0x40, formats the entity name `%s_Gene` (`0x820b615c`) from 
ModelName, and passes all three through `0x829952e8` -> `0x829947f0` -> `0x8294ec30`, which stores name +0x44, 
behavior +0x150, model +0x290 and logic +0x3c0 in the spawn record (the normal generator `0x82994018` builds the same 
request; `0x8294eae8` -> `0x82992428` executes it). Wired as `acvd-sim::weapons::LaunchEnemySpec`/`LaunchEnemySpawn` 
(`spawn_name` = `<model>_Gene`, `model_asset`/`anim_binder` matching the `model_ene:\%s\%s` builder `0x82b4dc80`, 
`logic_script` = `script/enemy/<logic>.lc`, empty logic = default) + `launch_enemy_spec_from_bullet`; every 
BehaviorName is validated against `EnemyCommonSt.behavior_name`. 3 sim tests. Batch 20 closed `ArmAimCollate` (2): `param/armaimcollate.bin` rows are keyed by `LegsMotionID` +0x00, `WeaponSize` +0x01 and `CoreMotionID` +0x22; `0x823313b0` scans the ParamFile id 0x0e rows and returns `AimDataID` (+0x20, `lhz` at `0x8233146c`, -1 at `0x82331460`), then `0x82331708` fetches the `param/armweaponaiminfo.bin` row (ParamFile id 0x0d) for the pose. `WeaponSize` is the category-10 record byte +0x115 (1 handguns/blades/pulse guns, 2 rifles/snipers, 3 cannons and the 9xxx weapon-arm built-ins); `CoreMotionID` groups the rows `[ATK]`/`[DEF]`/`[SNP]` and is keyed from the gun's sniper/ready-position state. Wired as `acvd-sim::weapons::arm_aim_data_id`/`arm_aim_stance` + `Gun.weapon_size`/`aim_data_id`, resolved per design in both `Armament::from_design`s and carried on `ArmAim` (`SHOT aim` prints aim_data/ctrl). 3 sim + 1 game tests. `weapons/bullets` is now 12 unwired (218 wired, 28 deferred, 8 dead); next `--next` is `BulletDecoySt` (2). Batch 21 (final combat sweep) closed the last 12 `weapons/bullets` and 4 `sfx/tae` fields. `BulletRigidSt`/`BulletEnergySt` `DecayDiffsibility`/`DecayPenetrability` (+0x18/+0x1c) are `dead`: the rigid/energy flight methods `0x828dd528`/`0x828dd708` read only movement columns (+0x20/+0x24/+0x2c/+0x34 and +0x20), never +0x18/+0x1c, and the damage record is the `BulletArise` spawn copy at `0x8298c868` whose terminal `0x827d0858` reads only type/+4 power/+8 recoil. `WeaponsfxParamSt.charge_sfx_id`/`charged_sfx_id` (+0x0c/+0x0e) are wired as charge-hold/full-charge muzzle FFX (`Fx.charge_sfx_id`/`charged_sfx_id`, row 51410 charge 1705, enemy row 5140 charged 4222) spawned on `TriggerAction::StartCharge`/`tick_charged_cue` and OW `ChargeComplete`. Decoy (`0x8298f7b0` case 8 -> `0x828df440`, `0x828df3b0` stores row+0x20, `0x828df498` reads Induction/EffectiveRange, missile selector `0x828ec770`/`0x828ed398`), ECM (`0x8298f7b0` case 7 -> `0x828e0d88`; `0x828e0dc8` scales Thickness +0x20 by `0.3 + 0.7*dist/range` into `0x82984018` -> `0x82983a20`), and Kojima contamination (behavior-0 rows 40001/40011/40021/40100, AI `Queue_ShootKojima`) are `deferred`: the rewrite has no decoy entity/attraction, ECM jam status, or Kojima/PA contamination status. The 4 `DrawSelfillumeParamSt` fields are `deferred`: DrawGeneralParamList index 0 `selfillumeparam` is copied by `0x82b72710`/`0x82b72838` (row +0/+4/+8/+0xc) into draw-manager +0x30..+0x3c, row 100 is `OW時` (3.0/1.6/1.0 coef 4.0), and the rewrite has no AC self-illumination pass (only paint emission). `weapons/bullets` is now 0 unwired (222 wired, 36 deferred, 12 dead) and `sfx/tae` is 0 unwired (54 wired, 53 deferred, 20 dead); the six core buckets (`weapons/bullets`, `arms/legs/core`, `fcs/lock`, `gen/booster`, `damage/defense`, `sfx/tae`) all report 0. The coverage tool now parses pretty-printed multi-line `Row { ... }` blocks; that exposed 3 formerly padded fields (`ArmweaponAiminfo.release_joint_ctrl_name`/`release_anim_interpolation`, `CustomGaragePartsSt.group_id`), all deferred as unbuilt arm-release-animation/garage-decoration channels. Verified by `cargo test --workspace`, `tools/check-headless.ps1`, `acvd-sheets preflight`, `acvd-index audit` (0 mismatches/0 PS3), `py -m unittest tools\test_param_coverage.py` 15/15, and `py tools/param_coverage.py`; `sync_symbols.py --apply` was attempted but the Ghidra bridge reported `Symbol not found` for the whole ledger, so `sheets/symbols.csv` remains the source of truth.

Rough priority order; reorder freely.

- **Multiplayer netcode follow-ups (drop-in presentation, match orchestration)**: Phases 0-4 of `.kilo/plans/1795715079540-multiplayer-netcode-architecture.md` are done (see Done "Multiplayer netcode Phase 4 â€” headless 64-bot soak and budgets"); the dedicated server now has a deterministic 64-bot driver, JSON soak metrics, and passing cluster/all-near/churn budgets. Remaining is optional presentation/match-flow work: consume `net::combat::RespawnDropIn` for the helicopter drop-in spline, and matchmaking/orchestration outside the plan. Phase 4 gates: `acvd-server/src/bots.rs` + `tests/soak.rs`, `cargo test -p acvd-server --release -- --ignored soak --test-threads=1` 3/3, all workspace tests green, `tools/check-headless.ps1` PASS, `acvd-index audit` 1798 cited / 0 mismatches / 0 PS3.


**Goal: a playable AC test demo** (garage AC TEST: map m4000 + `m4000_actest.msb`, see Done
"AC test scene"). Gameplay should match the 360 build; menus may stay partial. Tasks toward it,
in order:

- **Sun / lens-flare look**: sprite maths matches the 360 (see Done "360 lens-flare parity"), and
  the sun is flare-only. The sprites draw as camera-facing additive HDR quads at `FLARE_DIST`
  0.5 m in the 3D transparent phase, so `Bloom`, the god-ray source pass and `m_ToneMapFilter` see
  them like the 360's sprite batch (`0x82b95c28`) instead of a post-tonemap UI overlay. The sprite
  RGB is **not** premultiplied by the per-slot alpha (`0x82b96490` packs colour and fade
  separately); that alpha only gates the draw, and `tint.a` carries the fade: the smoothed sun
  visibility for glares/ghosts/dust, the envelope for point flares/beams. Premultiplying was what
  made the sun look dim/washed (`sun_offset_hdr.png`, core 208); the solid sprite look is
  `sun_offset_fade.png` = `sun_offset_noalpha.png`, core 255 and 204 luma at 0.10H (2560x1440,
  `--cam 424.65,77.84,649.50 --look 424.65,700,1200 --no-hud`). The saved 360 crop
  (`private/shots/ref_sun_360.png`, "6007 ARENA ATK-6") is a different env with a hazy, bright sky
  (core 226 over ~114 luma), so absolute values are not comparable; sun pitch is the msb's 43 deg,
  so placement follows the 360. Still missing: a 360 m4000 capture of the sun (the 9 yaw sweep
  shots are dusk sky with no sun) and a runtime check that the sky dome's painted glow matches the
  msb sun angle.

- **Map look**: lighting / fog / sky / tone map / per-draw light-set ids, area bounds (POINT kinds 100-102), destructible map props (`_b.flv` / `_b_h.hmd`), and water return (`POINT` kind 50 + `env::Scene.water_height`, active only when the map has kind-50 points) are in (see below). The `o0006` `signboardGrow` screens' `movie` texture is a runtime render target, not an asset (see below).
  - Done: `acvd-formats::env` reads `ch_env/*_env.msb` (MSB chain at version 0x00989A6C,
    EVENT_PARAM_ST only); `sheets/map_env.csv` has every field, the shader constants built from
    it (0x82c2bc48 lights, 0x82c2b4d8 fog, 0x82bd2268 gamma) and the Flver_ColDif pixel-shader
    maths, checked against the uploads probed in `private/xenia/envlook_mission2.jsonl`.
    `acvd-game` `env.rs` + `env_lit.wgsl` light map pieces with it; `env_sky.wgsl` draws the
    `o9705` Map_Sky dome (texture from `model/obj/o9705/o9705.tpf.dcx`) on the far plane, which
    is what makes the mountains past its ~825 m radius visible. The AC's two Bevy lights and
    ambient take set 0; clear colour from the type-101 record; camera tonemapping off.
  - Done (sky look): there is no skybox cubemap; every map's sky is one of six hemisphere
    domes `o9700`-`o9705` (radius ~822 m, horizon to zenith, MSB part at the origin, scale 1).
    The 360 sky pass (`0x827f3d38`) draws it at (camera x, part y, camera z) scaled by the
    type-101 scene sub-block `+0x1c` (debug name å¤©çƒã‚¹ã‚±ãƒ¼ãƒ«, `0x827ffa80` -> runtime +0x28;
    100 everywhere but m3710 = 5), with the projection's depth row zeroed and viewport MinZ = 1
    (`0x827d1d90`) so it sits on the far plane. Probes: `private/xenia/sky_obj.txt` (object
    matrix diag(100) at the camera X/Z), `sky_view.txt` (the zero-depth projection),
    `sky_wvp.txt` / `sky_world.txt` (camera / view block). `env.rs::follow_sky` does the same;
    the m4000 start view now matches `ac_test_start.png`. The "light-blue band" was the dome
    seen from 720 m off-centre; the texture itself is right. The camera X/Z overwrite is
    `MODEL_PARAM_ST` `+0x14` sub-record `+1` bit 7 (`0x80`, set on `o9705`) copied into
    draw_info `+6` bit `0x8000` by `0x829a5e60` and applied by `0x829911f0` / `0x8299f5e4`
    (world-matrix X/Z = camera X/Z at draw_ctx `+0x510` / `+0x518`, part Y kept). Sub-record
    `+2` is the sky-pass flag (set on water `m9100`/`m9101`, bit `0x2000` of the same word).
  - Done (tone map + light-set id): type-101 sub-block 2 (`0x827ffa80` -> `0x827fc428` ->
    `0x82800450`) feeds `m_ToneMapFilter` (`0x83a8b1e0+0x54b0`, execute `0x82c18628`):
    `+0` mode (0 Exp / 1 Divide / 2 Reinhard / 3 Filmic / 4 RGBM), `+4` lum, `+8` mul,
    `+0xc` key, `+0x10` white. FLVER output is `col * c31` with `c31.rgb = 0.5`; Divide
    (`ToneMap_DivideToneMapPS`) is `mul * x / (1 + x)` with `x = src * (1 / (lum * key))`.
    m4000: mode 1, 0.5, 1.1, 0.6, 10 (`c32 = 3.333`, `c33 = 1.1`). `env_lit.wgsl` /
    `env_sky.wgsl` apply that; bloom (`+0x1a`) is not drawn. Per-draw light-set id is
    `MODEL_PARAM_ST` `+0x14` sub-record `+0` `i8` (`0x829a5e8c`), overridden by
    `PARTS_PARAM_ST` `+0x4c` sub-record `+0` `i8` when `>= 0` (`0x829a60a8`, `-1` inherits);
    `0x829a5d00` writes it into draw_info `+0x10..+0x1c`. m4000_map.msb: `m0000..m1010` and
    `m9050..m9051` = 1, `m9000..m9018` = 2, `m9100..m9101` = 3, `o9705` = 0. Replaces the
    `env.rs::model_slot` name-range heuristic.
  - Done (bloom, `Map_Diffuse_Multi`, & `Water.spx`):
    - **Bloom (`type-101` sub-block 2 `+0x19..+0x3c`, `0x827fc428` -> `0x82800450` -> `0x82c18580`)**:
      `acvd-formats::env::Bloom` parses `+0x19` iters (`3`), `+0x1a` `bloom_enable` (`1`, checked
      at `0x82c1858c`), `+0x1c` threshold (`0.9`, `0x82c17a48`), `+0x20` offset (`0.8`,
      `0x82c17aac` -> `1/offset`), `+0x24/+0x28` separable Gaussian blur scales (`1.0`/`1.0`,
      `0x82c183d0`/`0x82c184c8`), and `+0x2c..+0x38` tint/scale (`[1.0; 4]`). `acvd-game::env`
      attaches `Hdr` + additive Bevy `Bloom` (threshold `0.9`, softness `0.4`, intensity `0.22`)
      alongside `Tonemapping::None` so `_Glow` vents, booster jets, and emissive projectiles bloom
      without double-tonemapping `env_lit.wgsl` / `env_sky.wgsl` / `env_water.wgsl`.
    - **`Map_Diffuse_Multi` (`Flver_ColDifMul.fpo` / `Flver_ColDifBumpMul.fpo`)**:
      Fixed `flver::MemberKind::Color` decoding for big-endian Xbox 360 `D3DDECLTYPE_D3DCOLOR`
      (`[A, R, G, B]` -> `[R, G, B, A]`, verified on `m9000.flv` where byte 0 is the blend alpha);
      `acvd-render::LoadedMesh` now exposes `diffuse2`, `bump2`, `ATTRIBUTE_UV_1`, and
      `ATTRIBUTE_COLOR`. `acvd-game::map` passes `MapMeshMeta` to `env::relight`, and
      `env_lit.wgsl` samples `diffuse1` at `UV0` and `diffuse2` at `UV1` directly (so vertex alpha
      never zeroes `tex1.a`, and `env_sky.wgsl` samples `sky_tex` directly too), blending
      `mix(t1, t2, 1 - vcol.a) * vcol.rgb` before squaring â€” `m4000` mountains (`m9000..m9017`)
      now blend naturally into rocky grey-brown/green slopes instead of flat orange-brown.
    - **`Water.spx` (`Normal/Flver_Water.vpo` / `.fpo`, `material/m4000_mtd.bnd` `Water.mtd`)**:
      `acvd-game::env` detects `Water` / `WaterRiver` / `WaterWave` MTDs (`m9100`/`m9101`, light
      set 3), moves them to `WATER_RENDER_LAYER`, spawns a half-res mirrored `WaterReflectionCamera`
      (`y_refl = 2 * water_y - y_cam` with oblique clip plane at `y = water_y - 0.15` via
      `PerspectiveProjection::near_clip_plane`), and renders `WaterMaterial` (`env_water.wgsl`):
      3 world-XZ scrolled `water_n` normal layers (`g_TileScale` `0.0019 / 0.00268 / 0.0462`,
      `g_TexScroll`, `g_BumpMapSmoose = 2.0`), planar reflection sampled at mirrored screen UV
      distorted by `n.xz * g_ReflectBand (0.2)` and tinted by `g_FresnelColor (0.4784314)` (fixing
      the old flat light-gray look caused by `ID03`'s white `(1,1,1)` hemisphere ambient), Fresnel
      blend (`g_FresnelPow = 70`, `g_FresnelBias = 0.5`, `g_FresnelScale = 0.9`) over squared
      `g_WaterColor (0.15, 0.10, 0.05)`, directional specular lobes from `colors_b` (`c11`/`c12`,
      `g_SpecularPower = 10`), distance/height fog, and tonemap.
  - Done (360 tone-map sRGB parity, directional shadows, & map decal/alpha MTDs):
    - **`m_ToneMapFilter` display sRGB decode (`zoom_blur.wgsl`, `0x82c18628`, verified against
      Xenia `private/xenia/shots/ac_test_start.png` & `private/xenia/m4000_lit.jsonl`)**: the 360
      `ToneMap_{Exp,Divide,Reinhard}ToneMapPS` shaders write display-referred sRGB directly to an
      8-bit framebuffer without hardware sRGB encoding, whereas Bevy's `ZoomBlur` post-process
      writes to a linear HDR texture before the sRGB swapchain encodes it (`c^(1/2.2)`). Decoding
      the tonemap output via `srgb_decode` eliminates the double-gamma fullbright washout across
      `m4000` and the garage.
    - **Directional shadows on map pieces (`env_lit.wgsl`)**: `env_lit.wgsl` now samples Bevy's
      primary shadow-casting `DirectionalLight` cascade map (`shadows::fetch_directional_shadow`)
      with a `0.30` skylight floor (`mix(0.30, 1.0, dir_shadow)`), matching the shadowed bridge
      deck and AC ground shadow in `ac_test_start.png`.
    - **Crater decals & alpha/additive/glow map MTDs (`map.rs` `mtd_alpha_mode`, `env.rs::relight`)**:
      `m4000_map.msb` uses `Map_Diffuse_Alpha` (33 meshes, `m0200_decal02`/`m0200_decal03` ground
      craters), `Map_Speculer_Alpha` (11 meshes, `m0100_decal04`/`m0100_decal05`),
      `Map_Diffuse_alpha` (3), `Map_Diffuse_AlphaMask` (1, `net`), `Map_Diffuse_Add` (41,
      `m0100_03`), `Map_Diffuse _Grow` (2), and `Map_NoLight` (2). `map.rs` now keys its material
      cache by alpha kind and sets `AlphaMode::{Blend, Mask(0.5), Add}` + `cull_mode: None`, and
      `env::relight` routes `_Add`/`NoLight` to unlit `SkyMaterial`, `_Grow`/`_Glow` to
      `emissive_boost = 32.0` with `cull_mode: None`, and marks `Blend`/`Add` decals
      `NotShadowCaster` (removing the opaque black quad background on crater decals). The two
      soft white diagonal dashes beside the first bridge in `ac_test_start.png` were initially
      read as world light beams, but they are **HUD gauge end-caps** (bit-identical at
      (460,365)/(530,365) and (189,364)/(273,364) in `ac_test_start`/`_move`/`_arena`, each pair
      joined by a dotted horizontal bar), so the pixel-derived `lens_flare::M4000_BEAMS` billboards
      and the `beam.m4000.*` sheet rows were **deleted** â€” nothing world-space sat on those pixels.
      Nearby `o2135` street-lamp
      heads (`Map_Diffuse _Grow` / `Simple_Grow` LODs) and `m0510` traffic strips share the
      `_Grow` emission path.
      `Flver_ColDifEmi.fpo` squares the emission texture; the display-referred boost is calibrated
      against the 360 shot because the lamp MTD keeps `g_EmissionCoef 0.3`, `signboardGrow.mtd`
      keeps `1.0`, and Bevy's bloom weights a bright pixel by screen area.
    - **Map beams / light shafts â€” no authored data (done, 2026-11-25)**: `m4000` has **no beam
      geometry and no light record**. Every `POINT_PARAM_ST` in `m4000.msb` / `_map.msb` /
      `_actest.msb` / `_aitest.msb` / `_env.msb` is kinds `50/100/101/102/200/850/1000/3000` â€” no
      `1300` and no `1310` spot lights; MODEL kinds are `0`/`1` (geometry), `2` (enemies, light
      set 20), `4` (AC); the only EVENT is the kind-101 tone-map block. All 1437 placed meshes
      (`private/tmp/m4000_all.txt`) carry only ground-glow `Map_Diffuse_Add` (`m0100_03`) and
      `m100_signboard_01` screens. Disc-wide `envlights --scan` finds point lights only in
      `m3430`/`m3750` (10 each) and **no spot lights in any map**; `--shafts-scan` finds nolight
      cards only in `m3230`/`m3231` (`o9331`) and `m3750` (`o4024`). The VMX128 trace of the
      spot-light path (`py tools\x360dis\x360dis.py --func 0x82be7d08 --refs`, which decodes
      Ghidra's "bad instruction data"): it reads a POINT `shape 3` record, stores pos at object
      `+0x20` and dir/FOV at `+0x30` in a 0x1c0-byte entity (ctor `0x82c03640`, vtable
      `0x820f59a8`); the vtable methods (`0x82c03930`, `0x82c039a0`, `0x82c031b8`, `0x82c03278`,
      `0x8269bcb0`) are light lifecycle only, **no beam draw**. `AppFxLensFlareDrawEntity`
      (`0x820ff920`, class meta `0x83ade720`, vtable `0x820ff994`, registrar `0x82c7b2b0`) is a
      reflection registration. Conclusion: m4000 and every map have **0 beams**; the last two
      in-tree fake billboards were removed. **Never re-derive placements from screenshots** (HUD
      end-caps at (460,365)/(530,365)/(189,364)/(273,364) in the three `ac_test_*` frames prove
      the trap; one view cannot recover depth).
    - **Map-object TAE FFX (done, 2026-11-25)**: map objects ship
      `tae/obj/<oXXXX>/own000100.tae` (176 files); 141 of them carry `KIND_FFX` (0) events that
      spawn an FFX id on a FLVER dummy (`dummy.color[1]` is the TAE dummy id, as on AC parts).
      `map::object_effects` now reads each placed `KIND_OBJECT` part's TAE, keeps the frame-0 FFX
      events, resolves the dummy through `Flver::bone_transforms`, and `map::spawn` attaches a
      persistent `sfx::Sfx` at the mirrored dummy socket. `m4000` logs **12 object FFX** â€” its six
      `o0006` signboards each fire `ffx 197` (texture 226, 3 m warm-white `(1.0,0.78,0.70)` additive
      billboard, node life -1/60 s = infinite, action 59) on dummies `200`/`201`, the two lamp arms
      at Â±19.67, 18.47, -7.15 m. Test
      `o0006_sign_tae_spawns_ffx_197_on_its_two_lamp_dummies`; dump any TAE with
      `cargo run --release -p acvd-formats --example taedump -- tae/obj/o0006/own000100.tae`
      (all 176 in `private/tmp/obj_tae_dump.txt`). Other object models' glows ride the same path.
    - **Dynamic aircraft TAE FFX (done, 2026-11-26)**: an aircraft placement plays the `.tae`
      animation whose id equals its ANI clip id alongside the clip (the behavior timeline only
      selects the clip via kind 104). `map::step_aircraft` crosses that timeline with the clip
      frame and spawns each `KIND_FFX` event as `sfx::Sfx` on the model's `Rig::effects` socket
      (`dummy.color[1]`), parented to the dummy bone so body/rotor sockets follow the pose.
      `o9330` clip 210 fires 5709/5710/7510 on dummies 150-154/162/170-173 and clip 1000 fires
      4083 on 160-166; `o9340` clips 210/211/220 fire 4806/5105/5202/4085 (dummies 201/211-213/
      244-246). `o9341`/`o9344` TAE files carry **no** `KIND_FFX` events, so the flying-wing
      variants have no authored FX. Verified live on m3330 (`9 animated aircraft, 2 with TAE FFX`;
      shot `private/shots/bomber_fx_m3330b.png`); test
      `map::tests::bomber_tae_effects_name_model_dummies` pins ids, sockets and crossing frame.
    - **Flying-wing engine plumes (e6010 source; map bombers stay no-FFX, 2026-11-27)**: the map
      bombers `o9341`/`o9344` carry no `KIND_FFX`, so their own TAE authors no plume. The
      blue-white multi-engine plume is authored on the online flying-wing bomber `e6010`
      (`model/ene/e6010/e6010_m.bnd.dcx`): `tae/enemy/e6010/own000100.tae` anim `0x64` (the
      flight clip `100`, `a00_100.ani` 2600 frames) fires FFX `5320` on dummies
      200/201/204/205, `5321` on 202/203/206/207 and boost `5322` on 200/201/204/205; the
      eight dummies are the engine sockets (`FLVER.color[1]`) and the FFX uses the `s1011`
      model + `s1037`/`s1038` textures in `sfx/acv_commoneffects.ffxbnd`. `engine_trail`
      loads that timeline, rejects a model without FFX, and `step_plumes` spawns each crossed
      event on the dummy joint. `--test e6010` spawns a **test-only showcase** (no VD MSB
      places `e6010`; it is not map traffic) and verified all eight f5320/f5321 effects on
      the engine points (`private/shots/e6010_burst.png`); tests
      `engine_trail::tests::e6010_tae_authors_the_eight_engine_plumes` and
      `e6010_model_has_the_eight_engine_effect_points`; map test
      `o9341_map_bomber_has_no_authored_ffx` pins the map variants' empty TAE. The earlier
      FFX-1188 claim came from misreading vtable `0x82098D10` as a map-object class: it is
      the AC actor/model vtable (constructor `0x82893890` is called only from AC spawn
      `0x82894fc0`), and `0x828932A0` is the AC booster behavior, so 1188
      (`enemy_main_booster`) is the enemy AC booster. The e6010 TAE re-fires 5320/5321 at
      frames 600/1219/1932 and the FFX emitter is infinite, so repeated fires stack identical
      overlays (overdraw only). The PC-only attempt to attach these effects to `o9341`/`o9344` was
      rejected after the flat-background visual check and removed on 2026-11-27: `map.rs` now
      spawns no bomber plume and `--test o9341` is a mesh-only showcase. The `e6010` showcase
      remains the only authored use. Visual parity still needs the user's check against a 360
      reference.
    - **Per-model map texture pack (`map.rs` `texture_pack` / `Textures::load_tex`)**: object
      models (`KIND_OBJECT`, e.g. the road fence `o2076`) resolved every texture name through the
      disc-wide `best_texture_ref`, so `net`/`barbed_wire`/`o2036` came from unrelated packs
      (`net` exists nowhere in `m4000_htdcx.bnd`; the global pick was `m3200_htdcx.bnd`'s dense
      256x256 bright lattice, RGB 69-142) and the fence drew as thick white mesh/posts.
      `model/obj/o2076/o2076.tpf.dcx` holds its own thin 128x128 `net` (index 1, RGB 8-60) beside
      `barbed_wire` (0) and `o2036` (2); `map.rs` now opens `model/obj/{model}/{model}.tpf.dcx`
      first for object parts (map pieces keep the `{name}.tpf.dcx` members of `{map}_htdcx.bnd`)
      and keys the image/material caches by pack so same-named textures in different packs never
      collide. Global name lookup stays as the fallback for shared textures with no per-model
      entry. Verified with `private/shots/fence_fixed_b.png`; test
      `map::tests::object_textures_resolve_from_their_own_pack`.
      Broken `_b.flv` gibs (`debris.rs`) built their materials with the same bare-name
      `acvd_render::material`, so `e0010_01` / `o2070_01` / crate names resolved to an unrelated
      brighter pack and the chunks drew white/checkered. `acvd_render::material_in_pack` now tries
      the `model/obj|ene/{m}/{m}.tpf.dcx` derived from the `_m.bnd.dcx` asset first (name-only
      lookup as fallback), and gib materials reuse `map::mtd_alpha_mode` so
      `Map_Diffuse_Alpha`/`AlphaMask` scrap no longer renders as solid quads
      (`debris::tests::gib_textures_resolve_inside_the_model_pack`).
      Remaining gib look: chunks still use the generic `StandardMaterial` (diffuse + bump only)
      and sit outside any `MapPart`, so `env::relight` does not apply the map's fog/light set to
      them.
    - **`o0006` `signboardGrow` `movie` texture is a runtime render target, not a missing asset**:
      the FLVER material (`model/obj/o0006/o0006.flv` mat 4, `signboardGrow.mtd` ->
      `Phong_ColDifEmi.spx`) names texture path `movie` for both `g_DiffuseTexture` and
      `g_EmissionTexture`; `o0006.tpf.dcx` holds 7 textures and the disc-wide index (34,521 texture
      refs) has no `movie`, so it cannot be loaded. The 360 fills a scene named-target map
      (`FUN_82646580` `0x82646580` builds it at `this+0xa2010`; insert `FUN_82bd2c40`
      `0x82bd2c40`, lookup `FUN_82bd2b00` `0x82bd2b00`) with runtime surfaces: `g_Color` /
      `g_Decal` from the render-target table (`FUN_82bc0ec8` ids 1/6) and `movie` from the FMV
      player (`FUN_824a8890` `0x824a8890`, global fallback `0x83a91474`; the env class vtable
      `0x8208ce30` slot `0x28` = `FUN_82801168` sets/erases the same `movie` key). In AC TEST no
      FMV plays, so the sampler is unbound and the white `g_EmissionColor` (coef `1.0`) gives the
      white glowing screens the 360 shot shows; `map.rs` recognises `movie`/`g_Color`/`g_Decal`
      as runtime names so they are not reported as missing, and `env::relight` keeps the white
      fallback. Real screen content would need the `movie/jp/*.wmv` VC-1 decode (see Movies).
  - Open, in order: (1) sky leftovers: which pixel shader the sky pass binds (NoLightNoFog vs
    Flver_Sky.fpo with fog; the colour already matches the 360 shot). (2) c0 / c16 / c19 / c136
    values (taken as 1, no SSAO).
- **AC vs world collision leftovers** (walls are in, see Done "AC wall collision"):
  - The upper sphere is built with radius = height = tuning `+0x230` (`0x82863b60`) but runs at
    radius 5.5 / height 6.0; what shrinks the radius is not found. A third sphere (`+0x10`,
    same `+0x230`, skipped when `0x8287fd60(+0x4c)`) and a static radius-6 sphere at 3 m
    (`0x82b8da24` via AC-class slot `0x828aa320`) are not modelled; neither moved the AC in
    the parapet run.
  - The lower sphere's XZ offset follows the mean of up to four leg contacts (virtual `+0x174`
    on `+0x48`) x `+0x3c` (tuning `+0x380` when `0x82479820` is true, else 1.0); runtime keeps
    it at the feet. Which legs take `+0x380` is open.
  - The 360's real resolve (sweep + slide inside `0x82ceec98` / `HitCheckerSphereGeometry`
    `0x82cf4428`) is not decoded; the runtime pushes the deepest contact out horizontally, 3
    passes a tick, skipping triangles with |normal.y| >= cos(55 degrees). Since the body spheres
    are floor-tangent, `push_out` also skips static contacts at or below `feet + STEP_UP` (1.0 m,
    not game data) and the grounded ray probes `travel x tan(55)` above the feet, so kerbs are
    stepped over and 45-55 degree ramps are climbed; steeper than 55 degrees still acts as a wall
    (see Done "AC wall collision"). Airborne movement uses the same upward probe and lands on
    ground that rises through the feet, so a glide boost or a plain airborne boost into an incline
    lands instead of clipping; the 360's own step-up/step-down height and its exact
    walkable-slope limit are still unknown (45 degrees is only its wall-jump floor/wall split).
  - Walk speed: the 360 AC TEST AC walks at 0.12 m per tick at entity `+0x130`
    (`private/xenia/wall_walk3.jsonl`), the runtime's default design 5001 at 0.249; check
    whether that is the design (AC TEST may use another AC) or a 2x step.
  - Slopes too steep to stand on (the runtime treats >55 degrees as a wall rather than sliding
    down; unverified against the 360), AC vs objects that move, AC vs AC (wall kick /
    `ackickrhit` filter is now in, see Done "Wall Kick / Wall Jump").
- **AC test targets**: spawning, rendering, hit shapes, AP/defense damage, destruction (`_b.flv` skinned gib physics via `debris.rs` using `PARAM_DESTROYPARAM_BIN` / `PARAM_DESTROYFALL_PARAM` for both enemy corpses and destructible map props), AC TEST enemy & test-AC AI (`script/enemy/*_actest.lc`, `script/arena/actest_*.lc`), and player AC damage/stagger/respawn are in (see Done "AC TEST Enemy AI & Player Damage / AP"); still open: enemy skeletal animations, navmesh pathfinding (`HNAV`/`HTR`), and vs-UNAC (`actest7`).
- **Boost gauge** (Lock-on / FCS, Generator EN drain & recharge, and Damage model are now in, see Done).

- **Animation**: part `*_a` clips beyond the hand weapons, arms and boosters; overed-weapon sets
  (TAE reader, Core Control, and upper/lower body layering are now in, see Done).
  - Blend units open (see Done): find the 360 reader of a hokan row's `GeneralFrame`
    (`acvd-index q field` on the `ACANIM_HOKANPARAM_ST` offsets; `AcMotion_loadCollate`
    `0x8249e840` stores `HokanParamID`), then one Xenia probe on it while walking (row 2 = 60).
    Recipe in `sheets/anim_blend.csv` row `blend`.
- **Camera leftovers**: impact / foot-step / rumble camera shake (`0x82bfab38` / `0x8285cf88` /
  `0x8285cfb0` / `0x82bf8f00` wired on landing, TAE kind 103 footsteps, incoming hits/stagger,
  heavy ready-weapon & OW fire, and Boost Charge Kick contact), ready-position zoom camera
  (`accameraaction` row `40` `ç‹™æ’ƒæ§‹ãˆ` -> row `49` `ç‹™æ’ƒæ§‹ãˆå®Œäº†å¾Œ` via `0x8285db68` / `0x8285d548`,
  `EyeDistance 6 m`, `FovMaxAngle` overridden by `cat-10 +0x168` `snipe_fov` via `0x8285e418` ->
  `0x8287a100` -> `0x828516b0` <- `0x82856c60` <- `0x8247b550`, aim turn speed scaled by
  `cat-10 +0x16c` `snipe_turn_scale` via `0x8287b658` <- `0x82478e00`), and 30 Hz speed-blur
  step rate (`BLUR_RATE = 30.0`, `FollowCam::blur_step` matching `0x82bfb748` -> `0x82bfa9f0`;
  the probed `BlurRate == 2` row is row `19` `ãƒ‰ãƒªãƒ•ãƒˆ`) are now implemented in `control.rs` /
  `weapons.rs` / `damage.rs`. Follow-camera wall clip (`CamFx_stateFollow` `0x82bfb238` ->
  `0x82bfaef0`: camera ray `0x82c4d680` filter `8`, sphere probe `0x82bf9a28`, distance blend
  `0x82bfa740`) is `FollowCam::clip` (`RayFilter::Camera`, `Hit::blocks_camera`), using a 0.3 m
  margin and a 0.5 m minimum instead of the 360's 4 m minimum so a wall in the AC's back cannot
  clip. Remaining
  open points: `dash_inv` (msg `0x66` `0x8285cf48`),
  `side_moving` (msg `0x67` `0x8285cf68`), distance-attenuated rumble shakes (`0x82bf9de0`,
  `0x82bf9ee8` using `ACCAM_RAMBLE_PARAM_ST`), zoom-blur source width (taken as 1280) and filter
  fade at `+0x54` (taken as 1), which base-transform factor carries the waist offset, the writer
  of controller `+0x18`, and `FollowOffsetY` (`+0x18` of the offset row, 3.5 m).
- **Movement leftovers** (360 movement vtable `0x8208fea0`, builder `0x828212f8`, integrator
  `0x82822ea0`):
  - Non-boost air steering: struct index 0x14 (Lua param 50; not yet in `ac_ctrl_calc.csv`).
  - Glide: states 4/5 take the separate mover path `0x82822ea0` -> `0x8281e408` with the working
    block `+0x288` (9 words copied from object `+0x8c..0xac`), max `block+8` = object `+0x94` x
    scale `+0x270`, accel at `+0x2cc` (built by `0x8281deb8`: `rot(stick) x speed x 60 x scale`).
    Below max it is `v = normalize(v + a) * min(|v + a|, max)`; at/above max it is
    `normalize(v + a) * |v|`, so the glide **holds** its entry speed (no brake) and only steers.
    Probe `private/xenia/glide_move.jsonl`: 0.4630 m/tick = 100.0 km/h held through states 4 and 5.
    Done: the vertical update `0x82820168` skips the gravity loop
    (`0x8281f960`) in states 4/5 (`0x8281f3d0` at `0x828201b4`), so a glide holds its height
    and carries on over a drop. `GlideState` (vtable `0x820926c8`, ctor `0x8283ddc8`,
    activation `0x82844fd8`, update `0x82841b38`) runs the ground move (slot `+0x34` =
    `0x8281f540`, state 4) for `glide_ground_phase` = **0.5 s** (`fRam83713a94`) and then the
    air move (slot `+0x38` = `0x82823618` -> `0x8281f8c0`, state 5) until the glide ends
    (`sheets/ac_ctrl_calc.csv`). The activation ascends by a fixed amount: `0x8281dd28`
    clamps the rise at glide block (+0x288) word +0x0 = **5.0 m** (`glide_lift_height`, built
    from the param table `+0x468` x f30 by `0x82821af0`) above the activation height (block
    +0x2c = object `+0x2b4`, seeded by `0x8281f8c0`). Done: the rise is phase-split (state 4
    `glide_rise_ground_tick` = 0.074 m/tick, state 5 `glide_rise_tick` = 0.1007 m/tick) with the
    `0x8281dd28` proportional cap (`glide_rise_tau` = 0.05 s; predicted `y + delta*60*tau`, and
    when it would pass activation + 5.0 m the step becomes `(remaining/tau)/60` clamped to
    +/- glide max), so the last metres taper instead of snapping. The ascent spans both phases:
    Xenia probe `private/xenia/glide_cap.jsonl` stays in state 4 for 0.5 s (23.230 -> ~25.7 m)
    and state 5 finishes the climb to 28.230 m. The runtime switches phase at 0.5 s, marks the
    AC airborne then (the start clip hands over to the air entry while still rising), and caps
    the absolute lift at activation + 5.0 m; leaving a ledge after the ascent adds no further
    rise. On the ground: `glide_start` (acmotion row 217)
    then `glide` (row 218, 360-frame wheel, booster clip 1). In the air: one directional entry
    (rows 223-230, anims 63-70, 30 frames, sector `0x82825918` / builder `0x82883c80`) then
    `glide_air` (row 222 ç©ºä¸­æµ®éŠ, anim 62, 360-frame wheel, booster clip 3, builder
    `0x82883d30`). Camera action 26, cue b00000006 (taken as the start). Glide EN drain and
    depletion end are in (see Done "Generator Energy (EN) drain & recharge"). The start/keep
    heading gate is in: `0x8281ea30` (state 4) and `0x8281e898` (state 5, via `0x8281f8c0`)
    return 0 and end the glide when `cos(stick - velocity) < -sin(block +0x20)`; the block angle
    is a 10 deg allowance (Xenia probe `private/xenia/glide_gate.jsonl`: 0.17453292 rad at both
    entries), so the stick may sit up to 100 deg off the current velocity
    (`sheets/ac_ctrl_calc.csv` `glide_turn_cone`). Done: a neutral stick is a zero dot (always
    inside the cone), and the early keep gate no longer requires `moving`, so Glide Boost and
    glide-QB stay active when the stick is released and keep the body-forward heading/momentum
    (tests `glide_neutral_stick_keeps_glide`, `glide_quick_boost_neutral_stick`). The air entry
    also seeds the mover: horizontal
    acceleration from the thrust block `+0x2cc` (recomputed per tick here), while `+0x1e8` is
    copied from `+0x2dc`, the lift accumulator that `0x8281db00` advances and `0x8281dd28` stops
    at activation + 5.0 m (`glide_cap.jsonl` reads 0.00226 at the state-5 entry, then 0 at the
    ceiling); after the ascent the air glide holds a flat height. Done: the glide quick boost â€”
    a tapped Hi-Boost during a glide keeps the glide (the 360 glide top-level action vtable
    `0x82092318`, update `0x8283f240`, stays alive while `HighBoostState` replaces the movement
    substate; its `+0x1c` slot `0x8283f360` and `+0x24` slot `0x8283fcb8` start the glide
    sub-actions, and `FUN_82844c78` re-creates the `0x82092318` state). Holding Hi-Boost through
    `QbPhase::Phase2` remains the Boost Charge Kick (`0x8283fdb0`); the old immediate
    `qb_held` -> `start_kick` on the first glide tick was the bug that exited the glide on a tap.
    `Pilot::glide_qb` keeps `glide`/the phase timer/lift through the burst so the glide resumes;
    SHOT telemetry reports `glide_qb`. Done: the action-40 ribbon
    trails (f0000134, 3 starts from `0x828a8088`, dummies 153/155/156/213/218/223 in TAE anims
    63-70) render in `sfx.rs`. Done: state-4/state-5 rise split and neutral-stick keep (above).
    Left: damage rows 239-242 / 246-247 (not played).
  - **Glide Boost VFX 1:1** (action-40 ribbon `f0000134`, `acvd-game::sfx`): action 40 is the
    Tracer, traced (see Done "Glide Boost start ascent & ribbon trail"): registered at
    `0x83198538`, def reader `0x835b3e10`, per-segment update `0x83197e90` -> `0x835b48f0` ->
    strip emitter `0x83110dd0` / `0x83118b68`; width/colour/UV are evaluated per emitted sample
    and alpha fades over slot 15 (`def+0x1c`, 0.5 s). `Look::Ribbon` now does this
    (`ribbon_batch`, tests `glide_ribbon_reads_f0000134_action_40` and
    `ribbon_batch_fades_and_sizes_each_sample_by_its_age`). The 360 cross-section is two crossed
    tangents, not a camera-facing strip (`side_a = tangent x view`, `side_b = tangent x side_a`;
    `two_tangent_ribbon_emits_crossed_quads`). `private/shots/boost_p34_glide.png` captures the
    additive boost plumes and thin action-40 tracers; compare with
    `private/xenia/shots/glide_{1,2,3}s6.png` (different camera/HUD). The CLI still cannot stagger
    Ctrl after boost (`--hold v,w,ctrl` leaves `glide=0`), so a staged-input glide capture remains
    optional. `--sfx 134` preview is a dead end (spawns 20 m ahead, `total_active_sfx=0`). Done
    (Session 1): `BoostMode` 0/1/3/4/5 dispatch in `sfx.rs` (300/301/302/299; 131/120 at scale 1.0
    with group intensity; 119 @0.7; 137 @0.7; 766 @1.5 plus the `0x82891ce8` 303/304/305 QB
    selector), with `booster_mode_ids_match_360`, `wall_jump_uses_137`, `kick_uses_119`,
    `qb_flash_selector_matches_360`. Phases 3-4 done (2026-12-04): `MaterialKey` keeps HDR float
    colours (`hdr_color_cache_does_not_collide_at_one`), additive FX gain 4.25 crosses the 1.8
    bloom threshold only when layers stack (`additive_fx_layers_cross_bloom_threshold`); action 107
    is the `acvd-game::radial_blur` post-process (`Sfx_BlurType1.fpo`, `s1036` 64x64 DXT5 alpha
    mask, 8 taps) before bloom, with `radial_blur_action_107_emits_and_decays`; action 113 spins at
    the authored 104.72 rad/s (`action_113_axial_spin_uses_the_authored_rate`). Action 10 is
    deferred: `[0] Arg(5,0)` has no structural emitter resolver.
  - High Boost / Boost Charge leftovers (burst phases, charge curve, decay, re-fire, and EN drain done; see
    Done "High Boost and Boost Charge" and "Generator Energy (EN) drain & recharge"): the
    boost-off ground walk-brake gate (`0x8283fc10` -> `0x82845590` -> `0x8283f3d0`, which holds
    `+0x1c0 = 1` with `hispeed_brake_tick` until horizontal speed drops below the 80 km/h walk
    threshold instead of decaying by `over_max_decel_tick`).
  - Per-state current max (`0x82822af0`): switch on +0x1bc, x terrain/slope scale +0x334, x +0x324.
  - Dash / air-boost acceleration multiplier (field 406, also the default divisor at `0x5c4`).
  - Tick rate (Xenia probes `private/xenia/move_tick.txt`, `vertical.txt`, flying design 5010;
    evidence in `sheets/ac_ctrl_calc.csv`): the game steps once per 1/30 s frame, and each step
    equals two 1/60 s ticks: position (height at entity `+0x104`) moves 2 x velocity, the
    acceleration adds 0.073 = 2 x `walk_acc_tick`, gravity -0.050 = 2 x `gravity_tick`, and a
    full jump reaches `jump_rise_tick` (0.7148) in one frame. So the runtime's 60 Hz tick is
    right. The boost gravity multiplier (movement `+0x284`, 0.0217) applies only while boost
    mode is on and the AC falls; the runtime now does that (`control.rs` step). Open: whether
    hold time scales jump height smoothly (only a tap 0.159 and a full 0.714 seen); the fall
    cap (not reached); over-max decay and air drag per frame vs per tick; the boost/fall
    switch is decided per 1/30 s frame in the game, per tick here.
- **Assembly gaps**: shoulder attach flag 5 (VMX `0x8288a058`; the parallel-to-+Y case
  rotates the up hint by Â±90Â° and that axis is still unread), recon mounts, character LOD
  (`_l2` / `_l3`; map pieces are done, see Done);
  8 pending FLVERs (`0x20007` and FLVER0).
- **Maps leftovers**: rest of MSB (MODEL/EVENT/POINT/ROUTE/LAYER/TREE), `.smd`, map FLVER
  visuals, water-layer materials (none named water on m3100), collision filters 0x100002 /
  0x200002. HNAV/HTR navigation readers. The garage sortie launcher now lists the 33 retail
  battle-map folders from `param/battlemapinfo.bin` + `menu.fmg` names (see Done "Sortie map
  selection"); the mission variants without their own `{map}_m.dcx.bnd` / `{map}_htdcx.bnd`
  (m3104, m3121, m3201, m3202, ...) still need the shared base-binder lookup before they can be
  listed.
- **Armored Core V (base game) maps â€” started (2026-11-26)**: the ACV 360 disc reads through the
  same VFS (`vfs::X360_ISO_V`); `X360::open` now picks the single `bind/dvdbnd5.bhd` +
  `bind/dvdbnd.bdt` layer when Verdict Day's `bind/dvdbnd5_layer0.bhd` is absent
  (`vfs::tests::acv_disc_reads_single_layer_archive`). ACV has no committed BHD5 name list, so
  `files()` reports only the loose files, boot-bundle members and scripts (644 paths) and reads are
  by path hash. `cargo run -p acvd-formats --example
  acv_maps` surveys it: ACV ships map layout in **97** `bind/mission/{mission,BattleFeild}_XXXX.bnd`
  BND3 binders (BHD5 entries, not loose like VD); each holds a `mission/*.xml` `<AreaList>` naming
  the `<Chr>`/`<Map>` MSBs plus `<Env>`/`<Nav>`, while the map-piece FLVERs are individual
  top-level files `model/map/{map}/{model}.flv` (+ `_l1.flv`), with `{map}_m.mlb` and
  `{map}_l.tpf.dcx`, and no VD-style `{map}_m.dcx.bnd` / `{map}_htdcx.bnd`. All 174 referenced MSBs
  parse with the shared `msb` reader, 0 failures (35,722 MODEL, 182,409 PARTS, 7,292 POINT
  records); 20 top-level map folders have `_m.mlb` (m0050, m0100, m0299, m0300, m0400, m0500,
  m0600, m0650, m0700, m0750, m0800, m0900, m1000, m2000, m2100, m2200, m2300, m2500, m5000,
  m5001), 17 of them named by mission XMLs. ACV's `POINT_PARAM_ST` adds kinds 0, 1, 250, 260, 270,
  280, 400, 500, 650, 1100, 2000, 3100 to VD's set, and `PARTS_PARAM_ST` has kinds 0/1/2/4 plus
  0xFFFFFFFF (1,503 records). ACV `param/battlemapinfo.bin` (1,463 B, `BATTLE_MAP_INFO` PARAMDEF
  104, **0x54**-byte rows vs VD's 0x5c) has 13 maps with `MapID` 3000-3004 / 5000-5700, new
  `MapMinY`/`MapMaxY` (+0x3c/+0x40) and `BeginPlaygID` (+0x44), and no `practice_map_tex_id` /
  `map_name_id` / thumbnail fields. `system/acv.ini` in `bind/boot.bnd` sets
  `$(AcTestMap)=m720/m720.msb`, `$(TutorialMap)=m710/m710.msb`,
  `$(VersusDefaultMap)=mission/BattleFeild_5000.xml`; `mission_6170.bnd` is a fully commented-out
  arena XML that still names m0001. Model sharing is **not** a plain global folder search. Only the
  mission-specific MSBs (`m0300_mission1200/1201/1209/4023`) reference the 199 models
  m1012..m1210 missing from `m0300`; `m0300_map.msb` and mission_0003/4022/4024/4025 reference
  none, so the mission-0003 path is self-contained. Same-name FLVs are different assets: m1012 is
  a 4 KB/3-vertex dummy in m0500/m0750/m0800/m2100/m2200 and a real 2.1 MB FLVER only in m0600;
  of the 199, 151 have only dummy copies anywhere and 48 have exactly one real copy (46 in m2200,
  2 in m0600). `MODEL_PARAM_ST` has a name rel at `+0x00` (inline at `+0x1c` for m1012) and a SIB
  path rel at `+0x0c` (`N:\ACV\data\model\map\m0300\model_sib\m1012.sib`);
  `PARTS_PARAM_ST` has a SIB path rel at `+0x10` (`...\m0300\layout\layout.SIB`). Those SIB
  strings are build-source paths, not runtime archive paths. `_m.mlb` is the shipped link data:
  697 type-`0x80` sections in `m0300_m.mlb` (724 in `m0500_m.mlb`), each with source SIB,
  materials and model name; `m0300_m.mlb` has no m1012 section, m0500/m0600 do. ACV's
  `MapPartsLinkModelDataProxy` is vtable `0x820c60f4` (slot `+0x38` = `0x82988038`), ctor
  `0x82988a00`, factory `0x8298cc88`; `0x82988038` -> path builder `0x82a14540` -> loader
  `0x82a13010`, and `0x82a14540` builds `bnddev_%s` (`0x820d372c`) with `%s:` (`0x820d3708`).
  The ACV Xenia AC Test probe (recipe `private/xenia/acv_test.txt`, log
  `private/xenia/acv_model.jsonl`) built `bnddev_m0100_m_dcx:/m0102.flv` and
  `bnddev_m0100_m_dcx:/m0050.flv` and requested `m0012.flv` / `m0050.flv`, all of which exist
  in the current map folder m0100; boot also preloaded `m0299_m.mlb` / `m0100_m.mlb`. No
  global-name lookup was observed, so the rewrite rule is the current map's
  `model/map/{map}/{model}.flv`, skipping absent models; treat the 151 dummy-only mission-1200
  parts as unused/hidden; `vfs::tests::acv_map_models_resolve_in_the_current_map_folder` pins
  the current-folder/dummy/real copies. Mission 1200 itself was not probed.
  The map loader path is now covered by formats tests: `vfs::index_bundles` enumerates ACV's
  mission binders by path hash (`vfs::tests::acv_disc_reads_mission_bundle_members_by_path` reads
  `m0300_map.msb` 1,399,344 B + `m0300_env.msb` 45,044 B directly), `hmd` accepts ACV's `0x492`
  hit-model version with the VD layout (`hmd::tests::acv_map_hmd_uses_version_0492`, m0200_h:
  2 materials / 1 mesh / 647 nodes / 1,396 vertices / 2,208 triangles), and `acv_tonemap` reads
  type-101 `+0x4` as mode/lum/mul/key/white (m0300 `1/0/10/0.8/20`, m0600 `1/0/15/0.8/0`;
  lum 0 -> 1.0, bloom off). `--map m0300 --layout none --test actest1` draws 2,349 parts
  (473 `_l1`, 1,598 destructible, 3 object FFX), loads 245,495 hit triangles and 0 water-return
  points (`private/shots/acv_m0300_sim.png`); `--map m0600` draws 1,308 parts and loads 111,847
  hit triangles (`private/shots/acv_m0600.png`). 32/13 texture names remain unresolved on
  m0300/m0600. The game-side spawn/collision wiring reads these paths; the ACV static index
  is usable after `acvd-index` was changed to locate the PE `.pdata` section (ACV `0x82215c00`,
  VD's fixed `0x8225c200`): `build --pe private/x360/v/ACV.pe --root private/tmp/acvroot`
  indexes 107,832 functions, and `q const 0x820d372c` finds only the key builder `0x82a14d60`.
  VD's equivalent is vtable
  `0x8210c624` (secondary vfptr at `+0x62c`), ctor `0x82d0f750`; slot 14 `0x82d0f680` ->
  `0x82c2d4d0`, which appends the model name to `context+0xc`; VD source path `0x8210c5c0`,
  ACV `0x820c6090` (`0x82d0eee0` was a thunk). ACV `ch_env/*_env.msb` use the **plain**
  `msb::MAGIC` (0x00989A6A), not VD's `MAGIC_ENV` (0x00989A6C). `env::read` now accepts both.
  ACV's type-100 handler `0x827626d8` gives two i16 angle pairs and six RGBA byte colours
  (`acv_light`; the m0300 test checks light 0 at 15/5 and 30/20), and the EVENT table/BGM parse
  (50 events, BGM 103/1001). Its compact fog block (`+0x30..+0x4d`) is now decoded: s32
  distance start/range (view-space z), RGB distance colour, u8 min/max alpha and a range-sign
  byte, then s32 height start/range, RGB height colour, u8 min/max alpha and a range-sign byte.
  The runtime writes the 0xa0-byte slot `+0/+4/+0x10/+0x20/+0x24/+0x28/+0x2c/+0x30/+0x40/+0x50/
  +0x54/+0x58`; `0x82b05428` scales the raw byte colours/alphas by 1/255 (`0x82017d6c`), and
  `0x8256d328` consumes the selected slot. ACV's map VS/PS use `c208`/`c215` and
  `c98`/`c61`/`c99` fog constants (`Normal/Flver_PNT02.xvu`, `Normal_PT6/Flver_ColDif.xpu`).
  `Fog` holds the shared fields; `Fog.acv` preserves the lower alpha bounds and both range-sign
  flags. m0300 ID01 (`slot 1`) has distance `-750/820`, height `0/24`, colours
  `(90,120,110)`/`(126,215,175)`, alpha maxima `90/255`/`100/255`. ACV's type-101 event bridge
  `0x82762160` (scene branch `0x827621ec`) keeps the core scene in the first sub-block
  (`data + u32(data)`): clear RGB `+0..2`, draw distance `+4`, water height `+8`, and sky scale
  `+0x1c` (used only when `> 1`). `acv_scene` decodes those; `Env::acv_scenes` keeps every type-101
  scene event in encounter order and `scene` is the last one (last-event-wins). m0300 is clear
  `(0x25,0x32,0x31)`, far `10000`, water `-1000`, sky scale `100`. m0300 and m0600
  have two type-101 events (`lightning filter` then `scene environment parameters`), both carrying
  the same 12-entry sub-block table; m0100 has only the scene event. m0300's first and last `+0x30`
  records are byte-identical (`3c/00/00`, `0.2`, `-0.13`, `0.06`), but m0600's first lightning
  filter (`kind 0x50`, `0.5/0.1/-0.02/0.005`) differs from its last scene filter (`kind 0xff`,
  `0.35`), so both events are retained. The type-101 lens flare at
  `data + u32(data + 0x14)` (`0x8275de18`) is decoded: same header as VD, with glare offsets at
  `+0x48`, god ray at `+0x90` and dust at `+0x94`. m0300's last scene has angles `17/29`, 4 glares,
  5 enabled ghosts (of 18 slots), god-ray `tex_id -1`, dust pos `(0,208)` size `(512,512)`.
  The type-101 `+0x1c` sub-block is not the type-100 fog: `0x8275e2c0` reorders it into a 0x48-byte
  atmosphere/weather runtime record and `0x82b12930` copies that to `[0x838a99c0]+0x10+0xd130`.
  Source `+0x00..+0x24` and `+0x2c..+0x44` floats plus a `+0x28` byte map to runtime
  `+0x00/+0x04/+0x3c/+0x40/+0x08/+0x0c/+0x14/+0x18/+0x1c/+0x44/+0x20/+0x24/+0x2c/+0x30/
  +0x34/+0x10/+0x38` plus the byte at `+0x44`; runtime `+0x04/+0x08/+0x0c` fall back to the
  `0x824f1488` defaults `150/300/500` unless strictly increasing. Runtime defaults are
  `0/150/300/500/700/0/9999/-1/-0.1/0/-0.0001/0/0/0/0/1/400/0`; m0300's lightning source is
  `0/60/2000/0/8/9999/-1/-0.1/0.0001/0/1/0.05/0.25/0.2/400/190/500/-0.1` and its normal event
  `0/10/100/0/0.9/80/110/-0.1/0.0001/0/1/0.15/0.15/0.2/400/80/140/-0.1`. Type-102/103 are
  separate wind/rain payloads; fog remains the type-100 compact slot + `fog.bin`. The `+0x30`
  sub-block is the screen filter: `0x8275d4f0` copies `+1..+3`, the `+4..+0x30` floats and
  `+0x1c..+0x20` bytes into the filter singleton at `0x8377c700+0x55c0` via `0x82569e10`. The
  `+0x34` sub-block matches DOF: m0600's `100/1.57/7/6/4` matches the Dof filter object
  (`0x82541fb8`, execute `0x825422fc` reads `+0xf8..+0x104`), while m0300 is disabled (all zero
  except `+0x30=1`). The layouts are now parsed into `Scene.acv_atmosphere` / `acv_filter` /
  `acv_dof`; none are rendered yet. The disc tests `env::tests::acv_env_from_mission_binder` and
  `env::tests::acv_two_scene_events_keep_first_filter` cover core, lens flare, atmosphere, both
  filters and DOF.
  `acv_scene_core_layout`, `acv_lens_flare_layout`, `acv_filter_dof_layout`,
  `acv_atmosphere_layout` and `acv_light_fog_layout` pin the parsers without the disc.
  `m1000` is not a map with models: mission_0010 pairs `ch_env/m1000_env.msb` with m0300, and
  `script/event_include/m1000_*` exists.
  `m0650`/`m5000`/`m5001` are referenced by no mission XML, script, or executable string, so
  their `_m.mlb` files are unused/cut and need no loader. Still open: ACV type-101
  screen-filter/DOF rendering, exact ACV tone-map semantics (`acv_tonemap` now reads type-101
  `+0x4` as mode/lum/mul/key/white; m0300 `1/0/10/0.8/20`, m0600 `1/0/15/0.8/0`, lum 0 -> 1.0,
  bloom off; ACV's adaptive-luminance pass and bloom remain open) and the remaining unnamed
  sub-blocks (`+0x8/+0xc/+0x10/+0x18/+0x20/+0x2c`), HNAV/HTR and the `.mtd` binders.
- **FCS / lock-on leftovers**: terrain line-of-sight occlusion (`LockCheckRay` `0x829c5f20`). Core Lock-on / FCS, secondary lock-on timer, lead prediction, multi-target missile lock (`missile_lock_max`, `missileLockEffectiveRate`), the per-enemy target lock-on HUD cursor (one four-wing `_E`/`_T`/`_L`/`_R` group per enemy in the FCS cone, up to 8, each wing placing its authored 128Ã—64 corner dialog on the distance-scaled 32Ã—32 target rect; text/bars/pips only on the FCS-selected target, `MissileLock1..6`), and Scan Mode / Target Scan / Recon Units (`ACV_ScanModeLockSight`, `ACV_Scan_Cur_EnemyParamInfo`, `ACV_MapScan_ReconInfo*`) are now in (see Done). Retail lock-cursor appearance/rule confirmed from the build instead of a sortie capture: `sortie.drb` authors every element (`LockOnText` msg 2313, `MissileLock1..6`, `EnemyName`/`EnemyAP`, and the 32x32 `_Target` with `LockColor1st` `0x006680ff` / `LockColor2nd` `0xff4000ff`); `0x829d4a90` bakes those color defaults and `0x829d4b88` overrides them from the dialog's named colors. `0x829d4558` -> `0x829d30e0` draws each wing only when the candidate's `+0` lock flag or `i16 +2` missile-lock count is set and `+1` or `f32 +4` >= 1.0; `0x829d1a10` shows `MissileLock1..n` from `i16 +2`, `0x829d1ac0` fills `ReloadBar` from `f32 +4` while `CursorLine` stays at full fill. The Xenia runs drew no cursor because the tanks sat outside the FCS sight cone (aim), not because of a missing code path; the 32Ã—32 `_Target` is only the `LockColor1st`/`LockColor2nd` source (never painted), and its 1st/2nd selection is read through that candidate state. `0x829d3b38` builds the box from `rectOf(group+4)`; `0x829d4dd8` -> `0x824ab278` instantiates `ACV_OutLine_LockCursor_Target` (dialog name at `0x820c35f0`, call site `0x829d50ec`), so that rect is the dialog's authored 32Ã—32, scaled by `LockSight+0x2c` and centred on the projected point. The four corner arms are the 128Ã—64 wings' `CursorLine` sprites anchored on that rect; the enemy-sized frame over the target is a separate path: `0x825a2e90` (spot manager vtable `0x82046738` `+0x2c`, draw) looks up the target model with `FUN_824aab80` and sets the `ACV_SPOT_ACInfo` `Emblem` child (`0x82031a84`) rect to the model's screen width/height (model vtable `+0xc`/`+0x10`); the record also fills `ScanName` (`0x82046b04`) and `SquadNumber` (`0x82032560`) and projects through `0x82594b08`/`0x825940c8`. `hud.rs::LockBoxFrame` draws that rectangle from the target's projected mesh AABBs (bind pose; enemy meshes are `NoFrustumCulling`, so no Bevy `Aabb` â€” computed once per mesh handle and cached). The FCS remains live in Scan Mode: `AC + 0xdb0` is read by scan/control, not the `0x829d...` lock path, so `LOCK ON` and the enemy name stay visible while Scanning (matching the retail capture). `EnemyInfo` is a `Null` object in dialog 14 (no visible text). The retail `ACV_SPOT_ACInfo` emblem texture and `ScanName`/`SquadNumber` text are still not spawned; the frame is drawn as a thin border from the model bounds. Each wing now picks its own `LockColor1st`/`2nd` swatch from its candidate record (`0x829d19f0`) and the `ReloadBar` fills with clamp(`f32 +4`) (`0x829d1ac0`), not the weapon cooldown. The reference capture is the combat `ACV_LockSight_base` art (tick ring), not `ACV_ScanModeLockSight`. The two scan weapon panels are traced but not spawned: `ACV_Scan_Cur_EnemyWeaponInfo` (dialog 109 280Ã—300, `0x829d3218` type 2 at `centerRect.x0 - 280s, centerRect.y1`; `EnemyWep0..4` are dialog 92 197Ã—44 filled from the target struct `+8` count and `+0x20` array stride `0x1ac`: `WaponName +0`, `WeaponPlace +0x110`, `DamageType +0x15c`, `Damage +0x1a4`; `DamageType`/`Damage` hidden when damage `< 1`) and `ACV_Scan_Cur_WeaponInfo` (dialog 110 400Ã—260, `0x829d3218` type 1 at `centerRect.x1, centerRect.y0 - 260s`; `ScanWeaponDlgItem0..4` are dialog 89 357Ã—68, manager `0x825a60a0`/`0x825a5c90` over the five slots at `0x838c7fd0..0x838c7fe4`, 6Ã—`0xc0` records, layout `0x825a49c0`). Normal-mode (Combat Mode) lock acquisition is now traced from the raw lock script: every candidate is accepted on the outer `sight + 2Â°` cone (bit 0 of `0x829d8850`; `0x829d8d58` accepts that bit alone and uses bit 1 only to mark the inner sight), `0x8287c560` records each candidate's 3D distance and `0x82876b40` keeps the current target while the slot tracker state is 2, re-feeding the candidate list only when it is not (`FUN_82877320`), so selection is nearest-distance with a sticky current target, and the old per-frame 0.85 keep-current bias is gone; the outer `+2Â°` cone is the hysteresis. Still open for exact 1:1: the shelter LOS sub-branch (`0x829d8d58` when lock-context `+0x124 != 0` and candidate `+0x18 == 0`, via `0x829e9380`/`0x829e87c8`/`0x829e8810`, with the range cap only when flag bit 2 is set). The mesh-AABB enemy frame is implemented and verified (`cargo check`, 264 tests, audit) but left uncommitted because `hud.rs` also carries unrelated uncommitted HUD work.
- **Weapons leftovers** (hand-weapon tracers, bullet units, ballistics, range-decay, shoulder weapons & homing missiles, melee blades / heat piles / Boost Charge Kick, arm firing-stability reload scaling, sub-munition split missiles, Overed Weapons, and hand-weapon firing modes done; see Done):
  - Bay shift & purge are up to 360 parity (`acvd-game::bay`, `hanger`, `pose`, `sfx`, `sound`, `sheets/ac_states.csv`, `sheets/hanger_anim.csv`, `sheets/sound_cues.csv`, see Done): per-arm overlay (`r_kata`/`l_kata`), explicit TAE `2000..2003` / `2010..2013` (sparks FFX `4109`, steam puff FFX `98` at scale `1.5`, sounds `c00000047` / `c00000045`, `kind=101` Reattach at f40/f150, `kind=102` Purge at f10), dual-prong rack carousel (`a00_011`/`a00_021` + `r_hg_f`/`r_hg_b`), and dynamic `hanger_pose` updates.
  - Not done: core aim for weapon fire (shots follow the
    camera pitch, not a posed upper body). OW `motion_ow_equip` body animation bank switching (`0x8284e9d8`), dynamic re-attachment of OW root `60` onto arm dummy `60` (`acattachinfo` record 1) during deployment, Overed Weapons (`acvparts` cat-11 `110..6010`, `OwCtrl` `0x82885c40..0x82886948`, `ACV_OWLockSight` / `ACV_OW_ErrorLog`), hand-weapon firing modes (full-auto, simultaneous multi-pellet spread, sequential multi-round burst, hold-to-charge / release-to-fire `0x82475b00` / `0x8247d6e0`), arm firing-stability & attack-balance reload scaling (`0x8286bd00` / `0x8286adf8`), sub-munition split missiles (`close_act_id == 8` / `shoot_bullet_id` -> `BULLET_BULLETARISE_BIN`), energy weapon per-shot EN drain (`en_drain`,
    `0x828a1820`), shoulder weapons & homing missiles (`bulletmissile`), melee blades & heat piles (`bulletblade`), Boost Charge Kick (`KickState`), and target hit shapes / defense mitigation are now wired. The lock-sight HUD shows AP, live energy, the
    `AlphaAnimSprite` gauges, hand-weapon / weapon-arm ammo counts, shoulder-weapon ammo (`SWep*` / `Gauge_SWeapon`), and OW lock-sight / overload error banners (`acvd-game::hud`).
  - **Weapon-arm flow is implemented and its muzzle/cartridge FX are verified (2026-11-27).** ACVD keeps
    normal L/R hand weapons when a cat-2 weapon arm is equipped; only L/R Bay/Hanger, Shoulder and
    Overed are disabled. `Stowed` (`base+0`) = hands active; `Deployed` (`base+1`) = built-in
    cat-10 weapon active; `Deploying` (`base+4`) / `Stowing` (`base+5`) lock both. Deployment is
    an explicit Weapon Switch/Bay Swap edge: `0x828488b8` writes `this+4=1` and calls
    `0x8289db50`; `0x828488e0` writes `0` and calls `0x8289dbc8`. `0x8289d990` is the fire
    lockout predicate. Transition blend lengths are `0x82882c90` (`+0xc` deploy) and
    `0x82882cc0` (`+0x10` stow), both through `0x82330c38(_, 0x10)`; they are not clip
    frame steps (see the timing bullet below). Weapon arms never take the kneeling stance lock.
    - **Implemented:** separate sim/game `weapon_arm_gun`; normal hand guns retained; explicit
      toggle state machine (no auto-deploy; Scan Mode stows); one shared fixed 60 Hz clock in
      sortie and Garage View; hands fire only while stowed and built-in only while deployed;
      garage/assemble block only bays/shoulder/Overed; a weapon arm never spawns hanger racks
      (`am7420`/the Core have no dummies `80`/`81`, and design 6009 has `hanger_r/l=0`), so the
      hand weapons stay in their authored hand sockets and play their own `a00_003` fold /
      `a00_001` open clips; FCS/HUD arm gating. Verification-only `--test-weapon-switch` and
      `--test-weapon-switch-stow` inject real switch edges.
    - **Timing/clip fix (2026-11-27, committed `ae2bc71`; live check pending):** the 360 request
      builder `0x82882a78` stores `f1` at request `+8`, `f2` at `+0xc`, `f3` at `+0x10`.
      The values `10.0`/`80.0` (`param/acanimparam.bin` #3/#4, read by `0x82882c90` /
      `0x82882cc0`, called by `0x82883198` / `0x82883228`) are **transition/crossfade
      lengths**, not playback speed: `0x82c41d30` copies `+8` to slot `+0x5c`, and
      `0x82cab170` accumulates slot `+0x60` until `+0x5c` while advancing a 60 Hz weight.
      `0x82852af8` does not read request `+8`.
      - True clip advance: `0x82852408` multiplies `dt * clip_speed(+0x68) *
        request_speed(+0x44)` and passes it to `0x8289a928`, which advances by
        `delta * 60`. `0x82c41d30` writes `f3` to `+0x44`; `0x82882fa8` loads
        `f3 = 0x82000fc4` (1.0) and `f2 = 0x82000fc0` (-1.0) before `0x82882d28`
        (`0x82882fc4`/`0x82882fc8`), and the generic `0x82882ad0`/`0x82882b58`
        builders also pass `f3 = 1.0`. `0x82c425f0` initializes `+0x68` to `1.0`.
        Therefore the 360 frame step is **one clip frame per 60 Hz tick**, not 10/80
        per tick. (The old `30.0` note at
        `0x8210a498` belongs to `0x82882ad0`/`0x82882b58`, which are not the deploy/stow
        requests `0x82883198`/`0x82883228`; both of those use `10.0`.)
      - New wall-clock durations at the traced 1 frame/60 Hz step (same for deploy and
        stow): `am7110..7140` **290/60 = 4.833 s**, `am7020`/`am7420` and most others
        **300/60 = 5.000 s**, `am7510..7540` **320/60 = 5.333 s**. The old build produced
        290 = 0.967 s, 300 = 1.000 s, 320 = 1.067 s deploy, and every 300-frame stow
        finished in 8 ticks (0.133 s) because it treated `80.0` as a frame step.
      - The raw `10.0`/`80.0` now only describe the crossfade: `10/60 = 0.167 s` deploy,
        `80/60 = 1.333 s` stow. The wire `weapon_arm_ticks` is a `u8`; it now carries
        **30 Hz** ticks (150 for a 300-frame transition), expanded back to 60 Hz frames by
        `apply_replicated`.
      - Dumped lengths: `am7110..7140` = **290**, `am7020`/`am7420` and most others =
        **300**, `am7510..7540` = **320**; all four leg bases (0/10/20/30) match within a
        part. `WeaponArmState` carries the part length and both sim/game `Armament`s use
        `WeaponArmState::for_part`.
      - `WeaponArmRig::sync_state` now enters Deployed on `a00_001`'s last frame (`a00_004`
        ends there) and runs the settle once; Garage View uses the same 60 Hz accumulator.
        Tests: `weapon_arm_accumulator_is_frame_rate_independent` (dt 1/60, 1/144, 1/240),
        `garage_weapon_arm_tick_is_frame_rate_independent`, and
        `weapon_arm_clip_lengths_match_the_dumped_arm_binders`.
    - **Weapon-arm SFX (2026-11-27, same batch, committed `ae2bc71`):** the deploy/stow TAE sound
      events are **kind 204** (`0x8284b690`, `own007420.tae` anim 4/5 params `[1,0x38]` /
      `[1,0x39]`), not kind 1. `tae::KIND_SOUND_VARIANT` now maps them to
      `c00000056`/`c00000057`; kind 1 `10:50`/`11:50` is a part-animation selector and is
      no longer misread as `c050`/`c051`. Per-part deploy/stow cues: `am7020`
      `c00000036`/`37`, `am7110..7140` `38`/`39`, `am7210/7220` `83`/`84`, `am7230`
      `43`/`44`, `am7310/7320` `49`/`55`, `am7410/7420` `56`/`57`, `am7510..7540`
      `71`/`72`, `am7610/7620` `77`/`78`. Bay shift/purge remain `c00000047`/`45` via the
      arm-layer TAE; normal `sound::motion` already dispatches those. Test
      `weapon_arm_and_bay_shift_sfx_resolve_real_samples` loads the FEV banks and asserts
      decoded `AudioSource` handles for all of them; the deploy test also asserts
      `c00000056` is emitted at frame 0.
    - **Stowed hand-arm raise/aim (2026-11-27, same batch, committed `ae2bc71`):** while the
      weapon arm was `Stowed`, `WeaponArmRig::apply` still overwrote the main
      `*_armroot`/`*_arm01..*_armhand` chain with the folded `base+0` clip, and
      `pose::build` had excluded that chain from the body clip for every equipped
      weapon arm. The stowed rig now writes only the folded weapon-unit bones
      (`*_armwepunit_*` / `*_armwepunitp_*`); the main chain stays on the body
      `acmotion` clip, and `WeaponAnims::load` hooks the `gun_$(LR)` `_arm01`
      shoulder/recoil controls for the retained hand weapons. `weapons::fire` is
      explicitly ordered after `pose::animate`, and the weapon-arm aim and
      ready/sniper body stance now run only while `phase != Stowed`; when stowed
      the ordinary hand-weapon aim/recoil path runs once, not twice. While the arm is
      out, `hand_aim_enabled` gates the hand-weapon raise off and `clear_hand_aim`
      drops any held aim/kick so returning to `Stowed` cannot resume a raised pose.
      Tests: `pose::tests::weapon_arm_unit_bones_stay_out_of_body_clip_but_main_arm_chain_does_not`,
      `weapons::tests::stowed_weapon_arm_keeps_hand_arm_raise_and_aim` (synthetic
      body pose + right-hand `arm01` aim turn, main chain untouched),
      `weapons::tests::hand_aim_runs_only_while_the_weapon_arm_is_stowed`, and
      `weapons::tests::clearing_hand_aim_keeps_the_joint_spec_and_drops_stale_motion`.
    - **Hand-weapon fold & transition SFX (2026-11-27 live-test round 2, same batch, committed `ae2bc71`):**
      the deploy TAE `a00_004` kind-1 `[11,50]`/`[10,50]` at frame 80 and stow `a00_005`
      `[11,51]`/`[10,51]` at frame 100 select the hanger rack clips, but a weapon-arm design has
      no rack: `am7420` and the Core expose no dummies `80`/`81`, design 6009 has
      `hanger_r/l=0`, and `am7420_m` contains only the weapon-unit/arm chain. The actual hand
      transition is `0x8289db50` (deploy), which calls `0x82853660` for hand slots `0xa`/`0xb`;
      `0x82853660` -> `0x828535e0` -> `0x828525e8`/`0x82851ee8` only drives the hand weapon's
      own animation slot, with no reparent, hide, or rack. The hand binders
      (`hr1150`/`hl7020`) ship `a00_000/001/002/003`, so
      `WeaponAnims::sync_weapon_arm_hand_weapons` plays `a00_003` when the arm starts deploying
      and `a00_001` when it returns to `Stowed`; the synthetic `bay::WeaponArmStow` /
      `CoreBackRack` path is removed. Test:
      `weapons::tests::weapon_arm_folds_and_reopens_hand_weapon_clips_in_place`.
      Transition SFX are one-shot FEV events (`SoundRef::loop_count=1`, flags 0), not sustained
      to the TAE `end_frame`: c00000056 3.024 s, c00000057 1.988 s, c00000047 2.873 s,
      c00000045 0.737 s. `0x8284b690` -> `0x8284a040` -> `0x82854060` has no emitter position,
      so `play_weapon_arm_tae` now uses 2D `sound::cue` (the old `cue_at` distance gain faded
      the servo as the moving arm point left the listener); `sound::motion` also plays the
      bay-shift/purge `c00000047`/`c00000045` cues 2D for the same reason, while other
      locomotion TAE sounds keep their pilot-position rolloff. The build queues the equipped
      deploy/stow and bay cues in `sound::PreloadCues` so their first XMA decode happens before
      the switch frame. Tests:
      `weapons::tests::weapon_arm_deploy_stow_sound_spans_are_exact` (start 0/end 3, exact
      cues) and `sound::tests::weapon_arm_and_bay_shift_transition_voices_play_full_samples`
      (authored durations + non-looping one-shot). The deploy test now counts c00000056 and
      c00000057 exactly once across the full 300-frame deploy/stow timelines.
    - **Vendetta blade (`am7020`) fix:** `a00_004` is 300 frames/52 bones; `a00_006` is the
      40-frame attack clip. `l/r_armwepunit_06` stores a 180-degree quaternion as `-1` at f92
      and `+1` at f93 (w=0); linear xyz interpolation passed through identity at f92.5, snapping
      the hinge. `ani::Track::rotation` now canonicalizes the next key/tangents into the same
      hemisphere and nlerps when the dot is negative. Deterministic test
      `melee_weapon_arm_7020_deploy_clip_is_continuous` samples both hinge bones at 0.5-frame
      steps and asserts the deploy end matches `a00_001`'s last pose.
    - **Mappings:** `sheets/weapon_arm_sfx.csv` covers all 18 actual models (`7020..7620`) with
      cat-10 `WEAPONSFX_PARAM_ST` fields and model dummy sets. `0x8288a1f0` registers every
      existing dummy in a range; `0x8288e9f8` uses `0x65..0xff` + `0xb4..0xff`, and
      `0x8288f280` adds `111`/`101`. `0x82893ec0` is the generic part-effect slot builder
      (it copies the part's ten `u16` ids and builds records whose selectors `0x1f..0x22` are
      the generic group dummies `31..34`, as used by boosters); it is not the weapon-arm
      muzzle/cartridge path. Weapon-arm fire uses the `WEAPONSFX_PARAM_ST` fields and the
      `101`/`111` dummy ranges above, so no selector reconciliation is needed.
    - **Verified:** the old mid-deploy `6009`/`am7420` capture used the removed synthetic rack
      path. The deterministic hand-weapon test now loads design 6009's `armwep_r` binder and
      asserts `a00_003` starts on deploy, advances to its authored end pose, and `a00_001`
      restarts on `Stowed` (`weapons::tests::weapon_arm_folds_and_reopens_hand_weapon_clips_in_place`).
      The deterministic tick-by-tick test (`weapon_arm_deploy_tae_emits_f0_f20_and_steps_phases`)
      asserts the switch enters `Deploying` at frame `0` with no event on that request tick,
      the next 60 Hz tick at frame `1` emits `4109` plus `c00000056`, frame `20` emits `98`
      on dummies `201/202`, `Deployed` after `279` more ticks, `Ready`/`Firing`, and return
      to `Deployed`. Full workspace tests pass (`acvd-game` 246 / `acvd-sim` 53 /
      `acvd-formats` 84, plus the other workspace crates); `tools/check-headless.ps1` PASS
      (`acvd-sim`/`acvd-server` free of render/runtime deps) and `acvd-index audit` reports
      `2004` cited / `0` mismatches / `0` slot mismatches / `0` PS3. The change is committed
      in `ae2bc71`; the final live look at the folded hand weapons is still pending
      (`private/shots/wa_fold_final.png`).
    - **FX mapping and draw:** action 95 is an empty 64-slot container; muzzle visuals live in
      the effect-level `params1` node `2117` (five camera-distance LOD children, thresholds
      `[3,100,1000,10000]`), while `f1269`'s cartridge root is state-0 node `2118` (thresholds
      `[150,99999999,99999999,99999999]`). The loader now chains `params1` roots with the first
      state's actions and resolves the LOD child from camera distance at spawn. Deployed
      `6009`/`am7420` telemetry then shows `active_sfx f722` at both muzzles with
      `nodes=4`, `particles=5`, `drawn=1` at age `0.63`, and `active_sfx f1269` with
      `nodes=4`, `spawners=1`, `spawned=1`, `particles=13..63`, `drawn=1..2`
      (`private/shots/wa_deployed_final_6009.png`, `private/tmp/wa_deployed_final.log`;
      final state `phase=4`, `frame=39`, `arm_ammo=152`, `total_active_sfx=58`).
      The part-local deploy/stow TAE is verified by the deterministic test above (parts
      `own007420.tae` anims 4/5, FFX `4109`/`98` and kind-204 sounds `c00000056`/`57`).
      Kind 1 `10:50`/`11:50` is a part-animation selector, not a sound. `am7020`'s
      `a00_006` 40-frame attack clip is now driven from `BladePhase::Swing` through body action
      221; `own007020.tae` anim 6 has no FFX/SE (the blade params own the swing effects).
- **Vendetta L/R trigger side + full arm-sweep clip/pose fixed (2026-12-04, this task):** the 360 weapon-arm clip-set table at `0x83714048` has 13 x `0x3c` rows scanned by `0x828af830`; `am7020` uses row 7 (key `(2,2)`), whose `w2/w3/w4` = 309/311/311 acmotion rows -> body clips `a01_120` (ground, 135 frames) / `a01_121` (air and the table's down slot). Rows 8/9 are the 2nd/3rd stages (313/315, 317/319 -> `a01_122/123`, `a01_124/125`); row 307/`a01_174` is the left+right hand-blade downward clip and is NOT selected for `am7020`. `Blade_setPhase` (`0x828ad7b8`) reads the row's phase clip at `+0x18..+0x24` (part `a00_006` ids 0xaa0/0xaa3/0xaa6), while the body clip is resolved by `0x8283c8d0`. The clip's wide slash is on `l/r_arm01..arm02` (a01_120 41.1/24.8 deg; a01_122 58.75/46.16; a01_124 33.96/52.97), not `*_kata` (0 deg rotation). `acvd-game::control` now selects the weapon-arm rows for action 221 instead of `a01_156`; `WeaponArmRig` samples the body clip's per-side `arm01*arm02` delta and applies it to `*_armwepunit_01`, so the whole deployed Vendetta arm (units 01..07 + folded gun rack) sweeps while `*_armhand` stays fixed to unit 01. `acvd-sim` and `acvd-game` pass the pressed trigger side (`hand_idx` 1 for left-only, 0 for right/both) through to the blade socket/hit shape. Tests: `weapon_arm_blade_uses_the_pressed_trigger_side`, `weapon_arm_blade_clip_selection_uses_pressed_side_and_air_down`, `vendetta_blade_crosses_the_front_and_rack_stays_locked` (the left/right tips cross the torso front, unit01 47.7 deg, armhand drift <=0.5 deg/0.005 m). Follow-up `anim: fix Vendetta L/R sweep index swap, X-mirror, and kata-space delta`: the transfer is the kata-space `now * start^-1` delta X-mirrored into Bevy, `with_sweep` indexes `l_`=0/`r_`=1, and `sync_state_blade` no longer swaps sides because animdiff proves `a01_120/121` animate both `l/r_arm01..arm02` (l 31.77/41.10 deg, r 26.61/24.83); `body_sweep` stays sampled while `Motion::current_anim_id` is 120/121, holding the last authored delta through the body clip's recovery. New symbols: `BladeState_start` 0x828af3b0, `AcAction_startBlade` 0x8283ec20, `Blade_startDescriptor` 0x828ad698, `BladeAttack_variantCode` 0x828ad610, `BladeClipSet_find` 0x828af830, `BladeClipSet_rowByIndex` 0x828af808, `BladeClipSet_write` 0x828af650, `BladeAttack_sideClass` 0x828af548, `BladeClipSet_defaultRow` 0x828af780, `BladeAttackDescriptor_fromWeapon` 0x828af990, `BladeAttackDescriptor_fromAction` 0x828af8b8, `BladeClipRow_phase2Clip` 0x828af6d8, `BladeClipRow_phase2Select` 0x828ad450, `BladeClipRow_phase0Clip` 0x828af6c8. `sheets/ac_states.csv`, `sheets/blade_state.csv`, `sheets/symbols.csv` updated. Verified: `cargo test --workspace`, `tools/check-headless.ps1` PASS, `acvd-sheets preflight` 0 errors, `acvd-index audit` 6724 cited / 0 mismatches / 0 PS3.
  - **Hand-blade action→clip mapping and Vendetta swing pose fixed (2026-12-04, `2d0027b` follow-up; commit `anim: lock Vendetta stowed rack to swinging blade assembly and fix hand-blade clip sequence`):** proved `0x8284b198` is the AC/OW **movement** selector, not a hand-blade table: `0x82848690` chooses `[0,9,16,10,15,11,13,14,12]` (normal acmotion rows 0-16) or `[0,0xc2,0xc4,0xc6,0xc8,0xca,0xcc,0xce,0xd0]` (OW rows 194-208: 0xc2->194->a01_211 through 0xd0->208->a01_225 in even steps); `0x82883370` -> `0x828832f8` reads acmotion (ParamFile 0xb) row `AnimID` (+6) and `BoosterAnimID` (+8), and `0x82882ff0`/`0x82882d80` build the AcAnimHokan sub-animation command from +2/+0x10. The actual hand clips are the weapon TAE `tae/ac/weapon/armunit/own{150,2810}.tae` anim 4 kind-109 events (params[0] = clip id): hr0150 `a00_010`@f5 -> `a00_011`@f105; hr2810 `a00_020`@f0 -> `a00_021`@f120; `a00_022` is authored but not selected by anim 4, and anim 6's `a00_000` reset event is a separate timeline. `WeaponRig` follows the authored cue clock (one clip frame per 60 Hz tick) and `finish_blade` lets the last clip run to its authored last frame after `BladeState` ends; `hand_blade_clips_follow_authored_tae_cues` now drives the full 210-tick physical body swing (a00_020 holds f0..119, a00_021 starts at f120) instead of the old 12/30-tick phase gates. For `am7020`, the previous fix was still wrong: letting body `a01_156` own `*_arm01..*_armhand` unfolded the stowed guns while `*_armwepunit_03..07` (also parented under `*_armwepunit_02`) stayed put. The part clip now owns every non-root bone: `a00_006` frame 0's 50 static tracks are the rack pose (not a00_001 f59), only the moving `l/r_armwepunit_07` tracks sample the attack frame, and `c_center`/`core_01`/`l_kata` from the body clip carry the locked assembly. `am7020.flv` is 34 FLVER bones (`l_armwepunit_02` parents both `armroot->arm01..hand` and `armwepunit_03..07`); the a00 ANI skeleton adds the l/r_armhandu* children for 52. Body `a01_154..157` rotate `c_center` 105.75..106.89 deg / `core_01` 37.45..38.32 deg / `l_arm01` 16.31..26.61 deg / `r_arm01` 16.31..26.61 deg; `l_kata`/`r_kata` have 0 deg rotation (0.0185 m translation). Tests: `hand_blade_clips_follow_authored_tae_cues`, `am7020_vendetta_locks_rack_and_blade_sweeps_45_deg_in_torso_space`, `vendetta_blade_sweeps_45_deg_and_rack_stays_locked` (the old >2 m linear tip-slide test is gone; both now assert the blade direction sweeps >45 deg while armhand stays fixed to armwepunit_01). New symbols: `AcAnim_applyHokanFrames` 0x82854190, `AcSkeleton_initNamedJoints` 0x82854448, `WeaponArm_attachAtKata` 0x8288e260, `Skeleton_isBoneInChain` 0x828890e8; 0x8284b198 renamed `WeaponCtrl_movementActionDispatch` and 0x82883648/0x82883778 corrected to AcMotion normal/OW movement sets. `sheets/weapon_arm_actions.csv`, `sheets/blade_state.csv`, `sheets/systems.csv` updated. Verified: `cargo test --workspace` pass, `check-headless.ps1` PASS, `acvd-sheets preflight` 0 errors, `acvd-index audit` 6654 cited / 0 mismatches / 0 slot mismatches / 0 PS3.
  - **Melee Overhaul Milestone B (Phases 4-8) done 2026-11-27, left uncommitted for the live
    checkpoint; see Done "Melee Overhaul Milestone B":** action 221, hand extension clips,
    animated trails, exact hit FX/SE preloads, the 38-tick Boost Charge Kick, proto sizes, and
    server melee rewinds are wired; the kick hit tick remains in history after `hit_applied`
    (`kick_hit_tick_stays_in_history_after_hit_applied`). Remaining follow-up: remote ACs
    present the physical/laser blade body clip and trail FFX but not the weapon-arm `a00_006`
    arm clip.
  - Firing clips: `ready_position` (+0x153) and `weapon_kind` (+0x0f) are on the sheet. The
    arm clip request is `AimArm` `0x8284a570` -> `0x8289e808` -> `0x82882ad0` (clip 1) for a held
    hand weapon, and the shoulder-slot branch of the part shoot handler `0x8289de30`
    (`0x82882b58`, clip 3, re-requested every frame the shoulder trigger is down; probe
    `private/xenia/shoulder_anim2.txt`, 0x82847e20 tail-calls it). Combat now ticks the arm's
    shoulder-piece clips from the shoulder trigger too, matching the garage action test. Open:
    joint-control bit 31 at
    `0x82456f68` selects `sniper_$(LR)` vs `gun_$(LR)` and is not tied back to +0x153.
    Shots wait until the deploy clip ends; that timing is the clip, not a TAE event.
    Ready weapons (`ready_position`: cannons, sniper cannons, the other heavy classes) play
    acmotion 78/75 while fire is held and 79/76 on release (`sheets/ac_states.csv`; the blend
    rows are ã‚­ãƒ£ãƒŽãƒ³æ§‹ãˆ / ã‚­ãƒ£ãƒŽãƒ³è§£é™¤, b_apply_lower 1). Sniper rifles (kind 5) do not. The arm
    clip only overrides the bones it animates (the `r_shoul_p*` / `l_shoul_p*` pads), so it
    does not plant the rest of the arm back on the clip bind: those tracks are two identical
    identity keys, and writing them was erasing acmotion 78's `r_arm01` pose. The arm's
    `a00_001`/`a00_003` play on that side's bones while a ready weapon is deployed or the
    shoulder trigger is held.
  - Arm raise / aim (done, separate from the kick; `weapons.rs` `ArmAim`). Probe file
    `private/xenia/armraise.txt` (user fired right rifle, left sniper rifle, then held fire):
    `AimArm` `0x8284a570` is sent every frame (r4 1 = right, 0 = left; slot 0x0a / 0x0b) from
    the weapon method `0x828a2488` (vtable `0x8209a5c8` +0x184, weight 1.0), starting about
    6 frames before the shot (at the trigger press) and stopping about 1.0-1.17 s after the last
    shot. Raise blend `0x8287f448` f1 = 10 frames; on frames with no aim, `0x82853660` releases
    slots 0x0a/0x0b through `0x8287f5a8` with f1 = 60 frames (the lowering), and `0x8289d738`
    releases slot 1 with 120. The rewrite holds the aim 60 frames after fire is let go, blends
    the weight up over 10 and down over 60, and turns `*_arm01` (parent space, over the clip
    and under the kick) so the barrel (weapon root to muzzle point 101) lies along the aim,
    clamped to that joint's LockMin/MaxX (85Â°). Ready-stance weapons are left to their body
    clip. Open: the hold timer inside the `+0x184` caller (no static call site found; probe
    `0x828a2488 lr` next run), and the solver's TraceAngâ†’LockAng posture blend on the lower
    joints (`r_arm02..05`), not reproduced. Chain found statically: AC vtable
    `0x82044fc0` +0x90 = `0x8284a570(unit, target point, f1 weight)` â†’ `0x8289e808` â†’
    `0x8289e468` â†’ `0x8287f448` (activates the control with blend time from tuning record
    `0x82330c38` index 0x10 field +4, via `0x82bf1778`) â†’ `0x82befb98` â†’ `0x82bef6e0`
    (control +0x28 = weight, +0x2c = dt, per-object target at runtime +0x80). Solver
    `0x82cb4d98`: base angle = TraceAng + (LockAng âˆ’ TraceAng) Ã— weight, then aimed at the target
    within LockMin/Max X/Y at LimitRotAngVel 180Â°/s. Next: the virtual `+0x90` caller that
    computes the weight and the lower-after-idle timer.
    - **Restored 2026-11-25**: `bay` now keeps a persistent `Shift` resource, so the old
      `if body.shift.is_none()` gate skipped the whole aim/recoil block on every frame and the
      hand-arm raise (and its shot kick) never stepped. The block now runs each frame and skips
      only the hand whose bay shift is active (`Shift::is_active`). Trace with `--shot`: the new
      `weapons::probe_shot` logs `SHOT ... aim r=(hold weight frame limit turn err aim_y)` per
      hand every frame (`--hold f --pitch 35` on design 5001: `weight=1.00 frame=1 err=0.0`,
      `turn` stays 0 while Core Control already holds the barrel on the camera aim). Test
      `hand_arm_aim_notes_the_jcondata_shoulder` pins the `gun_$(LR)` `_arm01` shoulder, its
      85 deg LockMaxX, and that the shoulder is a recoil bone.
  - Shot kick (done, see Done): read from `param/jcondata.bin` (`acvd-formats::jcon`), not the
    stale `jcondata.xml`. Open: (1) which weapons take `sniper_$(LR)`: bit 31 from `0x82456f68`
    is set when `0x82479820` (weapon record byte +0x13c == 3) is false and `0x82475ac0`
    (sub-record byte +0x1f) is true; those records are not mapped, so `weapon_kind` 5 stands
    in. (2) The joint-layer blend: `0x82c42048` sets anim-player +0x5c (ReactTime when the ramp
    starts, 30 when it ends) and zeroes +0x60. The code reads that as a linear ease from the
    current angle over that many frames. On the 360 the ReactTime switch only fires when
    `clock - delay == 0` exactly, so with delay 5 and 2-frame steps it may never fire.
    `0x82beefdc` also scales anim-player value +0x2c by 0.3 (`0x82016f20`) while the weight
    is 0; meaning unknown. Xenia probe list (recipe: `run ac_test.txt`, then fire the rifle with `trigger R 1 2`):
    `0x82bee808 kick_start r3 f1 f2 lr`, `0x82beeb38 kick_weight max=400 r31 f30 [r31+0x8]:f32 [r31+0x10]:f32`,
    `0x82c42048 blend_time max=200 r3 f1 lr`, `0x8287f348 gun_ctrl r30`,
    `0x8287f33c sniper_ctrl r30`.
- **UI leftovers**: PINA keyframe values (the DRB clip names and lengths are decoded in
  `sheets/ui_anim.csv` and replayed by `acvd-render::ui_kit` `UiTween`/`UiClip`); runtime image slots (emblems,
  maps, movies); the other undecoded shape classes; Dialog color tint (inferred,
  see Notes). Open: Text word +0x0c (0, 502, 1000-1004, 1030, 1200-1204; not a scale), Text flags
  byte 1 / low half (0x0204000f ...; base ctor 0x824da1d8 passes them to 0x824d9450 / 0x824d95f0).
  HUD: the lock-sight show scale
  (StaticDrawParam +0x448 = 0.53, not applied), the weapon-gauge fill formula inside `0x829d0580`,
  and hanger panels (shoulder panels, live EN, `Gauge_APEffect` damage lag/blink, and `ErrorLog_Stagger`
  are now wired; ring/arc art is tinted with the sight color since 2026-11-25; Xenia probes
  `private/xenia/en_drain{,2}.jsonl` confirmed HUD status EN
  `+0x10`/`+0x14` = `58630/58630`). **Param enums**:
  TDF reader.
- **Effects leftovers** (FFX player done, see Done): class-traced slot meanings are recorded in
  `sheets/ffx_actions.csv`; the rest are inferred from the effect files. Action 71
  (`FXClusterAppearance_Billboard`, `0x835b1548`/`0x831969e0`/`0x835b2940`) is fully wired
  with all 44 slots, the `[2]/[29]/[30]` technique formula and the `Arg(5,0)` bank rule
  (`0x8311f258` serves banks 1/2/3 only). Action 28 (`FXClusterEmitter_Cone`,
  `0x8314fdc0`/`0x831501c8`) is fully wired with slots 0/2/6/7 (slot 0 skipped by the def reader
  `0x8314fdc0`, slot 2 lean, slot 6 emission type `0x83148828`, slot 7 cached int); action 61
  (`AppFxParticleAppearance_Model`, reader `0x8311a928`, draw `0x82c707d8`) is fully wired with
  all 55 slots: 0/1-3/7-9/15-18/21 drive the draw, 4/5/6 clamp the scale curves through
  `0x83104390`, and 10-14/19-20/22-34 plus the 35-54 shared tail are parsed and documented;
  the next `--next ac_boost` ticket was action 4; it is now wired (`0x83123748`: slot 1 degrees,
  slot 2 atan2 yaw bias, slot 3 copy count, slot 4 orientation mode 0/1/2/3; slots 0/5/6 are
  never indexed) on 2020/2024/2031/2035. Action 43 (`FXParticleAppearance_Distortion`,
  parser `0x831992d0`, builder `0x835b7330`, draw `0x83198900`) is fully wired with all 24
  slots: 0/18 select the six `Sfx_DistortionType0..5` techniques (`haze_technique`; shipped
  effects author only type 0/1), slot 1 the parser's source-track group, slot 2 the billboard
  orientation, slots 3/4/5 pair with tracks 6/7/8, slots 8/11/12/13/20 are the variant/track
  slots and slot 22 has no action-43 accessor (1/0 authored). Slot 15 feeds the material value
  (`def+0xa4`) through `0x82c6b0a8`. The screen-space pass renders the
  Type1 normal-map refraction used by every ac_boost effect. Action 113 (axial spin) is now
  fully wired: `0x8312c1e8` reads slots 0..11 + 13 (slot 12 has no accessor), slots 0..5 feed
  the base mover `0x83122c70` and slots 6..11/13 the spin state `0x83169fa0`/`0x8316a128`
  (slot13 bit0 selects the composition branch). The next `--next ac_boost` ticket is action 24
  (point light, 5 effects). The eight emitter action ids `28..33,45,117` are mapped
  in `sheets/symbols.csv`; the rest of the action-id to class map is still missing.
  Class names (`FXClusterEmitter_Cone`, `FXClusterAppearance_Model`,
  `Sfx_PointSprite` ...) are in the executable, each source-path string followed by its
  vtable (near 0x82172a40 and 0x82230e80); `FXBasicActionHandler` is referenced at 0x83121988
  and 0x83121c10. Open questions:
  - Blend values other than 2 (alpha) and 4 (additive).
  - Euler order of transform 36 (YXZ assumed).
  - Whether particles follow the emitter: 108 models follow, 71/82 stay in the world.
  - Point-sprite size unit (action 82).
  - Light intensity (only colour and radius are stored).
  - Not drawn: radial blur, tracer/line actions, actions 2118/3000.

  Gameplay gaps:
  - Booster routing, QB shortage/large (`304`/`305`) + `HighBoostState` TAE (`0xC1D..0xC22`),
    ground/landing/slide/wall-kick dust (`groundsfxparam.bin`), water splashes & near-water
    spray (`envsfxparam.bin`), shell cartridges (`cartridge_sfx_id`), real 360 muzzle scale
    (`1.0` + `action 107` radial blur), Circle/Sphere emitters (`30`/`31`), and particle
    material sharing are done (see Done). Action 43 heat haze now draws as the 360's screen-space
    distortion (`acvd-game::haze`); the 360 shot's blown-out white core is the additive stack plus
    the engine bloom, which Bevy's tonemap does not match.
  - Hits always use `default2`: bullet/missile wall-hit SFX do not yet map HMD surface material
    to `bullethitsfxparam.bin` columns (`hit_sfx_type` mapping is still assumed).
- **Sheet values from the PS3 balance data**: the generated data (`acvd-data`) now comes from the
  360 disc (migration 4), so it matches the Xenia probes. The two discs differ in 112 of 622
  `acvparts.bin` records, 95 rows of 6 PARAM files and 6 tuning values
  (`private/tmp/acparts_ps3_x360.txt`). Sheet rows or code comments that quote a number derived
  from those fields before the flip (legs `walk` / `turn` / `std_gravity` / `max_load_downer`,
  weapon `weight` / `init_speed` / `reload_time` / `missile_lock_time` / `en_drain` /
  `no_decay_range` / `damage_power`, generator `power`) may quote the PS3 value: re-derive them
  from the 360 rows. Which disc is the later regulation is not known.
- **Unnamed 360 entries left**: 38 TPF (`_unknown/image/<hash>.tpf.dcx`, sizes 5-370 KB, often
  in identical pairs), 3 DRB menus (`_unknown/lang/<hash>.drb.dcx`) and 1 PNG. Not found
  under `/lang/<l>/menu/`, `nowload/`, `model/image/`, `image/` with the exe / Lua / named
  stems (`private/tmp/guess360d.py`).
- **Xenia re-checks of earlier emulator captures** (rows say "Xenia re-check pending"):
  `camera_follow.csv` `look_at_height`, `base_transform`, `pitch` (probe the AC+0x234 pitch
  update; its 360 address is still to find from the AC update `0x828bef18`), `follow_ease`,
  `dash_inv`, `side_moving`, `shake`, `eye_lift`. Pending 360 addresses: the per-id part
  getters behind `0x8246fbb0` (`ac_part_fields.csv`), the AC+0x1104 update gate, and the
  offset-row lerp. The camera-effects view builder is now traced: `CamFx_stateFollow`
  `0x82bfb238` eases the shown eye/look-at at `this+0x20`/`+0x30`, and `0x82bfb344` builds the
  view matrix from them. `tools/xenia-probe` hooks `0x82bfb338` and forces those vectors (live
  `eye_error_m=4.4e-7`; docs/xenia-probes.md "Generated caves"). All of these are reachable
  unattended in AC TEST (`ac_test_walk.txt` / `boost_vfx.txt`).
- **Animated map-aircraft camera target (`tools/xenia-probe`)**: `--look-at o9341` resolves the
  MSB placement (`0,0,0`), but m3120's bomber is TAE/ANI-animated (behavior `811` -> TAE
  `0x8c1` -> clip 221, speed 0.4, 1 km altitude) and its root route is far from that anchor.
  The camera override is verified, but a model-visible shot needs the runtime animation root
  (map object actor `+0xe4`/`+0xec`), not the static MSB translation.
- **Movies**: the 360 ships ASF `movie/jp/*.wmv` (WMV3 video, WMA2 / WMA Pro audio, see
  `formats.csv` `.wmv`); nothing decodes them in Rust. The boot intro now uses the FFmpeg cache
  (`tools/acvd-movies` -> `private/movies/`, played by `acvd-game::movie`); a pure-Rust VC-1
  decoder is still a large job, and the WMA Pro audio could reuse `acvd-formats::xma`'s WMA Pro
  core. The in-world `o0006` `signboardGrow` screens sample this player's runtime `movie` render
  target by name, so playing a movie there also needs the decoder. Untraced: the 360 flow past
  the offline CAUTION dialog's OK (main-menu NEW GAME / LOAD GAME lives in `title.drb`, not the
  press-start `gameboot.drb`), and the front-end BGM event (the `0x82800128` `env_bgm` hit in
  `private/xenia/TASK.jsonl` was not resolved to an id; the rewrite plays menu theme `grg`).
- **Mission bossfight vertical slice** (plan
  `.kilo/plans/1796349274915-mission-bossfight-vertical-slice.md`): **Phase 0 done** —
  `acvd-formats::mission` parses every VD `mission/chXXXX.xml` (151 missions / 164 variants
  emitted to `sheets/missions.csv`), `acvd-formats::evd` decodes the 0x68 header, 0x1c event
  records, 0x10 label records and trailing constant pool (`ch0101.evd` 10 events with entity
  ids 101001..101011; `common.evd` 3 events), `acvd-lua` undumps the ACV Lua 5.0
  little-endian variant and executes `script/enemy/e6010.lc` + `script/ch0101/ac_0301.lc`
  InitialSetup with a recording host, and `acvd-mission` is the headless skeleton. The EVD
  opcode stream is deferred to the plan's declarative fallback (`sheets/mission_steps.csv`);
  the API audit is `sheets/lua_api.csv`, the layout `sheets/evd_ops.csv`. Remaining: Phase 1a
  (`CombatantId`/NPC extraction), 1b (Lua host/file loader), 2 (presentation/audio), 3 (EVD
  executor + `MissionRuntime`), 4 (wire protocol).


- **Map ambient combat noise** done: placement-MSB `POINT_PARAM_ST` kind-1000 points now
  start looping positional `m%08d` events from the mission `<MapSe>` project
  (`acvd-game::sound::ambient_map`, `acvd-game::map::ambient_points`, `msb::Point::ambient`,
  see Done). Remaining: m00002011 exists only in projects 109/330/331/353/361 and
  m00004404 in none, so those authored points are silent; box-shape (kind 5) points play as
  point emitters because the 360's box branch only changes the FMOD area attributes.
- **COM / operator voice follow-ups** (`acvd-game::voice`, `garage`, `sheets/voice.csv`): the
  slider walks OFF, the on-disc Type 1..5 packs (`acv2_voice_com_00..04.fev`), then any user
  packs saved from Options > Sound > `+ ADD CUSTOM COM VOICE` (modal pack name + one
  .mp3/.wav/.ogg/.flac per callout, `custom_voices.json`, paint-style unsaved-exit prompt).
  Type 6..18 remain DLC (`com_05..17`, `dlc_sound:/%s_com_%02d.fev` `0x82001f94`) and need the
  DLC mount. The callout set is the
  reliable combat subset (energy/AP thresholds, scan/combat mode, AC disabled, beginning
  operation); the mission-only lines (beacon, objective, enemy AC weight class, operation
  pattern) need the mission/AI message dispatcher. x360dis confirms the sound path:
  `0x824492c0` computes `(base + 0x493e0) * 100 + voice offset`, `0x82449518` picks the base
  from a four-entry play-obj table and the offset from the sound-map row, and the sound
  singleton hands its `+0x94cb4` table to `0x82448fb8` at `0x82ad0764`. The AI-manager path
  fills them from scene data (`0x827e8d20` reads `[this+0x320]+0x2ea70`), so they are not
  hard-coded in the wrapper. AC TEST still did not fire `0x82449518` / `0x824493d0`
  (`private/xenia/voice_en.jsonl`) or `0x82448fb8` (new `private/xenia/voice_bases.jsonl`,
  empty), so offsets 38..44 remain the FEV event order rather than a live hit; the FEV also has
  `20211` and `20301..20305` past the 44 message events (fevdump). The sound-map rows are
  `lang/en/text/ai/aisys.tsmap`, not `param/aisys.bin`. Voice currently rides the SFX
  bus; a dedicated Voice Volume slider (the 360 `@VoiceVolumeSl`/`@VoiceVolumeValue` strings,
  `0x8204c8c4`/`0x8204c8d4`) is not exposed yet. Fired callouts now draw the retail
  `MissionText` subtitle window (`acvd-game::subtitle`, `sortie.drb` dialog 44 at
  `0x82519228`): every `ComLine` resolves its offset through `voice::text_id` to
  `lang/en/text/ai/aisys.fmg` and shows the line for the FSB clip length (`Cues::com_voice_seconds`).
