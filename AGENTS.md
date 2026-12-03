# ACVD Rust Rewrite — Agent Reference & Tool Manual

Source-only Rust/Bevy 0.19 clean-room reconstruction of *Armored Core: Verdict Day* (Xbox 360, title `4E4D0864`, `default.xex` -> `private/x360/vd/ACV2.pe`, image base `0x82000000`, `file_offset = addr - 0x82000000`). `README.md` covers the legal boundary and the sheet pipeline in full.

- **Open work:** `docs/open.md` — the task list, and the file the next chat reads first.
- **Finished work:** `docs/archive.md` — completed tasks with their findings.
- This file is the single source of truth for invariants, layout, and tooling. Do not copy it into a second rules file; point at it instead.

## Working Style

- **One task per chat.** Pick one item from `docs/open.md`, finish it, then before the chat ends update that file with the findings (status, 360 addresses, file layouts, dead ends) and move the finished task to `docs/archive.md` with a one-line summary. The next chat starts from `docs/open.md`, not from chat history.
- **Commit and push at the end of every task, but only if the change does not risk breaking previously working systems**: after updating `docs/open.md`/`docs/archive.md` with the build and tests passing, stage only the files this task touched (other chats may be editing in parallel), one commit describing the task, then `git pull --rebase` and `git push`. If tests, audit, or a manual smoke check expose risk to existing systems, leave the work uncommitted and record the risk in `docs/open.md`. The GitHub repo is public: never `git add -f` or commit anything under the gitignored disc-derived paths (`armoredcoredumps/`, `ACVD Unbound/`, `private/`, `external/`, `crates/acvd-data/src/generated/`, `settings.json`).
- Spreadsheet-first: game facts live in `sheets/*.csv`, each row with its evidence (360 address, disc file, or breakpoint). Code reads sheets or generated data; don't hard-code constants without a sheet row or a comment citing the 360 address.
- Static RE uses the Xbox 360 build (see `.cursor/rules/decompile-view.mdc`). Runtime questions on the 360 ("does this path fire?") go to the project's Xenia probes (`tools/xenia/run.ps1`, full guide in `docs/xenia-probes.md`); runtime tracing on the rewrite goes to Rust scene probes first (see `.cursor/rules/rust-probing.mdc`: `--shot` + `SHOT` telemetry and headless Bevy `World` / disc-asset tests). The PS3 executable is never read or cited.
- **Never place effects from screenshots.** Light shafts, beams, lens flares, and any world-space effect must be traced from the 360 build, not back-projected from a screenshot pixel: one view leaves the depth unknown, so the object lands at the wrong spot from every other angle. Trace the count and positions with `acvd-index q` xrefs first, then `py tools\x360dis\x360dis.py --func <addr>` (`tools/x360dis/ppc_vmx128.py` decodes Xenon VMX128 that Ghidra cannot), then a Xenia probe only for runtime values. Screenshots are the final appearance check (`tools\shot-check.ps1` / `acvd-shot diff`), never the source of a placement.
- Before any `cargo` command, set `CARGO_TARGET_DIR` (see `.cursor/rules/cargo-target.mdc`).

## Hard Invariants (NEVER Violate)

1. **Xbox 360 ONLY**: Never read, run, or cite PS3 / RPCS3 / `EBOOT` / `TOC` / `01.02` / `FUN_00..` / `FUN_01..`. `acvd-sheets preflight` & `acvd-index audit` fail on PS3 citations. `ACVD Unbound/` (old PS3 dump) is no longer read.
2. **Public Repo Legal Boundary**: NEVER `git add -f` or commit anything in `armoredcoredumps/`, `ACVD Unbound/`, `private/`, `external/`, `crates/acvd-data/src/generated/`, or `settings.json`.
3. **Spreadsheet-First**: Never edit `crates/acvd-data/src/generated/` directly. Add verified game facts + 360 evidence to `sheets/*.csv` and run `acvd-sheets all`. Don't hard-code game constants without a sheet row or 360 address comment.
4. **Cargo Target Dir**: Before ANY `cargo` command in a shell session, run:
   `$env:CARGO_TARGET_DIR = "$PWD\target"; $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"`
   (Workspace `[profile.dev]` already has `opt-level = 1` + optimized `acvd-formats`/`acvd-render`, running ~120 fps in debug.)
