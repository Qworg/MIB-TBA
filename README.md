# MIB-TBA

A **game** for [MIB](https://github.com/Qworg/MIB): the
[Builder Academy](https://github.com/tbamud/tbamud) (CircleMUD / tbaMUD) world
and its Diku game rules, packaged as the `tba` pack.

MIB is the shell — rooms, movement, the bridge, networking, persistence, the
gateway. This repository is one game built on it. There can be others
(`classic-rpg` is the other one today), and a MIB operator chooses which game to
run. Nothing here is vendored into MIB, and MIB does not depend on this
repository.

## Layout

The repository *is* the pack directory MIB loads, so its root is the
`pack.toml` root:

```text
pack.toml            pack manifest (id "tba", game "tba", depends_on ["stdlib"])
content/             the world and the tba.* sections
  stdlib.areas.yaml  ┐
  stdlib.rooms.yaml  │ world content, in the genre-agnostic stdlib sections
  stdlib.npcs.yaml   │
  stdlib.items.yaml  ┘
  tba.zones.yaml     ┐
  tba.npc_stats.yaml │ Diku domain rules, owned by the mib-tba crate
  tba.items.yaml     │
  tba.classes.yaml   ┘
code/                the `mib-tba` crate (the pack's code half)
Cargo.toml           this game's own workspace
docs/                the port specification: docs/03-tba-pack.md
```

## Building

This is a normal standalone Cargo workspace. It depends on the MIB crates as
**path dependencies**, so the two repositories are expected side by side:

```text
~/Development/MIB        the engine
~/Development/MIB-TBA    this game
```

```sh
cd MIB-TBA
cargo test -p mib-tba            # the crate's unit tests
cargo test -p mib-tba --test pack  # pack load / validate / instantiate
```

For a released game, swap the `path` deps in `Cargo.toml` for `git` deps pinned
to an engine revision — that is what "targets MIB vX" means here.

### A consequence of path deps

Building here compiles MIB **from its working tree**, so uncommitted work in a
sibling MIB checkout is picked up, for better and worse. If MIB is mid-change and
will not build, this will not either; pin a `git` dep to insulate the game from
engine churn.

## Running

```sh
cargo run --release -p mib-tba -- --config deploy/tba.toml
telnet 127.0.0.1 4000
```

This repository ships its own server binary: it composes MIB's reusable
`mib_host::ServerBuilder` with `StdlibModule + TbaModule`, so running it is
choosing the game (MIB links a game's code at compile time). It needs the MIB
checkout beside this one. Without `MIB_PERSIST__DATABASE_URL` the game runs, but
accounts and characters are lost when it stops. See
[`docs/runbook.md`](docs/runbook.md) §4.

A new character is a name and a class: `warrior`, `thief`, `cleric` or
`magic_user` (for example `Bob warrior`). The usual Circle commands are
available: movement, `look`, `get`/`drop`/`give`/`put`/`wear`/`wield`/`hold`/
`remove`, `eat`/`drink`/`fill`/`pour`/`use`/`recite`, `kill`/`flee` and the
class skills, `cast`, shops (`list`/`buy`/`sell`/`value`), banks
(`balance`/`deposit`/`withdraw`), `offer`/`rent`, quests
(`quests`/`accept`/`turnin`), chat (`say`/`tell`/`reply`/`gossip`/`shout`/
`whisper`), and the player information commands (`score`, `inventory`,
`equipment`, `gold`, `where`, `scan`, `map`, `levels`, `title`, `split`,
`report`, `track`, `steal`, `enter`/`leave`, `save`, `time`).

## Map and frontends

`map` ports Circle's ASCII map, and every TBA room gets a deterministic
`Room.coord` layout derived from its exits at module install, so MIB's
`Room.Info.coord`/`Scene.coord` and the WebSocket client's map panel work
without coordinates in the converted source. Sessions that negotiate GMCP or
run a structured WebSocket client also receive a `Map.Info` frame with the
same canvas as room-relative coordinates, sectors and visible links (see
[`docs/03-tba-pack.md`](docs/03-tba-pack.md) §11). Text clients keep the ASCII
output.

## Status

- **Phase 9.1 — pack skeleton and `tba.*` data models**, the zone reset
  interpreter, Circle combat, aggro, equipment and progression, the converted
  world, and the DG script runtime are all built.
- **The DG scripts run.** `tools/tbaport` emits all 1,461 tbaMUD triggers into
  `tba.triggers.<zone>.yaml`, and the engine-agnostic `crates/dg-vm`
  interpreter (hosted by `code/src/dg/`) runs them; the legacy AST interpreter
  is gone. The port specification is
  [`docs/03-tba-pack.md`](docs/03-tba-pack.md), and the runtime narrative is
  [`docs/runbook.md`](docs/runbook.md) §6/§8.

TBA is an **independent game**, not a layer on `classic-rpg`: it depends on
`mib-stdlib` only. Circle round-based combat is not classic-rpg's 3×3 tactical
grid, so the two games coexist rather than stack.

## Credits and licence

The world and game rules come from **[The Builder Academy
(tbaMUD)](https://github.com/tbamud/tbamud)**, which is derived from
**CircleMUD** by Jeremy Elson, which is derived from **DikuMUD** by Sebastian
Hammer, Michael Seifert, Hans Henrik Staerfeldt, Tom Madsen and Katja Nyboe. The
converted `content/` and the `crates/dg-vm` port are derivative works of that
source; please credit its authors.

This repository therefore carries two licences:

- **[`LICENSE`](LICENSE)** (MIT) — the original Rust code in this repository
  (the `mib-tba` crate, `crates/dg-vm`, and `tools/tbaport`).
- **[`LICENSE-TBAMUD`](LICENSE-TBAMUD)** — the CircleMUD and DikuMUD licences,
  included in full and unaltered. They apply to everything derived from tbaMUD
  and **forbid making money from the game, its code or its data in any way**.

See **[`NOTICE`](NOTICE)** for the required attribution and the obligations a
running deployment takes on (the `credits` text, the `CIRCLEMUD` help entry,
and the DikuMUD/CircleMUD creators named in the login sequence).
