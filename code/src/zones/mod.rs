//! The zone reset engine (TBA-E07).
//!
//! A tba zone is an **imperative reset program**, not a spawn table: `G`/`E`/`P`
//! act on the mob placed by the preceding `M`, and are skipped when that
//! placement did not happen (doc §3.1). [`zone_reset_system`] is that
//! interpreter:
//!
//! 1. age every zone by the fixed-tick time;
//! 2. when a zone's `lifespan_mins` elapses, check occupancy for `when_desert`;
//! 3. execute the commands in order, threading `last_mob`;
//! 4. reset the age.
//!
//! It is an **exclusive** system because the stdlib spawn helpers take
//! `&mut World`. It runs on `FixedUpdate` (world simulation), not the combat
//! [`TbaRound`](crate::combat::TbaRound) clock.

use mib_core::prelude::*;
use mib_protocol::command::ExitKey;
use mib_stdlib::prelude::{
    ContainerContents, DoorState, Item, ItemId, ItemPlacement, Location, NpcId, NpcKey, Occupants,
    PendingHolder, Player, Room, RoomIndex, RoomState, find_item_def, spawn_item_carried_by_entity,
    spawn_item_in_container, spawn_item_in_room, spawn_npc_from_content,
};

use crate::content::{DoorReset, ResetMode, WearSlot, ZoneCommandKind, ZoneDef};
use crate::dg::ids::stamp_spawn;
use crate::equipment::TbaEquipment;

/// Per-zone reset age, keyed in the same order as [`TbaContent::zones`].
///
/// [`TbaContent::zones`]: crate::module::TbaContent::zones
#[derive(Resource, Debug, Default)]
pub struct ZoneTracker {
    pub zones: Vec<ZoneState>,
}

impl ZoneTracker {
    /// Build the tracker from the loaded zone definitions (stable `u32` order).
    pub fn from_zones(zones: &std::collections::BTreeMap<u32, ZoneDef>) -> Self {
        Self {
            zones: zones
                .values()
                .cloned()
                .map(|def| ZoneState {
                    def,
                    age_mins: 0.0,
                    booted: false,
                })
                .collect(),
        }
    }

    /// The tracker for a (re)installed world. A zone `previous` already ran
    /// keeps its age, so a hot reload does not reset the world.
    pub fn installed(
        zones: &std::collections::BTreeMap<u32, ZoneDef>,
        previous: Option<&Self>,
    ) -> Self {
        let mut tracker = Self::from_zones(zones);
        for zone in &mut tracker.zones {
            if let Some(old) = previous.and_then(|previous| {
                previous.zones.iter().find(|old| {
                    old.def.bot == zone.def.bot && old.def.top == zone.def.top && old.booted
                })
            }) {
                zone.age_mins = old.age_mins;
                zone.booted = true;
            }
        }
        tracker
    }
}

/// One zone's runtime age.
#[derive(Debug, Clone)]
pub struct ZoneState {
    pub def: ZoneDef,
    pub age_mins: f32,
    /// Whether the zone has had the reset `boot_db` gives every zone
    /// (`db.c:810-813`), whatever its reset mode or age.
    pub booted: bool,
}

/// The room-number bounds `(bot, top)` of the zones that reset during the
/// latest [`zone_reset_system`] run, in zone order. Replaced at the start of
/// every run, so a consumer ordered after the system sees exactly this tick's
/// resets (the DG `reset` triggers, which `reset_zone` fires once the reset
/// commands have run).
#[derive(Resource, Debug, Default)]
pub struct ZoneResets {
    pub zones: Vec<(u32, u32)>,
}

/// `FixedUpdate`: age zones and run the resets that are due.
pub fn zone_reset_system(world: &mut World) {
    let delta_secs = world
        .get_resource::<Time<Fixed>>()
        .map(Time::delta_secs)
        .unwrap_or(0.0);
    let delta_mins = delta_secs / 60.0;

    // Take the tracker out so the body can hold `&mut World` freely; it is
    // always put back, so a reset never loses the resource.
    let mut tracker = world.remove_resource::<ZoneTracker>().unwrap_or_default();
    let mut resets = world.remove_resource::<ZoneResets>().unwrap_or_default();
    resets.zones.clear();
    if tracker.zones.iter().any(|zone| !zone.booted) {
        clear_departed_gear(world);
    }

    for zone in &mut tracker.zones {
        if !zone.booted {
            zone.booted = true;
            zone.age_mins = 0.0;
            execute_zone(world, &zone.def);
            resets.zones.push((zone.def.bot, zone.def.top));
            continue;
        }
        zone.age_mins += delta_mins;
        let lifespan = zone.def.lifespan_mins as f32;
        if lifespan > 0.0 && zone.age_mins < lifespan {
            continue;
        }
        if zone.def.reset_mode == ResetMode::Never {
            // A never-resetting zone still keeps its age pinned at zero so a
            // later content edit to `when_desert`/`always` does not fire a
            // backlog of resets at once.
            zone.age_mins = 0.0;
            continue;
        }
        if zone.def.reset_mode == ResetMode::WhenDesert && zone_occupied(world, &zone.def) {
            continue;
        }
        execute_zone(world, &zone.def);
        resets.zones.push((zone.def.bot, zone.def.top));
        zone.age_mins = 0.0;
    }

    world.insert_resource(tracker);
    world.insert_resource(resets);
}

