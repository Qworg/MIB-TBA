# MIB-TBA runbook

How to build, test, validate, run, and regenerate the `tba` game pack — the
[Builder Academy](https://github.com/tbamud/tbamud) (CircleMUD / tbaMUD) world
and its Diku rules, running on the MIB engine.

The pack's specification is [`docs/03-tba-pack.md`](03-tba-pack.md); the
converter design is [`docs/05-converter.md`](05-converter.md). This runbook is
the operational companion.

---

## 1. What this repository is

This repository **is** the pack directory MIB loads. Its root holds
`pack.toml`, the `content/` sections, and `code/` (the `mib-tba` crate). MIB is
the shell (rooms, movement, bridge, networking, persistence); this is one game
built on it. MIB does **not** depend on this repository; a MIB operator chooses
which game to run.

Two halves live side by side:

| Half | Location | Owner |
|---|---|---|
| Engine | `../MIB` (sibling checkout) | MIB |
| Game | this repository | MIB-TBA |

`Cargo.toml` consumes the MIB crates as **path dependencies**, so both
checkouts must be present:

```text
~/Development/MIB        the engine
~/Development/MIB-TBA    this game
```

Uncommitted engine work is picked up at build time. If MIB is mid-change and
does not build, this will not either.

### Prerequisites

- Rust (this workspace is `edition = 2024`, `rust-version = 1.96.0`); see the
  engine's `rust-toolchain.toml` for the pinned toolchain.
- The sibling `MIB` checkout.
- For **regenerating** the world only: a tbaMUD source checkout (default
  `/home/qworg/Development/tbamud`).

---

## 2. Build and test

```sh
cd MIB-TBA

cargo build -p mib-tba              # the game runtime
cargo build -p tbaport             # the converter (build-time tool)

cargo test -p mib-tba              # unit + combat/death/equipment/shops/spells/rewards/DG/pack
cargo test -p dg-vm                # the DG interpreter and corpus smoke
cargo test -p tbaport              # parsers, determinism, full-conversion validation
```

`cargo test -p mib-tba --test pack` is the pack contract test: it loads
`content/` through the real `stdlib + tba` registry, boots the world, and
asserts the pinned counts (189 areas / 12,700 rooms / 3,705 NPCs / 4,766 items /
327 shops), that `tba.3001` is the start room, and that `TbaModule::install`
populates `TbaContent`.

Lint/format gates (the workspace denies `unwrap_used`/`expect_used` and
`unsafe_code`):

```sh
cargo clippy -p mib-tba --lib --tests
cargo clippy -p dg-vm --all-targets
cargo clippy -p tbaport --all-targets
cargo fmt --all -- --check
```

All of the above run in CI on every push and pull request
(`.github/workflows/ci.yml`): it checks out the MIB engine and tbaMUD as
siblings of this repository, then runs fmt, clippy with `-D warnings`, all
three test suites (the DG VM suite runs the 1,461-record corpus smoke, and the
converter suite includes the full-conversion registry validation), and
`validate-packs`.

---

## 3. Validate the pack (offline, no database)

The game's own binary can validate `content/` without starting the bridge,
telnet, the gateway, or the AI provider:

```sh
cargo run -p mib-tba -- validate-packs
# OK   stdlib
# OK   tba
# 2 pack(s) validated
```

Exit code is non-zero on any load or validation error. This is the CI gate to
run after any content or schema change.

### Offline operator subcommands

`mib-tba` also mirrors the engine's offline surface as thin wrappers over
`mib_host`, so a MIB-TBA deployment is migrated, backed up and restored with the
game binary. None of these start the bridge, telnet, gateway or AI provider:

```text
mib-tba migrate
mib-tba snapshot --now
mib-tba backup run | list | prune [--dry-run]
mib-tba restore-test [ID] [--from DIR] [--boot]
mib-tba wal-sync | wal-status
mib-tba restore-base [ID] [--from DIR] --into DIR [--to-time TS] [--to-lsn LSN]
```

`--config`/`--packs` stay global (they may appear before or after the command).
The semantics and failure modes are the engine's `mib-host` surface (D-35);
`restore-test --boot` and `[persist.backup] verify_boot` still fail loudly as
unimplemented rather than silently skipping the check. `restore-test` and
`restore-base` take the manifest id positionally (or as `--id`, the
`mib-server` spelling).

---

## 4. Run the game server

This repository ships its own server so the operator selects the game by
running it (MIB's own `mib-server` links `stdlib + classic-rpg` only).

```sh
cargo run --release -p mib-tba -- --config deploy/tba.toml
```

Binary flags:

```text
mib-tba [--config FILE] [--packs DIR]... [run|validate-packs|migrate|backup ...]
```

- `--config FILE` — a MIB TOML config (see the engine's
  [`docs/config-reference.md`](../MIB/docs/config-reference.md)).
- `--packs DIR` — repeatable; overrides the default pack roots.
- `run` (default) — boot the full server: bridge, telnet, gateway, persistence.
- `validate-packs` — offline pack validation only.

**Default pack roots** when neither `--packs` nor a config overrides them:

```text
<MIB>/packs/stdlib     the engine's genre-agnostic base layer
<this repo>            the tba pack root (pack.toml lives here)
```

A full `run` is the engine's normal boot path: it needs whatever MIB needs
(database for persistence, an AI provider for dialogue, telnet/gateway config).
See the engine runbook [`../MIB/docs/runbook.md`](../MIB/docs/runbook.md). Use
`validate-packs` when you only want to check content.

Shut down cleanly with `SIGINT`/`SIGTERM`; the engine flushes persistence on the
way out.

---

## 5. Regenerate the world (converter)

`tbaport` reads tbaMUD world files and emits schema-exact MIB pack YAML plus a
machine-readable drop report. It depends on the schema crates (`mib-stdlib`,
`mib-tba`) and serialises their real types, so the output cannot drift from the
schemas by hand.

```sh
# Full world, staged (never writes content/ directly), with the committed report:
cargo run -p tbaport -- convert \
  --source /home/qworg/Development/tbamud \
  --out target/tbaport/content \
  --report reports/drop-report.json

# A single zone (fast iteration), or a parse-only report:
cargo run -p tbaport -- convert --source ../tbamud --out target/tbaport/z30 --only 30
cargo run -p tbaport -- convert --source ../tbamud --validate-only

# Regenerate the DG trigger triage (issue #15):
cargo run -p tbaport -- triage --source ../tbamud --out reports/trigger-triage.json

# Pick the room new characters spawn in (Circle CONFIG_MORTAL_START):
cargo run -p tbaport -- convert --source ../tbamud --out target/tbaport/content --start-room 3001
```

The committed drop report lives at **`reports/drop-report.json`** with a
human-readable **`reports/drop-report.summary.md`** beside it (the same run
writes both). Both are deterministic and diffable: every vector is sorted, and
the summary groups the surviving drops by reason. The report's totals are now
189 zones / 12,700 rooms / 3,705 NPCs / 4,765 source items / 18,513 zone
commands, with 0 deferred, 15 dangling and 3,094 unmapped records. The trigger
corpus is analysed in place with `dg_vm::analyze` (`trigger_coverage`): lines by
class, the control and statement histograms, `wait` forms, script commands, the
structural errors and the mob-command coverage ("Supported words: 55;
unsupported words: 81"; a word counts as supported when it is a prefix of a
command name, which is how the NPC interpreter resolves abbreviations).
`docs/05-converter.md` §8 is the narrative disposition
table.

CLI:

```text
tbaport convert --source DIR [--out DIR] [--report FILE] [--only ZONE] [--start-room VNUM] [--validate-only]
tbaport triage  --source DIR [--out FILE] [--only ZONE]

--source DIR       tbaMUD checkout root (must contain lib/world)
--out DIR|FILE     convert: staging output directory      [default: target/tbaport/content]
                   triage:  JSON output path               [default: reports/trigger-triage.json]
--report FILE      drop-report path              [default: target/tbaport/drop-report.json]
--only ZONE        convert a single zone
--start-room VNUM  tag this room vnum as `start_room`  [default: 3001]
--validate-only    parse/map and write the report, but emit no YAML
```

The converter is **deterministic** — sorted zone/vnum iteration; converting the
same source twice is byte-identical. It reports (rather than silently drops)
every source feature with no schema home, with reason codes such as
`dangling_door_key`, `dangling_shop_produce`, and `trigger_attach_type_mismatch`.

`cargo test -p tbaport` includes a test that converts all 189 zones and loads
the result through the real `stdlib + tba` registry, asserting `validate_all` is
clean. Treat a failure there as a release blocker.

### Swapping a regenerated world into `content/`

`content/` mixes converted world data with hand-authored game rules. A swap
must replace the converted files and preserve the hand-authored ones.

| Converted (regenerate) | Hand-authored (preserve) |
|---|---|
| `stdlib.areas.yaml` | `tba.classes.yaml` |
| `stdlib.rooms.<zone>.yaml` (one shard per zone) | `tba.spells.yaml` |
| `stdlib.npcs.yaml` | `stdlib.verbs.yaml` |
| `stdlib.items.yaml` | `stdlib.credits.yaml` |
| | `stdlib.boards.yaml` |
| | `stdlib.time.yaml` |
| | `stdlib.weather.yaml` |
| `stdlib.quests.yaml` | |
| `stdlib.help.yaml` | |
| `tba.zones.yaml` | |
| `tba.npc_stats.yaml` | |
| `tba.items.yaml` | |
| `tba.shops.yaml` | |
| `tba.socials.yaml` | |
| `tba.triggers.<zone>.yaml` (one shard per zone) | |

Procedure:

1. Convert to a staging dir with the desired `--start-room` (and
   `--report reports/drop-report.json` to refresh the committed report).
2. Remove the old `content/stdlib.rooms.yaml` and copy the converted files over
   `content/` (the room shards **replace** the single file; keeping both would
   make the engine report a duplicate key).
3. Leave the four hand-authored files untouched.
4. Update the pinned counts in `code/tests/pack.rs` if the world changed.
5. Run: `cargo test -p tbaport && cargo test -p mib-tba && cargo run -p mib-tba -- validate-packs`.

The converter always emits a synthetic `tba_gold` prototype (kind `money`) into
`stdlib.items`/`tba.items`; it backs the death-penalty gold drop and is the
reason the item count is one higher than the source object count.

---

## 6. Runtime systems (what runs when)

| System | Schedule | Notes |
|---|---|---|
| `zone_reset_system` | `FixedUpdate` | Ages zones; runs the `M/O/G/E/P/D/R` interpreter when `lifespan_mins` elapses. `when_desert` checks player occupancy by room `num` in `[bot, top]`. |
| `tick_item_timers`, `conditions::hourly_conditions`, `apply_night_darkness` | `FixedUpdate` | Read the engine's D-42 world clock (`TimeOfDay`), which `StdlibPlugin` derives from the wall-anchored `WorldClock` at the cadence `content/stdlib.time.yaml` authors (Circle's 75 real s per MUD hour, so `seconds_per_real_second: 48`). `TbaHourTicker` turns the clock into whole MUD hours for item decay and `ConditionsTicker` for hunger/thirst/drunkenness (`point_update`, `limits.c:385`); `apply_night_darkness` mirrors Circle's `room_is_dark` onto authored `outdoor` rooms' runtime `RoomState.flags[Dark]` using the `Night` phase (hours 22..=4), and never touches an authored `dark` room. The clock is a pure function of wall time, so a restart resumes at the correct in-world instant. |
| `auto_engage_system`, `npc_combatant_system`, `helper_system`, `pursuit_system` | `FixedUpdate` | Room-local aggro; alignment ±350 gating; Memory/Sentinel/StayZone/Helper. The room's `Occupants` relationship is current by construction. A player the observer cannot perceive through the engine `Concealment`/`Perception` seam (fed by the pack's `TbaHidden`/`TbaSneaking` sync; see §8) is skipped (`CAN_SEE`-style stealth). |
| `ensure_mailboxes`, `seed_player_mail` | `Update`, `BridgeSet::Game` (after `route_commands`) | The stdlib router owns the whole `mail` command family (`mail`, `mail read/delete/send/compose`). The pack only attaches a `Mailbox` to every live player and applies the `stdlib.mail` seed messages once at character creation. |
| (stdlib) `board` / `boardread` / `boardwrite` / `boardremove` | `Update`, `BridgeSet::Game` (stdlib router) | Circle's bulletin boards are the **stdlib** command surface over `BoardPosts` now: `board`, `board read <n>`, `board write <subject> = <body>`, `board remove <n>`, plus `look <board>`. `stdlib.boards.yaml` maps the seven Circle board vnums; the pack ships no board code. |
| `handle_bank_commands`, `ensure_bank_account` | `Update`, `BridgeSet::Game` | The bank/ATM `balance`/`deposit`/`withdraw` over the stdlib `Wallet` + `BankAccount` (one `tba_bank` id). The bank is an **item** in the nine Circle bank vnums, so the item gate is the pack's; the ledger and checked arithmetic are stdlib. |
| `petshop_system` | `Update`, `BridgeSet::Game` | The pet-shop `list`/`buy` over the stdlib `Followers` primitive; stock is the NPCs in the room after the seven Circle pet-shop rooms, priced `level * 300`. |
| `handle_practice_commands`, `practice_cast_gate` | `Update`, `BridgeSet::Game` / `CommandSet::PreRoute` | The guildmaster `practice` command: Circle's learned/min/max class tables, the persisted `TbaPractice` percentages, level-up practice grants, and the `GET_SKILL == 0` spell refusal. |
| `handle_rent_commands`, `restore_rented_items` | `Update`, `BridgeSet::Game` | The receptionist/cryogenicist `offer`/`rent`: Circle's `MIN_RENT_COST + sum(item.rent)` formula and 35-item cap, then `storage::park_player_items`; `restore_player_items` returns the `rent`/`cryo` records on login. |
| `attach_spec_procs`, `spec_proc_system` | `FixedUpdate` (after `npc_combatant_system`) | The C mobile special procedures named by `tba.npc_stats.spec_proc`. The castle staff (banzaii, rescue, cleaning, the guard inspection, the gambler/trainer emotes) and the mayor's and King's scheduled paths run here; the command-driven guild practice and receptionist rent are separate systems. |
| `intercept_block_way` | `Update`, `CommandSet::PreRoute` (after `DgIntake::PreCommit`) | The castle `block_way` guards: Tim/Tom at the King's bedroom and Dick/David at the treasury refuse `east` for a player in their room. The line is claimed like any other pre-route refusal. |
| `resolve_rounds`, `tick_buffs` | `TbaRound` (every 3 s on the frame clock) | Combat rounds. Deliberately **not** on `tick_hz`, so combat never forces the engine tick rate. |
| `handle_combat_commands`, `handle_skill_commands`, `handle_equipment_commands`, `handle_cast_command`, `handle_shop_commands`, `handle_social_commands`, `handle_time_command`, `handle_player_commands`, `recompute_equipment_affects`, `sync_wielded_weapon` | `Update`, `BridgeSet::Game`, after `route_commands` | Genre commands. Party membership/chat is the stdlib fixed grammar (`party`/`group`, `ginvite`, `gaccept`, `gsay`/`gt`, `gleave`, `gkick`). `cast`/`list`/`buy`/`sell`/`value`, `social <name>`/`socials`, `time`, `gold`/`where`/`scan`/`map`/`levels`/`title`/`split`/`order`/`enter`/`track`/`steal`/`save`/`shout`/`holler`, and the issue #25 skills `backstab`/`kick`/`bash`/`rescue`/`assist`/`consider`/`sneak`/`hide`/`pick_lock`/`steal` have no fixed `Command` variant and are parsed from `PlayerInput::RawLine`, declared in `stdlib.verbs.yaml` so the stdlib router claims them. `report` (no arguments, the group health report) and `leave` (no arguments, Circle's room exit) are routed away from the engine's fixed `report <player> <reason>`/`leave <channel>` forms only when bare, so the fixed commands still work. `shout` reaches awake players in the same zone and `holler` reaches everyone and costs 20 movement, both respecting `soundproof`, as in `do_gen_comm`. `save` reports and marks the player bundle dirty; a fixed-tick flush after `SaveSet` sends it to the writer (when no database is configured, the in-process `SaveMirror` gets it). `map` draws the C's ASCII map (`asciimap.c`) with the `normal`/`world` and distance arguments; on a `gmcp_like` session it also queues a `Map.Info` `GmcpLike` frame with the same canvas as room-relative coordinates, sectors and visible links (the ASCII stays as the text fallback). `steal` uses the thief's `GET_SKILL` roll against a room target (item or coins), respects peaceful rooms and `CONFIG_PT_OFF` (players cannot be stolen from), runs the give/receive triggers and makes a caught NPC fight back. `social` resolves `$n`/`$N`/`$e`/`$E`/`$m`/`$M`/`$s`/`$S` (and `$t`/`$p`/case switches) against the actor/target and broadcasts the room and victim lines. `mib_tba::skills` gates each ability on `tba.classes` `granted_skills` + `skill_levels`; `track` (thief 6, warrior 9) is a BFS trail-direction check with the thief starter 10% and the C's `rand_number(0, 101)` roll. `sneak`/`hide` set the runtime-only `TbaSneaking`/`TbaHidden` (synced into the engine `Concealment`), `pick_lock` writes the room's runtime `RoomState` door state, and `find_target_in_room` resolves a target only when the engine `visible_to`/`perceive` predicate admits it for the actor. |
| `intercept_who` | `Update`, `CommandSet::PreRoute` (before `route_commands`) | The pack's only remaining visibility surface. `handle_who` is global and lists every player, so this marks `who` handled and reproduces the stdlib line with the engine `perceive` predicate applied (`Concealment` on the listed player, `Perception` on the asker), and adds a visible `Friends online:` line when the asker has accepted friends online. `look`/`Scene`/GMCP are filtered by the engine seam, not here. |
| `sync_concealment`, `sync_perception` | `Update`, `BridgeSet::Game` (after the genre command chain) | Mirror the pack's private `TbaHidden`/`TbaSneaking` into the engine `Concealment` and the pack's `TbaTrueSight` into the engine `Perception`, removing each carrier when its pack state clears. This is how the pack drives the engine's observer-aware projection. |
| `tick_true_sight` | `TbaRound` | Ages the pack's `TbaTrueSight` true-sight grant one combat round; `sync_perception` then drops the engine `Perception`. |
| `dg::with_host` | called from the intake systems | The single DG entry point. It ensures entity ids, attaches prototype triggers in attachment order, fires `load` for each new mob/object, runs the caller's `EcsHost` closure, then — when the VM goes idle — sweeps script-extracted characters and mirrors player globals into `TbaTriggerVars`. |
| `DgIntake::CommandGate` (`command_gate`) | `Update`, `CommandSet::PreRoute`, before `route_commands` | The `command` triggers (world → mob → object). A non-zero return claims the command in the engine's `HandledCommands`; pack handlers skip a line for which `is_claimed` is true. |
| `body::position_gate`, `body::handle_position_commands` | `Update`, `CommandSet::PreRoute`, after `CommandGate`, before `PreCommit` | `command_interpreter`'s position check for players (from the `cmd_info[]` table NPCs use), then `stand`/`sit`/`rest`/`sleep`/`wake`. |
| `body::recover` | `FixedUpdate` | Hourly hit point, mana and movement recovery (`limits.c`), at a new character's age; a zero hunger or thirst quarter-rate recovery applies, as in `hit_gain`/`mana_gain`/`move_gain`. Hunger and thirst live in the persisted `TbaCharExtras` and are changed by food, drink and `hourly_conditions`. `AFF_POISON` lives in the persisted `TbaPoison`, quarters recovery and deals 2 damage per hour (`body::recover`), with the C's sick/death messages. |
| `body::project_vitals` | `Update`, `GamePhase::Project` | Mirrors `TbaCombatant`/`TbaProgress` into the engine `Vitals` (prompt, GMCP, `score`). |
| `DgIntake::PreCommit` (`precommit`, `items_intake`, `cast_gate`) | `Update`, `CommandSet::PreRoute`, before `route_commands` | The triggers that can refuse an action: `leave`, `door`, `get`, `drop`, `give`, `receive`, `bribe`, `wear`, `remove`, `consume`, `cast`. A refusal marks the command handled. The item intake also carries Circle's carrying limits (`CAN_CARRY_N` from dexterity and level, `CAN_CARRY_W` from `str_app[].carry_w`) on get, give, remove and shop buy, and the per-object values/weights of drink containers, food and magic items. `junk`/`donate` share the NPC `do_drop` path; `fill`/`pour` change liquid type/volume/weight through `DgObjOverride`; `use`/`recite` spend wand/staff charges or dissolve scrolls through `magic_call_magic`. |
| `DgIntake::PostRoute` (`speech_and_acts`, `player_logins`, `typed_arrivals`) | `Update`, `BridgeSet::Game`, after `route_commands` and the pack handlers | The triggers that react to what happened: `speech`, `act`, `enter`, `greet`, `entry`, `memory`, `login`. |
| `observe_movement` | `FixedUpdate`, after `wander_system`/`pursuit_system`/`follow_players`, before `stamp_placement_order` | `leave` triggers for moves the game itself makes (NPC wander, pursuit, follow), so a script sees them before the placement order is restamped. |
| `zone_reset_triggers`, `item_timer_triggers` | `FixedUpdate`, after `zone_reset_system`/`tick_item_timers` | `reset` for every room of a zone that reset this tick, and `timer` for each object whose timer expired. |
| `dg_pulse_system` | `FixedUpdate` (registered with `stamp_placement_order`) | The pulse clock and script heartbeat: resumes due `wait`s, fires `random` triggers on their period, and `time` triggers when the mud hour changes. |
| combat intake (`fight`, `hitprcnt`, `damage`, `death`) | called from `resolve_rounds`/`deal_damage`/`raw_kill` | Dispatched inside the combat and spell systems so a script sees the live blow; `damage` runs for melee rounds only, and `death` only for a kill with a killer. |
| `trigger_quest_bridge_system` | `Update`, after `award_kill_rewards` | Translates each native kill (`NpcDefeated`) into a stdlib `QuestEvent::Killed`, so `stdlib.quests` `Kill` steps advance; a satisfied script objective reaches stdlib as `QuestEvent::FlagSet`. |
| `DgLog` | runtime | A bounded ring plus per-key counts of script lines and host primitives the game does not model (the runtime named-drop log). |
| `apply_death_penalty` | `Update`, `.before(handle_player_death)` | 25% of current-level XP (floored); converts the `Wallet` balance to a carried `tba_gold` item so the stdlib corpse sweep lands it in the corpse. |
| `player_combatant_system` | `Update`, `BridgeSet::Game` | On `CharacterCreated`, inserts `TbaProgress` + `derive_vitals` from `tba.classes`. |