5. **Token Hygiene**: NEVER read `docs/open.md`, `docs/archive.md`, `sheets/*.csv`, or `.jsonl` logs in full. Always grep/filter with `Select-String`, `acvd-index q`, or PowerShell slices. Use `--message-format=short` on `cargo check` and filter `cargo test -p <crate> -- <filter>`.
6. **Coordinates & Endianness**: All 360 disc formats are **big-endian**. FLVER is left-handed CW; `acvd-render` mirrors X (`[-x, y, z]`) into Bevy right-handed CCW. FLVER semantic 6 (`TangentS8`) stores bitangent `+dP/dv` with `w = ±1`; all normal maps use `flip_normal_map_y: false`.
7. **UI Sliders**: Any slider/gauge/stepper must support hover-to-scroll (`garage::wheel_step_direction` / `UiAction::wheel_adjust()`) and set `state.wheel_consumed = true` so the 3D garage camera never zooms.
8. **Task End**: Update `docs/open.md` + `docs/archive.md` (and `sheets/systems.csv` if system status changed), run tests + `acvd-index audit`, stage ONLY touched files, commit, `git pull --rebase`, `git push`.
9. **Never Delete Through Junctions/Reparse Points**: Before ANY destructive removal (`git worktree remove`, `Remove-Item -Recurse`, `rm -rf`, cleaning a shared path), enumerate reparse points first and stop if any resolve outside the target: `Get-ChildItem -LiteralPath <path> -Recurse -Force -Attributes ReparsePoint`. A worktree must never contain junctions into `armoredcoredumps/`, `private/`, `external/`, or `crates/acvd-data/src/generated/`; if one exists, unlink only the junction (e.g. `cmd /c rmdir <link>`) and verify the real target is untouched. Deleting through a junction already destroyed the 360 ISO once and was unrecoverable — check first, every time.
10. **Symbol Ledger**: Whenever you definitively identify a `FUN_82XXXXXX` function's role, rename it in Ghidra (`& $g rename FUN_82xxxxxx Name`) or append `addr,name,summary,evidence` to `sheets/symbols.csv`, so future sessions never re-decompile it. Check `acvd-index q name` and `sheets/symbols.csv` before decompiling a function whose role is not already recorded.

## Workspace Map