/// Before the first reset of a boot: remove what the last run left that the
/// reset is about to create again.
///
/// * Items created by zone resets, placed on a room floor (`ItemPlacement::
///   Ground { dropped_at_unix: None }`, written by [`crate::items::part_of_the_world`]):
///   each boot re-runs every zone reset, and keeping last run's copies would
///   let the world grow every restart until the reset `max_in_world` caps fill
///   up. A player's dropped items are dated (`dropped_at_unix: Some`) and stay.
///   Items held by an offline player are `PendingHolder("character:...")` and
///   stay too.
/// * What the mobs of the last run were carrying (`PendingHolder("npc:...")`):
///   the resets make new mobs with new gear, so nothing would ever claim it,
///   and it would count against each item's world limit until the new mobs came
///   unarmed.
fn clear_departed_gear(world: &mut World) {
    let mut doomed: Vec<Entity> = world
        .query::<(Entity, &PendingHolder)>()
        .iter(world)
        .filter(|(_, holder)| holder.0.starts_with("npc:"))
        .map(|(item, _)| item)
        .collect();
    let mut ground = world.query::<(Entity, &ItemPlacement)>();
    for (entity, placement) in ground.iter(world) {
        if world.get::<Item>(entity).is_some()
            && matches!(
                placement,
                ItemPlacement::Ground {
                    dropped_at_unix: None,
                    ..
                }
            )
        {
            doomed.push(entity);
        }
    }
    while let Some(item) = doomed.pop() {
        if let Some(contents) = world.get::<ContainerContents>(item) {
            doomed.extend(contents.entities().iter().copied());
        }
        let _ = world.despawn(item);
    }
}

/// Is any player inside the zone's `[bot, top]` room-number bounds?
fn zone_occupied(world: &mut World, def: &ZoneDef) -> bool {
    let rooms: Vec<Entity> = {
        let mut query = world.query::<(Entity, &Room)>();
        query
            .iter(world)
            .filter(|(_, room)| room.num >= def.bot && room.num <= def.top)
            .map(|(entity, _)| entity)
            .collect()
    };
    rooms.iter().any(|&room| {
        world.get::<Occupants>(room).is_some_and(|occupants| {
            occupants
                .entities()
                .iter()
                .any(|&occupant| world.get::<Player>(occupant).is_some())
        })
    })
}

/// Run one zone's commands in order, threading the last placed mob and
/// Circle's `last_cmd` success flag.
///
/// `if_flag` is the source's per-command conditional execution
/// (`reset_zone`, `db.c:2868`): a flagged command runs only when the command
/// before it succeeded. A skipped command leaves `last_succeeded` untouched,
/// exactly as Circle's `continue` leaves `last_cmd` untouched. `last_succeeded`
/// starts `false` because Circle's `last_cmd` starts `0`, so a leading
/// `if_flag` command is skipped.
fn execute_zone(world: &mut World, def: &ZoneDef) {
    let mut last_mob: Option<Entity> = None;
    let mut last_succeeded = false;
    for command in &def.commands {
        if command.if_flag && !last_succeeded {
            continue;
        }
        if let Some(succeeded) = execute_command(world, &command.command, &mut last_mob) {
            last_succeeded = succeeded;
        }
    }
}

