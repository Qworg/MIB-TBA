//! Circle's carrying capacity: `CAN_CARRY_N` and `CAN_CARRY_W`.
//!
//! `utils.h:670-672` derives the count limit from dexterity and level
//! (`5 + dex / 2 + level / 2`) and the weight limit from `str_app[].carry_w`
//! (`constants.c:607-637`). In the C, `IS_CARRYING_N` and `IS_CARRYING_W` are
//! incremented by `obj_to_char`/`obj_from_char` (`handler.c:485`) and count
//! only the objects in `ch->carrying` — worn equipment is in `GET_EQ`, not
//! `carrying`, and objects inside a carried container add their weight to the
//! container and so to the carrier's total through the container's own
//! `GET_OBJ_WEIGHT`.
//!
//! The pack keeps worn items as `CarriedBy` too, so "carried" here means
//! `CarriedBy` and not in the wearer's [`TbaEquipment`] map. Weight is summed
//! live from the items (and their contents), so a script's or a drink's change
//! to a weight is reflected at once.

use mib_core::prelude::*;
use mib_stdlib::prelude::{CarriedBy, ContainedBy, Item, NpcKey, Player};

use crate::combat::{TbaAttributes, TbaCombatant, TbaProgress};
use crate::equipment::TbaEquipment;
use crate::items::effective_weight;
use crate::module::TbaContent;

/// The `str_app[].carry_w` column (`tbamud/src/constants.c:607-633'), indexed
/// by plain strength `0..=25`.
const STR_CARRY_W: [i32; 26] = [
    0, 3, 3, 10, 25, 55, 80, 90, 100, 100, 115, 115, 140, 140, 170, 170, 195, 220, 255, 640, 700,
    810, 970, 1130, 1440, 1750,
];

/// `CAN_CARRY_N(ch)`: count limit from dexterity and level.
pub fn max_count(world: &World, ch: Entity) -> usize {
    let attributes = world
        .get::<TbaCombatant>(ch)
        .map_or_else(TbaAttributes::neutral, |combatant| combatant.attributes);
    let level = world
        .get::<TbaProgress>(ch)
        .map(|progress| progress.level)
        .or_else(|| {
            world.get::<NpcKey>(ch).and_then(|key| {
                world
                    .get_resource::<TbaContent>()?
                    .npc_stats
                    .get(&key.0)
                    .map(|stats| stats.level)
            })
        })
        .unwrap_or(1);
    max_count_for(attributes.dexterity, level)
}

/// `CAN_CARRY_W(ch)`: weight limit from `str_app[strength].carry_w`.
pub fn max_weight(world: &World, ch: Entity) -> i32 {
    let strength = world
        .get::<TbaCombatant>(ch)
        .map_or(13, |combatant| combatant.attributes.strength);
    max_weight_for(strength)
}

/// The weight limit for a strength score (`str_app[].carry_w`).
pub fn max_weight_for(strength: i32) -> i32 {
    let index = strength.clamp(0, 25) as usize;
    STR_CARRY_W[index]
}

/// The count limit for a dexterity score and level (`CAN_CARRY_N`).
pub fn max_count_for(dexterity: i32, level: u32) -> usize {
    let dex = i64::from(dexterity.max(0));
    let level = i64::from(level);
    usize::try_from(5 + (dex >> 1) + (level >> 1)).unwrap_or(usize::MAX)
}

/// The item entities the character carries and does not wear, newest first
/// (the C's `ch->carrying`).
pub fn carried_items(world: &World, ch: Entity) -> Vec<Entity> {
    let worn: Vec<Entity> = world
        .get::<TbaEquipment>(ch)
        .map(|equipment| equipment.slots.values().copied().collect())
        .unwrap_or_default();
    let Some(mut query) = world.try_query::<(Entity, &CarriedBy, &Item)>() else {
        return Vec::new();
    };
    let mut entities: Vec<(u64, Entity)> = query
        .iter(world)
        .filter(|(entity, carried, _)| carried.0 == ch && !worn.contains(entity))
        .map(|(entity, _, _)| {
            let order = world
                .get::<crate::dg::ids::DgOrder>(entity)
                .map_or(0, |order| order.0);
            (order, entity)
        })
        .collect();
    entities.sort_unstable_by_key(|(order, _)| std::cmp::Reverse(*order));
    entities.into_iter().map(|(_, entity)| entity).collect()
}

/// `IS_CARRYING_N(ch)`.
pub fn carried_count(world: &World, ch: Entity) -> usize {
    carried_items(world, ch).len()
}

/// The weight of an item and everything inside it, recursively (Circle's
/// container weight tracking).
pub fn total_weight(world: &World, item: Entity) -> i32 {
    total_weight_to(world, item, 0)
}

fn total_weight_to(world: &World, item: Entity, depth: usize) -> i32 {
    let own = effective_weight(world, item).max(0);
    if depth >= 64 {
        return own;
    }
    let Some(mut query) = world.try_query::<(Entity, &ContainedBy, &Item)>() else {
        return own;
    };
    let children: Vec<Entity> = query
        .iter(world)
        .filter(|(_, contained, _)| contained.0 == item)
        .map(|(entity, _, _)| entity)
        .collect();
    children.into_iter().fold(own, |total, child| {
        total.saturating_add(total_weight_to(world, child, depth + 1))
    })
}

/// `IS_CARRYING_W(ch)`: the total weight of everything carried, including
/// container contents.
pub fn carried_weight(world: &World, ch: Entity) -> i32 {
    carried_items(world, ch)
        .into_iter()
        .fold(0i32, |total, item| {
            total.saturating_add(total_weight(world, item))
        })
}

/// Why adding `item` to `ch` fails a carrying limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarryRefusal {
    /// `IS_CARRYING_N >= CAN_CARRY_N`.
    Count,
    /// Carrying weight plus the item's weight exceeds `CAN_CARRY_W`.
    Weight,
}

/// `can_take_obj`'s carrying-capacity half (the `CAN_WEAR` and
/// `OBJ_SAT_IN_BY` checks live where they already are).
pub fn check_add(world: &World, ch: Entity, item: Entity) -> Result<(), CarryRefusal> {
    if carried_count(world, ch) >= max_count(world, ch) {
        return Err(CarryRefusal::Count);
    }
    let weight = carried_weight(world, ch).saturating_add(total_weight(world, item));
    if weight > max_weight(world, ch) {
        return Err(CarryRefusal::Weight);
    }
    Ok(())
}

/// Whether `ch` is in the game's player body that pays carrying limits. NPCs
/// are not checked by `can_take_obj` (the C guards with `!IS_NPC`), though
/// `give` checks a victim's limits for players and NPCs alike.
pub fn is_player(world: &World, ch: Entity) -> bool {
    world.get::<Player>(ch).is_some()
}