- `crates/acvd-formats`: Big-endian disc readers (`xdvdfs`, `bhd5`, `bnd3`, `dcx` DFLT+EDGE, `vfs::Disc` w/ `path|entry` + 192MiB LRU, `flver`, `tpf`+Xenos untile/DXN/CTX1/HT-BC3, `param`/`paramdef`/`layout`, `acv_parts`, `accolor`, `ani`, `tae`, `dbp`, `drb`, `env`, `ffx`, `fmg`, `ccm`/`fontdef`, `fsb`/`fev`/`xma`, `hmd`, `jcon`, `mlb`, `msb`, `nav` HNAV+HTR).
- `crates/acvd-data`: Generated structs/statics from `sheets/` + disc (`src/generated/` gitignored). O(1) `OnceLock` lookup helpers (`ac_part`, `part_field`, `ac_state`, `tuning`, `model`, `textures_named`, `assets_in`).
- `crates/acvd-render`: Disc -> Bevy meshes/textures (`Packs`, `FlverCache`, `menu`, `text` bicubic CCM, `ui_kit` `AcvdUiKit`, `app` orbit/`--shot`).
- `crates/acvd-viewer`: FLVER model browser (`acvd-viewer`, plus `acvd-menu` for DRB menu/HUD layouts).
- `crates/acvd-game`: Full runtime (`garage`, `garage_assemble`, `assemble`, `paint`, `decal`, `pose`, `boost`, `hanger`, `bay`, `control`, `collision`, `fcs`, `scan`, `weapons`, `damage`, `targets`, `ai`, `map`, `env`, `blur`, `lens_flare`, `debris`, `sfx`, `sound`, `hud`, `pause`, `settings`).
- `tools/acvd-sheets`: `extract` -> `preflight` -> `gen` (`all` runs all 3; `dump <asset>` extracts to `private/dump/`).
- `tools/acvd-index`: Static fact index over `ACV2.pe` (`build` -> `private/index/*.csv`, `q ...`, `audit` -> `private/index/audit.md`).
- `tools/acvd-shot`: Numeric screenshot comparison (`diff <ref.png> <cand.png>`): resizes onto the reference canvas, optional translation search, per-tile tone/edge metrics, writes `_diff.png` / `_side.png` / `_compare.json`, exits 1 on threshold miss.
- `tools/x360dis`: Xenon/VMX128 disassembler straight from the disc image (`py tools\x360dis\x360dis.py --func 0xADDR [--refs|--trace|--stats]`); `ppc_vmx128.py` + `vmx128.txt` decode the VMX128 encodings Ghidra drops.
- `tools/ghidra`: Ghidra scripts (`X360Pdata.java`, `DecompileRefs.java`, `X360Vmx128.java` — annotates VMX128 words with correct text + constant-pool xrefs, `--fix` restores 4-byte alignment in desynced functions).
- `tools/xenia`: The project's Xenia Canary fork (`acvd-probe.patch`, built into `external/xenia-canary`): `setup.ps1` builds it, `run.ps1` boots the 360 disc and logs probe hits.
- `sheets/`: Committed source-of-truth CSVs (`systems.csv` = per-system status).
- `private/`: Gitignored: disc-derived data, Ghidra projects, `x360/vd/ACV2.pe`, `lua360/` (decompiled scripts), `tmp/` (RE helper scripts, debug shots).
- `armoredcoredumps/`: The disc images (gitignored); every tool reads the 360 ISO in it.

## Commands

```powershell
$env:CARGO_TARGET_DIR = "$PWD\target"; $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo run --release -p acvd-sheets -- all          # after editing sheets
cargo run -p acvd-game -- [design id] [--shot private\shots\x.png --wait 2] [--water <y>] [--hold w,shift]
cargo run -p acvd-viewer -- [model name]
cargo run -p acvd-viewer --bin acvd-menu -- [layout] [dialog] # DRB menu/HUD layouts
cargo run -p acvd-shot -- diff private\xenia\shots\ac_test_start.png private\shots\x.png
.\tools\shot-check.ps1 -Ref private\xenia\shots\ac_test_start.png -Shot private\shots\x.png -GameArgs '--map','m4000'
.\demo.bat                               # manual-test menu: rebuilds, then launches a scenario
```

`acvd-game` flags and controls are documented at the top of `crates/acvd-game/src/main.rs`.
Verify visual changes with `--shot`; compare it against the 360 guest shot with `acvd-shot diff`
(or `tools\shot-check.ps1`, which runs both) instead of eyeballing. Screenshots are the final
appearance check: numeric values still come from `sheets/*.csv` / `acvd-index`, and UI/menu ground
truth is the DRB + TPF assets rendered by `acvd-menu`.

## Tool Playbook (ALWAYS Run Existing Tools — Never Guess Offsets)

### 1. Static RE: Fact Index FIRST (instant, tiny output)
```powershell
$x = "target\release\acvd-index.exe"   # build: cargo build --release -p acvd-index
& $x q func 0x82821af0                 # function bounds containing ADDR
& $x q callers 0x82821af0              # direct calls, vtable slots, const refs
& $x q callees 0x82821af0              # outgoing calls from FUNC
& $x q field 0x284 [FUNC]              # struct reads/writes at +0x284
& $x q const 0x82004408 [FUNC]         # address or ASCII string refs (q const kosi)
& $x q imm 0x38 [FUNC]                 # immediate li/cmpwi/cmplwi
& $x q slot 0x820958d0 0x4c            # read 360 word at TABLE+OFF
& $x q vcall 0xd0 [FUNC]               # virtual calls to slot +0xd0
& $x q switch FUNC|SITE                # jump tables & cases
& $x q name EyeDist                    # search PARAMDEF / .dbp / Lua param names
& $x audit                             # REQUIRED after editing sheets/*.csv
```