/// Run one command body, returning its Circle `last_cmd` outcome.
///
/// `None` means Circle left `last_cmd` unchanged (a disabled `G`/`E`/`P` whose
/// mob or container did not exist), so the caller preserves the previous
/// success state for the next `if_flag` check.
fn execute_command(
    world: &mut World,
    command: &ZoneCommandKind,
    last_mob: &mut Option<Entity>,
) -> Option<bool> {
    match command {
        ZoneCommandKind::PlaceMob {
            mob,
            room,
            max_in_world,
        } => {
            let succeeded = under_limit(*max_in_world, || live_npc_count(world, mob));
            let spawned = if succeeded {
                let npc = spawn_npc_from_content(world, room, mob);
                if let Some(npc) = npc {
                    stamp_spawn(world, npc);
                }
                npc
            } else {
                None
            };
            *last_mob = spawned;
            Some(succeeded)
        }
        ZoneCommandKind::DropItem {
            item,
            room,
            max_in_world,
        } => {
            let spawned = under_limit(*max_in_world, || live_item_count(world, item))
                && if let Some(def) = find_item_def(world, item) {
                    if let Some(entity) = spawn_item_in_room(world, room, item, &def) {
                        crate::items::part_of_the_world(world, entity);
                        stamp_spawn(world, entity);
                    }
                    true
                } else {
                    false
                };
            Some(spawned)
        }
        ZoneCommandKind::GiveItem { item, max_in_world } => {
            let mob_entity = (*last_mob)?;
            let succeeded = under_limit(*max_in_world, || live_item_count(world, item))
                && if let Some(def) = find_item_def(world, item) {
                    let entity = spawn_item_carried_by_entity(world, mob_entity, item, &def);
                    stamp_spawn(world, entity);
                    true
                } else {
                    false
                };
            Some(succeeded)
        }
        ZoneCommandKind::EquipItem {
            item,
            slot,
            max_in_world,
        } => {
            // An `E` reset equips the mob placed by the preceding `M`, the
            // way Circle's `reset_zone` does (`db.c`): the item is spawned
            // carried (a normal, saveable entity that is not swept away)
            // and recorded in the mob's runtime `TbaEquipment` map. The
            // affect recompute and `WieldedWeapon` sync then pick it up.
            let mob_entity = (*last_mob)?;
            let succeeded = under_limit(*max_in_world, || live_item_count(world, item))
                && if let Some(def) = find_item_def(world, item) {
                    let item_entity = spawn_item_carried_by_entity(world, mob_entity, item, &def);
                    stamp_spawn(world, item_entity);
                    equip_mob_item(world, mob_entity, *slot, item_entity);
                    note_wear_trigger_gap(world, item_entity);
                    true
                } else {
                    false
                };
            Some(succeeded)
        }
        ZoneCommandKind::PutItem {
            item,
            container,
            max_in_world,
        } => {
            if !under_limit(*max_in_world, || live_item_count(world, item)) {
                return Some(false);
            }
            let container_entity = find_container_entity(world, container)?;
            let spawned = if let Some(def) = find_item_def(world, item) {
                if let Some(entity) = spawn_item_in_container(world, container_entity, item, &def) {
                    stamp_spawn(world, entity);
                }
                true
            } else {
                false
            };
            Some(spawned)
        }
        ZoneCommandKind::DoorState { room, exit, state } => {
            set_door_state(world, room, exit, *state);
            Some(true)
        }
        ZoneCommandKind::RemoveItem { room, item } => {
            remove_item_from_room(world, room, item);
            Some(true)
        }
    }
}

/// `0` means unlimited (the Circle `max` convention); otherwise the current
/// count must be below the limit.
fn under_limit(max_in_world: u32, count: impl FnOnce() -> usize) -> bool {
    max_in_world == 0 || count() < max_in_world as usize
}

/// Record `item_entity` in `mob`'s runtime worn map at `slot`, creating the
/// [`TbaEquipment`] component on first equip. The item stays `CarriedBy(mob)`
/// so it remains a normal entity the save pipeline and the stdlib sweeps can
/// see; the map is the authoritative "worn" overlay.
fn equip_mob_item(world: &mut World, mob: Entity, slot: WearSlot, item_entity: Entity) {
    if let Some(mut equipment) = world.get_mut::<TbaEquipment>(mob) {
        equipment.slots.insert(slot, item_entity);
        return;
    }
    let mut slots = std::collections::HashMap::new();
    slots.insert(slot, item_entity);
    world.entity_mut(mob).insert(TbaEquipment { slots });
}