Persistent player state (`SaveRegistry`, `DocKind::Player`): `TbaProgress`,
`TbaCombatant`, `TbaPractice`, `Wallet`, `BankAccount`, `TbaEquipmentSave` (equipment is relinked to live item
entities on restore), `TbaTriggerVars` (DG `remote`/`global` quest variables),
`TbaCharExtras` (title, practices, quest points, hunger/thirst/drunkenness and
script skill percentages), `TbaActFlags`, `TbaDgAffects` and `TbaBuffs` (active
spell buffs and their remaining rounds). `TbaNpcPurse` persists on the NPC
document (`DocKind::Npc`); `TbaItemTimer` and `DgObjOverride` (per-instance
values, cost, rent, weight, applies and alias) persist on the item document
(`DocKind::Item`). Parties, the follow state and trigger `wait` timers are
runtime-only components/resources; they do not survive a restart. A restored
`TbaCombatant` that was saved mid-fight is put back on its feet (its target
does not persist), so the character is not stuck in `Fighting`.

Progression uses Circle's real tables: per-class `xp_table` / `thaco_table` in
`content/tba.classes.yaml`, transcribed from `tbamud/src/class.c`
(`level_exp`, `thaco`).

---

## 7. Configuration

- Pack roots: `game.packs` in the MIB config, or `--packs` on the game binary.
- Everything else (tick/frame rate, networking, persistence, AI provider,
  gateway, logging) is the standard MIB config; see the engine's
  `docs/config-reference.md`.