Always pass `--limit 40` on broad queries to save context.

### 2. Decompile / Disassemble (sub-second via resident ghidra-cli)
```powershell
$g = "$PWD\external\ghidra-cli\ghidra.exe"
& $g status
# If stopped, NEVER run `& $g start` inline (it hangs stdout). Always detach:
Start-Process $g start -WindowStyle Hidden -RedirectStandardOutput private\tmp\bridge.out -RedirectStandardError private\tmp\bridge.err
& $g decompile 0x82bf7878              # or by renamed symbol
& $g x-ref to 0x8285cf68
& $g rename FUN_82bf7878 CamFx_sideMoving
# Stop bridge before any headless Ghidra script: `& $g stop`
```

- **VMX128 / "bad instruction data"**: Ghidra fails on VMX128. Immediately use `py tools\x360dis\x360dis.py --func 0xADDR [--refs|--trace|--stats]` (decoder: `tools\x360dis\ppc_vmx128.py`, table `vmx128.txt`); `--range LO HI` for arbitrary spans. `vmx128.txt` is generated from Xenia's `ppc-instructions.xml` by `tools\x360dis\gen_vmx128_table.py` and reproduces its LookupOpcode group order (primary 4/5/6 mix Altivec, VMX128 and VX128-only forms). Ghidra itself cannot be taught VMX128 with a language: SLEIGH token fields are one contiguous bit range (`slghparse.y` `fielddef`), while VMX128 scatters v0-v127 across the Altivec XO field. Use `& $g script run tools\ghidra\X360Vmx128.java -- tools\x360dis\vmx128.txt <func...> [--fix]` to write the correct text as comments and create READ/WRITE refs for `lv*128`/`st*128` constant pools (`--dump-refs` shows the `lis/addi` chain; refs are only made when the chain is lis-derived and Ghidra's scalar disassembly is 4-byte aligned). **VMX128 is therefore a static-decode problem, never a reason to probe**: `x360dis` recovers the vector instruction stream and (with `--refs`) its `lis/addi` float/vector constants. What it cannot give is p-code or the live result, so reserve Xenia for "which branch ran / what value came out", not "what does this VMX code do".
- **Xenos shaders** (`.vpo`/`.fpo`): Extract with `cargo run --release -q -p acvd-formats --example discls -- --members shader/flver_shader.bnd private\tmp\flvsh`, disassemble with `py private\tmp\xenosdis.py <file>`.
- **Decompiled Lua 5.0**: Already in `private\lua360\` (Select-String there; rebuild via `.\tools\decompile-lua.ps1`).

### 3. Xenia Probe Policy: Static-First, Xenia-Last (Hard Rule)

Xenia runs take 2+ minutes and share a single global emulator process/patch directory. **Do NOT default to launching Xenia when static analysis or local `acvd-game` runs can answer the question.** Always follow this strict 3-tier hierarchy:

1. **Tier 1 — Static Disc & Binary Analysis FIRST (~1 second):**
   - Before considering Xenia, query disc assets (`acvd-formats`, `PARAM`, `FLVER`, `TAE`, `ANI`, `MSB`, `MTD`) and static 360 code/data (`acvd-index`, `tools/x360dis/x360dis.py`, `ppc_vmx128.py`, and direct `ACV2.pe` `.rdata`/`.data` reads).
   - If a constant sits in `.bss`, check its static initializer via `acvd-index q const <addr>` / `q callers` and `x360dis` first.
   - **If a constant, formula, dummy rule, or state machine is determinable from `ACV2.pe` or disc files, launching Xenia is FORBIDDEN.**
2. **Tier 2 — Existing Captures & Local `acvd-game --shot` SECOND (~2 seconds):**
   - Check `private/xenia/` and `docs/xenia-probes.md` first to see if a probe log or 360 reference shot already exists.
   - Use `cargo test` and `acvd-game --shot` for fast local visual/simulation verification.
3. **Tier 3 — Live Xenia Probe LAST (Circuit-Breaker Rules):**
   - Launch Xenia (`tools/xenia-probe/` or `tools/xenia/run.ps1`) **ONLY** when:
     a) A runtime value cannot be resolved statically from `ACV2.pe` + disc files after checking with `acvd-index` and `x360dis`, OR
     b) The user explicitly asks for a new live Xenia capture.
   - **Hard cap: Maximum 1 Xenia run per task** unless the user explicitly approves another run.
   - **No Xenia debugging loops:** If a Xenia run crashes, times out, misses the camera target, or fails a hook, **DO NOT immediately re-run Xenia or invent new hooks/scans in a loop.** Stop, fall back to static `x360dis`/`acvd-index` analysis, or ask the user.
   - **Strictly forbidden in Xenia tooling:** OpenCV (`cv2`) / screenshot pixel-scraping for menu navigation, full-RAM float scans, or running `xenia_canary.exe` while another instance is already running.

### 4. Runtime Truth on 360: Unattended Xenia Probes

Use ONLY when static RE cannot determine live runtime state: which branch actually executed, the value after the whole pipeline, measured units, call frequency, or what was uploaded that frame. **VMX128 and "Ghidra has no p-code for this" are not such cases** — decode with `x360dis` / `X360Vmx128.java` first (step 2), and probe only to confirm the live value. In practice: static answers "what does this code do", a probe answers "did it run and what came out".

Write the probe list to `private\xenia\TASK.txt` (1 probe per PC, gate sortie probes on `env_bgm`):

```
0x82800128 env_bgm max=1 r4
0x82822ea0 my_probe max=40 every=2 after=env_bgm r3 f1 [r3+0x88]:f32 [[r3+0x4]+0x1bc]:u32
```

Types: `u8 u16 u32 s8 s16 s32 f32 f64` (big-endian; NO VMX register reads). PPC ABI: r3=this/arg0, r4..r10=args, lr=caller.

Run unattended (takes ~150–200 s; never run two Xenia instances at once):

```powershell
.\tools\xenia\run.ps1 private\xenia\TASK.txt -Recipe tools\xenia\recipes\ac_test.txt
```

Recipes in `tools\xenia\recipes\`: `ac_test.txt`, `ac_test_walk.txt`, `boost_vfx.txt`, `boost_glide.txt`, `en_drain.txt`, `quick_boost.txt`, `wall_kick.txt`. For custom actions, write a small recipe starting with `run ac_test.txt`.

Filter `private\xenia\TASK.jsonl` with PowerShell (`ConvertFrom-Json | Select-Object -First 20`), never dump huge logs raw. Cite the probe file in `sheets/*.csv`.

### 5. Rust Rewrite Probing & Verification

Headless tests (fastest, works even while `acvd-game.exe` is open):

```
cargo test -p acvd-game -- <test_name> --nocapture
```

Live scene telemetry + shot:

```
cargo run -p acvd-game -- [design_id] --shot private\shots\x.png --wait 2 [--hold w,shift] [--hold-delay 1.0] [--garage] [--garage-screen <top|assemble|paint|decals|emblem|view|options>] [--view-action <walk|boost|r_arm|r_bay|shoulder>] [--map m4000] [--test actest2] [--burst 4]
```

Filter `SHOT` / `PERF` lines from stderr to inspect exact live entity states/timers/FPS.

Sheets rebuild (after editing `sheets/*.csv`):

```
cargo run --release -p acvd-sheets -- all
```

### Autonomous Subsystem Parity Sweep (Flash-Safe)

- **One live combat struct per session:** When wiring real gameplay fields (`weapons/bullets`, `camera/motion`), resolve **one struct per session** (e.g. `BulletExplosionSt` alone, or the `BullethitParamSt` AC/shield/building columns alone). There is no fields-per-session quota; never batch multiple live combat structs or trade correctness for a high close count. Multi-struct batching is reserved strictly for unbuilt menu / World-Mode / orphan sweeps.
- **Whole-struct batches (unbuilt systems only):** Run `py tools\param_coverage.py --next <subsystem>`; it returns every `UNWIRED` field of one struct (up to 20). Resolve that whole struct in one chat session instead of sampling fields across structs.
- **Table-level orphan sweep:** `py tools\param_coverage.py --orphans` checks every `*_FILES` table against the four `paramlist.xml` Bin lists, regulation `1.00..1.20`, Lua, and `ACV2.pe` ASCII/UTF-16 path/hash/type strings; `--orphan-apply` bulk-adds the `UNWIRED` fields of a 0-hit table to `sheets/param_ignore.csv` with `kind=dead` and the table proof. `lang/*` tables stay for review because the localization loader is not one of those lists.
- **`dead` vs `deferred`:** `sheets/param_ignore.csv` is `struct,field,kind,reason,evidence`; `kind` is strictly `dead` (proven 0 runtime consumers in `ACV2.pe`: orphaned AC4A/debug tables, unused padding, or already derived into a wired field) or `deferred` (a REAL 360 system whose entire scene/mode does not exist in the rewrite yet: World Mode `GrowParts*`, Shop, Emblem Editor, Movie player, Operator UI, Options-only density). If a system already exists in `acvd-sim`/`acvd-game` (missiles, explosions, bullets, AC/shield/building hit FX, movement, camera), its live 360 fields MUST be wired — never marked `dead` or `deferred`.
- **Terminal-Consumer Rule:** Never assume what a parameter, offset, or register float (`f1`) means at a call site — always trace into callees via `acvd-index` + `tools/x360dis` until citing the terminal arithmetic, comparison, or struct-field write.
- **Close each field cleanly:** Either wire it into `acvd-sim`/`acvd-game` with a deterministic `cargo test` citing the 360 address, OR add one row to `sheets/param_ignore.csv` with the correct `kind` and the 360 address proof. Live combat fields do not qualify for either ignore kind.
- **Feed the flywheel:** Append any newly named functions to `sheets/symbols.csv`, run `py tools\sync_symbols.py --apply` (if Ghidra is up), and re-run `py tools\param_coverage.py` to verify the gap count dropped.

### Anti-Loop & Local Verification Discipline (Hard Rule)

1. **Deterministic `cargo test` FIRST, `--shot` LAST:**
   - **NEVER** use repeated `acvd-game --shot --wait <secs>` trial-and-error runs to debug state machines, animation frame counts, TAE/ANI event timing, or FFX spawning.
   - Always test and debug tick progression, phase transitions, and event triggers in a fast deterministic `cargo test` unit test first (<1 s).
   - Reserve `--shot` strictly for **final visual confirmation** (hard cap: **max 2 `--shot` captures per task**; no `--wait` sweeps).

2. **Read Definitions Before Guessing Logs:**
   - Never guess what a printed enum discriminant, phase index, or bitflag means across runs — read its exact `enum`/`struct` definition in source first.

3. **No Throwaway CLI Hacks or Cache-Busting Rebuilds:**
   - Do not add temporary timing/reset CLI flags (`--*-reset`, etc.) to `main.rs` just to catch a screenshot frame.
   - **NEVER** add `bevy/debug` (or alter `bevy` features in `Cargo.toml`) to debug a panic — that invalidates the Cargo cache and triggers a 6-minute full Bevy rebuild. Inspect the source directly, run with `RUST_BACKTRACE=1`, and use `.try_despawn()` / `commands.get_entity()` on shared/networked entities.

4. **2-Attempt Circuit-Breaker:**
   - If the same bug, timing mismatch, or probe failure is not solved after **2 focused attempts**, **STOP immediately** and report the exact blocker and next hypothesis in <5 lines instead of looping for 20+ minutes.