/// `reset_zone` equips through `equip_char`, which runs the item's `wear`
/// trigger; an `E` reset here does not. Count the item when it carries one, so
/// the loss shows in the DG log.
fn note_wear_trigger_gap(world: &mut World, item: Entity) {
    use dg_vm::types::trig::OTRIG_WEAR;
    let Some(def_id) = world.get::<Item>(item).map(|held| held.def_id.clone()) else {
        return;
    };
    let carries_wear = world
        .get_resource::<crate::dg::script::DgProtos>()
        .is_some_and(|table| {
            table.owner(&format!("item:{def_id}")).is_some_and(|vnums| {
                vnums
                    .iter()
                    .filter_map(|vnum| table.get(*vnum))
                    .any(|proto| proto.trigger_type & OTRIG_WEAR != 0)
            })
        });
    if carries_wear {
        world
            .get_resource_or_insert_with(crate::dg::DgLog::default)
            .record(
                "reset_wear_otrigger",
                "unsupported reset_wear_otrigger: an E reset does not run the wear trigger"
                    .to_owned(),
            );
    }
}

/// Live NPC instances of `mob` (a despawned NPC is no longer an entity).
fn live_npc_count(world: &mut World, mob: &NpcId) -> usize {
    let mut query = world.query::<&NpcKey>();
    query.iter(world).filter(|key| &key.0 == mob).count()
}

/// Live item instances of `item`, wherever they are placed.
fn live_item_count(world: &mut World, item: &ItemId) -> usize {
    let mut query = world.query::<&Item>();
    query
        .iter(world)
        .filter(|held| &held.def_id == item)
        .count()
}

/// The first live container instance of the prototype `container`.
fn find_container_entity(world: &mut World, container: &ItemId) -> Option<Entity> {
    let mut query = world.query::<(Entity, &Item)>();
    query
        .iter(world)
        .find(|(_, held)| &held.def_id == container)
        .map(|(entity, _)| entity)
}

/// Apply a `D` reset to a room's runtime [`RoomState`].
fn set_door_state(
    world: &mut World,
    room: &mib_stdlib::prelude::RoomId,
    exit: &str,
    state: DoorReset,
) {
    let Some(room_entity) = world
        .get_resource::<RoomIndex>()
        .and_then(|index| index.map.get(room).copied())
    else {
        return;
    };
    let Some(direction) = ExitKey::from_word(exit) else {
        return;
    };
    let (closed, locked) = match state {
        DoorReset::Open => (false, false),
        DoorReset::Closed => (true, false),
        DoorReset::Locked => (true, true),
    };
    if let Some(mut room_state) = world.get_mut::<RoomState>(room_entity) {
        if let Some(door) = room_state.doors.get_mut(&direction) {
            door.closed = closed;
            door.locked = locked;
        } else {
            room_state.doors.insert(
                direction,
                DoorState {
                    closed,
                    locked,
                    to: None,
                },
            );
        }
        return;
    }
    // A room with no seeded runtime state still honours the reset.
    let mut room_state = RoomState::default();
    room_state.doors.insert(
        direction,
        DoorState {
            closed,
            locked,
            to: None,
        },
    );
    world.entity_mut(room_entity).insert(room_state);
}

/// `R`: remove the first instance of `item` on the floor of `room`.
fn remove_item_from_room(world: &mut World, room: &mib_stdlib::prelude::RoomId, item: &ItemId) {
    let Some(room_entity) = world
        .get_resource::<RoomIndex>()
        .and_then(|index| index.map.get(room).copied())
    else {
        return;
    };
    let mut found: Option<Entity> = None;
    let mut query = world.query::<(Entity, &Item, &Location)>();
    for (entity, held, location) in query.iter(world) {
        if &held.def_id == item && location.room == room_entity {
            found = Some(entity);
            break;
        }
    }
    if let Some(entity) = found {
        let _ = world.despawn(entity);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn tracker_follows_zone_order() {
        let mut zones = BTreeMap::new();
        zones.insert(
            30,
            ZoneDef {
                name: "Midgaard".into(),
                bot: 3000,
                top: 3099,
                lifespan_mins: 15,
                reset_mode: ResetMode::Always,
                commands: Vec::new(),
                flags: Vec::new(),
            },
        );
        zones.insert(
            5,
            ZoneDef {
                name: "Earlier".into(),
                bot: 1,
                top: 99,
                lifespan_mins: 10,
                reset_mode: ResetMode::Never,
                commands: Vec::new(),
                flags: Vec::new(),
            },
        );
        let tracker = ZoneTracker::from_zones(&zones);
        assert_eq!(tracker.zones.len(), 2);
        assert_eq!(
            tracker.zones[0].def.name, "Earlier",
            "byte order, not insert"
        );
        assert_eq!(tracker.zones[1].def.name, "Midgaard");
    }
}