No TBA-specific environment variables exist. The pack's tunables are content
(`content/*.yaml`). `content/stdlib.social.yaml` opts the game into D-05
parties (`parties_enabled: true`) and D-07 friends (`friends_enabled: true`);
an operator can force parties off with `[game.parties] enabled = false`.

---

## 8. Known gaps and deliberate deferrals

These are recorded, not silent:

- **DG triggers (TBA-E20)** are ported in full. The converter emits all 1,461
  records into `tba.triggers.<zone>.yaml` (each owner's ordered attachment list
  in `attachments`), and `code/src/dg/` hosts the `crates/dg-vm` interpreter:
  text/control, variables, `dg_cast`/`dg_affect`, `%load%`/`%purge%`, the
  `stdlib.quests` bridge, `wait`/timers, doors/gates/teleport, and every item,
  movement, combat and periodic event. The legacy AST interpreter and its tests
  are gone. What remains unmodelled is named, not silently dropped: the
  `attach_type` mismatches (8) and zone-reset `V` commands in the report, the 15
  structurally broken source scripts (`dg_vm::analyze` reports 30 control-flow
  errors), and any host primitive the VM does not model, counted in the runtime
  `DgLog`. Every trigger and the corpus analysis (lines by class, control and
  statement histograms, `wait` forms, script commands, structural errors, and
  the "Supported words: 42; unsupported words: 94" mob-command coverage) is in
  [`reports/drop-report.json`](../reports/drop-report.json)
  (grouped in [`reports/drop-report.summary.md`](../reports/drop-report.summary.md));
  the standalone classification is
  [`reports/trigger-triage.json`](../reports/trigger-triage.json).
  [`docs/design/triggers.md`](design/triggers.md) is the detailed corpus,
  converter and runtime design.
- **Quests** (`.qst`) convert to `stdlib.quests`; a `MOB_FIND`/`MOB_SAVE`/
  `OBJ_RETURN`/`ROOM_CLEAR` objective and the reward/condition fields with no
  `QuestDef` home are named drops (`docs/05-converter.md` §3.7).
- **Text and combat messages** convert to `stdlib.help` topics; the legacy
  `lib/text/help/help.hlp` database is an `out_of_scope` global drop, **except
  its `CIRCLEMUD` entry**, which the converter preserves as the `circlemud`
  topic because the CircleMUD licence requires `help circlemud` to keep it
  intact (see [`NOTICE`](../NOTICE)).
- **Socials** (`socials.new`) convert to `tba.socials`; the runtime serves
  `social <name> [target] [body part]` and `socials`. MIB models no sex, so the
  `$e`/`$m`/`$s` pronouns render as neutral singular *they/them/their*, and the
  source's stray `$i` code is a named global drop.
- **2 of 54 spells** are still `Utility`: `control_weather` (stock tbaMUD
  has no `spell_control_weather` handler, and the engine derives weather from
  content, D-42) and `ventriloquate` (`SPELL_VENTRILOQUATE` has no `spello` or
  handler in tbaMUD). They cost mana and report the catalog's `unsupported`
  reason rather than inventing an effect. Buffs take their duration from the
  spell's source `duration`, counted in combat rounds, and persist across a
  restart (`TbaBuffs`); the categorical affects (`fly`, `waterwalk`,
  `sanctuary`, `protection from evil`, `sleep`) live in the runtime
  `TbaSpellAffects` component and last their source's MUD hours (75 s each), as
  `affect_update` counts them: sanctuary's 4 is 5 to 6¼ minutes, and a recast
  adds to what is left. Death ends every affect (`raw_kill`).
- **The #39 spell vocabulary is implemented (52 of 54).** The first group
  (`word of recall`, `group recall`, `teleport`, `summon`, `charm`,
  `group heal`, `group armor`, `invisibility`, the cures, `create food`,
  `identify`) runs through `mib_tba::transport::warp`, the follower/party
  primitives, the `TbaInvisible` veil and `SpellTarget::Object`. The remaining
  pack-side spells are also live: `fly`/`waterwalk` set the stdlib
  `MovementMode` carrier; `sanctuary` halves melee, skill and spell damage;
  `protection from evil` records the flag for scripts (stock tbaMUD has no
  further consumer); `sleep` drops the victim to `Position::Sleeping` and
  blocks `wake` until damaged or the spell ends; `darkness` shrouds the room for
  five MUD hours through the `RoomState` `Dark` flag, saved with its countdown
  (`TbaDarkness`); `create_water` fills a drink
  container; `enchant_weapon` writes permanent hitroll/damroll and magic flags
  through `DgObjOverride`; `locate_object` scans the world via `ItemIndex`;
  `animate_dead` raises a `CorpseOf` corpse into a charmed zombie; `clone`
  consumes `tba_item_161` and splits off a charmed copy.
- **Affect locations**: the six attributes and the five saves are applied to
  `TbaCombatant` from worn items and buffs. The `APPLY_CLASS`/`LEVEL`/`AGE`/
  `CHAR_WEIGHT`/`CHAR_HEIGHT`/`GOLD`/`EXP` locations have no `AffectLocation`
  variant and are permanent `affect_location` drops.
- **Multi-room pursuit** is a single adjacent step, not a pathfinder.
- **Weather and the world clock** are the engine's D-42 systems, wired here via
  `content/stdlib.time.yaml` (Circle's 75 s/MUD-hour cadence and its
  `SUN_RISE`/`SUN_LIGHT`/`SUN_SET`/`SUN_DARK` boundaries at hours 6-21-22 and 5)
  and `content/stdlib.weather.yaml` (one `temperate` zone that every converted
  area maps to). `time` stays a pack verb because Circle's `do_time` wording is
  exact; `weather` and the outdoor ambient line are projected by the stdlib.
  What is *not* reproduced digit-for-digit is Circle's `weather_info` model
  (hourly pressure/sky/temperature drift and the "The night has begun."-style
  broadcasts): the engine derives a weighted state per `(zone, slot, season)`
  with a fixed seed instead, so weather is deterministic and restart-stable but
  not identical to the C's sequence.
- **Mail, boards and rent** are built on the MIB stdlib services (#37). Boards
  and mail are wholly stdlib now (the `board …` and `mail …` command families;
  the pack only attaches mailboxes and seeds the welcome letters). A board's
  posts live on the board item, so a zone reset or a boot leaves a standing
  board alone where the zone file would remove and re-drop it. Rent keeps a
  thin Circle front end over the stdlib escrow.
- **Friends list** (MIB D-07, #38) is the stdlib social graph: `friend`,
  `friendaccept`, `frienddecline`, `unfriend`, `block`, `unblock` and `friends`
  (`fl`) are the engine fixed commands, the graph persists in the player bundle
  and emits `Char.Friends` for structured clients. `content/stdlib.social.yaml`
  opts the pack in; the pack's `who` renderer adds a visible `Friends online:`
  section (concealed friends stay hidden). `reply` is the engine's command and
  honours the same block as `tell`.
- **Upstream requests:** MIB #223 (multi-line board composer), #224
  (player-follow-player) and #225 (tri-state `[game.parties]`) are in stdlib and
  the pack uses them. #222 (shop hours + `trade_with`) was kicked back to this
  repo (#44) — it overlaps D-12 schedules and Circle-specific class/alignment
  semantics — and is implemented pack-side in `code/src/shops.rs` with tests.
- The stdlib `look`/`Scene` darkness checks read `Room::effective_flags`, so a
  night-written `RoomState.flags[Dark]` override (this pack's
  `apply_night_darkness`) is both the persisted runtime authority and what the
  renderer consults.
- **Map data for frontends.** `mib_tba::map::assign_room_coords` runs from
  `TbaModule::install` (boot and hot reload) and derives deterministic
  `Room.coord` values for every `tba.*` room from the exit graph — each area
  is laid out by BFS from its `start_room` tag (then lowest vnum), vertical
  exits become `z`, disconnected rooms get free seeds, and area bounding boxes
  are packed into a grid. `Room.Info.coord` and `Scene.coord` therefore carry
  a usable layout for frontend map panels without adding coordinates to the
  converted source. The `map` command's structured `Map.Info` frame is
  documented in `docs/03-tba-pack.md` §11; text clients are unaffected.
- **Player commands and conditions** are ported in `mib_tba::player_cmds`,
  `consume`, `conditions`, `carry`, `poison`, `map` and the item intake:
  `gold`, `where`, `scan`, `map`, `levels`, `title`, `split`, `report` (bare
  form), `order`, `enter`, `leave` (bare form), `reply` (with the last-tell
  record), `track`, `steal`, `save`, `shout`/`holler` (zone/awake rules and
  movement cost), `junk`/`donate`, `fill`/`pour`, `use`/`recite`, and
  `eat`/`drink`/`quaff`. Hunger, thirst and drunkenness are persisted
  (`TbaCharExtras`), decay hourly and are changed by food/drink; `AFF_POISON`
  is persisted (`TbaPoison`), applied by poisoned food/drink and the `poison`
  spell, deals 2 damage and quarters recovery hourly, and is removed by
  `remove poison`; carrying count and weight limits are enforced on get, give,
  remove and shop buy; level titles use the C's neutral/male table; level-range
  parsing matches `do_levels`. Still not modelled: the explicit
  `assemble`/`disassemble`/`write` family, object-target poisoning, and the
  preference flags (`PRF_*`, including `noshout`/`notell`).
- **Combat skills and tracking** are implemented as pack gameplay (issue #25):
  `backstab` (thief, level 3, piercing weapon), `kick` (warrior, level 1),
  `bash` (warrior, level 12), `rescue` (warrior, level 3), `assist` and
  `consider` (universal), `sneak` (thief, level 1), `hide` (thief, level 5),
  `pick_lock` (thief, level 2) and `track` (thief 6, warrior 9). The per-class
  minimum levels are `tba.classes.skill_levels` (transcribed from
  `init_spell_levels()`, `tbamud/src/class.c:1652-1664`). The remaining honest
  limits:

  - **Lockpicking** is the pack's `pick_lock <direction>` verb
    (`mib_tba::skills`); the bare stdlib `pick` command
    ([`mib_stdlib::doors::handle_pick`]) is a W4.3 stub and stays router-owned,
    so it cannot be overridden. `pick_lock` reads Circle's `do_gen_door`/`pick`
    (`tbamud/src/act.movement.c:589-608`, `ok_pick`; the success branch at
    `:560-565`), gates on the thief's `granted_skills`/`skill_levels`, requires
    a pickable, locked, closed door, and on success writes the runtime
    `RoomState` door state (`closed = true`, `locked = false`) the way the zone
    engine's `D` reset does (`code/src/zones/mod.rs::set_door_state`).
  - **Lockpicking** includes the engine's bare `pick` command through the
    pack's `CirclePickRule`; `pick_lock <direction>` is the class-gated form.
    The thief's starting percentages include `sneak` 10, `hide` 5, `steal` 15,
    `backstab` 10, `pick_lock` 10 and `track` 10.
  - **Stealth is runtime-only, and drives the engine seam.** `TbaHidden`/
    `TbaSneaking` are never persisted (MIB does not persist Circle's
    affect-flag bitvector). `mib_tba::stealth::sync_concealment` mirrors them
    into the engine `Concealment` carrier while either is set and removes the
    carrier when neither is; the `stealth` value is the concealer's level
    (floored at `1`), so a default observer (`detect == 0`) cannot see them and
    an observer needs `detect >= level` to pierce the concealment. `TbaHidden`
    is cleared by `attack`, by the offensive skills and by a hostile `cast`
    (Circle's `appear()`). Circle gates only `AFF_HIDE` on `CAN_SEE`, so the
    `sneak` aggro gate is a pack extension.
  - **True sight is a spell-granted engine `Perception`.** `detect invisibility`
    and `sense life` grant the pack's round-ticked `TbaTrueSight`, which
    `mib_tba::stealth::sync_perception` mirrors into the engine `Perception`
    (`sight = SEE_INVIS`, `detect = u8::MAX`); the grant expires after the
    spell's `affect_rounds`. A detector then perceives concealed occupants
    through the same engine predicate as the projection, and can aggro/target
    them.
  - **`look`/`Scene`/GMCP respect stealth through the engine seam.** MIB's
    observer-aware projection (`build_room_view`/`emit_scene`/`find_look_target`)
    filters a concealed occupant from another actor's `look`, `Scene`, and both
    GMCP enumerations using the engine `Concealment`/`Perception` carriers, so
    the pack no longer reimplements or intercepts `look`. This also closes the
    former **arrival-scene** residual: `execute_move` → `emit_scene` now filters
    the destination's occupants for the moving observer.
  - **Other `who` views**: `where` lists players in the same `tba.zones` range
    and `scan` checks up to three rooms down each open exit, both using the
    engine `perceive` predicate; dark rooms with no carried light show the C's
    shuffling/too-dark lines.
  - **`who` is the one surface the pack still filters.** `handle_who` is global
    and not observer-aware, so `mib_tba::visibility::intercept_who` runs in
    `CommandSet::PreRoute`, marks `who` handled, and reproduces the stdlib line
    with the engine `perceive` predicate applied (see §6).
  - **Practice is modelled** (#32): `mib_tba::practice` keeps a persisted
    `TbaPractice` (a practices counter plus a percentage per spell/skill) and
    the skill/spell checks read it. A character with **no** `TbaPractice`
    component (a scripted NPC, a bare test fixture) still reads as fully
    learned ([`SKILL_LEARNED`]). Circle's DEX `dex_app_skill` bonus is still not
    modelled, so `pick_lock`'s roll has no DEX term.
  - `kick`/`bash` deduct `SKILL_MOVE_COST` (10) movement and refuse at zero.
    This tbaMUD revision's `do_kick`/`do_bash` no longer contains the `GET_MOVE`
    check; the pack reinstates the classic Circle cost.
- **Mail, boards and rent** now use the MIB stdlib services from PR #25. Boards
  and mail are owned outright by stdlib (`board`, `board read/write/remove`,
  `mail`, `mail read/delete/send/compose`); the receptionist owns only the
  Circle rent policy, and the postmaster is flavour (the C's presence gate and
  150-coin stamp are deliberately not reproduced).
- **`MOB_SPEC` special procedures** are no longer a non-goal: the converter
  emits the real assignment as `tba.npc_stats.spec_proc` (78 mobs), transcribed
  from `spec_assign.c`/`castle.c`, and the flag itself is no longer a drop.
  Eight flagged mobs have no procedure at all. The ambient procedures (banzaii,
  rescue, cleaning, the guard/gambler/trainer emotes, the mayor and King
  schedules and the `block_way` guards) run in `mib_tba::spec`. The guild
  practice and receptionist rent procedures are their own systems; the
  postmaster is flavour over the stdlib mail commands.
  NPC e-specs (`mob_espec`) are mapped onto `tba.npc_stats.attributes` and
  `.saves`; only `BareHandAttack` (display-only) and `StrAdd` (exceptional
  strength) remain named `mob_espec` drops.
- The converter's drop report lists every unmapped source flag and field, with
  its disposition documented in `docs/05-converter.md` §8.

---

## 9. Troubleshooting

| Symptom | Cause / fix |
|---|---|
| Build fails in MIB code | The sibling `../MIB` checkout is mid-change; build MIB or pin a `git` dep. |
| `validate-packs` names a field path | A content reference is dangling (e.g. `rooms.X.exits.north.door.key`). Fix the content or the converter rule. |
| No spawn point / `RoomIndex.start` is `None` | No room is tagged `start_room`. Regenerate with `--start-room <vnum>` (default 3001). |
| A pack verb rejected as unknown | The verb is not declared in `content/stdlib.verbs.yaml`; declare it there (effect-free). `party`/`group`/`ginvite`/`gsay`/`gleave`/`follow`/`unfollow`, `report <player> <reason>` and `leave <channel>` are fixed protocol commands and need no declaration. |
| Equipment lost across restart | The item has no stable `SaveId`, so it cannot be relinked; check the warning log. |
| `run` fails before the world loads | Engine config (database, AI provider). Use `validate-packs` to separate content from infrastructure. |

---

## 10. Releasing / pinning

For a released game, replace the `path` deps in `Cargo.toml` with `git` deps
pinned to an engine revision. That is what "targets MIB vX" means here, and it
insulates the game from engine churn.

---

## 11. Licence and attribution

The world and game rules are derived from The Builder Academy (tbaMUD), which is
derived from CircleMUD and DikuMUD. Those licences are included in full at
[`LICENSE-TBAMUD`](../LICENSE-TBAMUD) and apply to the converted `content/` and
the `crates/dg-vm` port; the original Rust code is MIT ([`LICENSE`](../LICENSE)).
The required attribution and the obligations a deployment takes on are in
[`NOTICE`](../NOTICE); read it before running or redistributing this pack. In
particular, the CircleMUD/DikuMUD licences **forbid making money from the game,
its code or its data in any way**.

The engine's `credits` command shows every loaded pack's attribution: this pack
ships [`content/stdlib.credits.yaml`](../content/stdlib.credits.yaml), which the
engine merges with the base stdlib pack's own entries (MIB issue #22).
`help circlemud` shows the preserved `CIRCLEMUD` entry and `help credits` the
converted tbaMUD credits text.
