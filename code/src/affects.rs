//! Categorical spell affects and temporary room darkness.
//!
//! Circle tracks many spell effects as `AFF_*` bits on the character rather
//! than numeric `apply` modifiers. The pack keeps those in one runtime
//! component, [`TbaSpellAffects`], with an independent round countdown per
//! flag; they are ticked on [`TbaRound`](crate::combat::TbaRound) like the
//! stat buffs and never join the additive equipment recompute.
//!
//! The engine-facing halves are synced from here:
//!
//! * `fly`/`waterwalk` set the fields [`sync_movement_mode`] mirrors into the
//!   stdlib [`MovementMode`] component, which the movement gate reads.
//! * `sanctuary` is read by every damage path through
//!   [`sanctuary_reduction`] / [`reduce_damage`].
//! * `sleep` is what makes `wake` refuse and is cleared by damage.
//! * `protection from evil` is retained as the Circle flag it is (exposed to
//!   scripts through `affected_by_spell`); stock tbaMUD never consults the bit
//!   in its own combat code.
//!
//! [`TbaDarkness`] is the room half of `darkness`: it writes the runtime
//! `RoomState` `Dark` flag and counts its five-hour duration down on the MUD
//! hour pulse (`conditions::hourly_conditions`).

use mib_core::prelude::*;
use mib_stdlib::prelude::{MovementMode, Room, RoomState, RoomTag};

use crate::dg::out::send_to_room;

/// The runtime categorical spell affects carried by one character.
///
/// Every field is a countdown in combat rounds; zero means the flag is off.
/// Runtime-only (not registered with the `SaveRegistry`), matching the
/// transient nature of Circle's affect bits in the pack.
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TbaSpellAffects {
    pub flying: u32,
    pub water_walk: u32,
    pub sanctuary: u32,
    pub protect_evil: u32,
    pub sleep: u32,
}

impl TbaSpellAffects {
    pub fn is_empty(&self) -> bool {
        self.flying == 0
            && self.water_walk == 0
            && self.sanctuary == 0
            && self.protect_evil == 0
            && self.sleep == 0
    }
}

fn tick_field(field: &mut u32) {
    if *field > 0 {
        *field = field.saturating_sub(1);
    }
}

fn with_affects(world: &mut World, entity: Entity, change: impl FnOnce(&mut TbaSpellAffects)) {
    if world.get_entity(entity).is_err() {
        return;
    }
    if let Some(mut affects) = world.get_mut::<TbaSpellAffects>(entity) {
        change(&mut affects);
        if affects.is_empty() {
            world.entity_mut(entity).remove::<TbaSpellAffects>();
        }
        return;
    }
    let mut affects = TbaSpellAffects::default();
    change(&mut affects);
    if !affects.is_empty() {
        world.entity_mut(entity).insert(affects);
    }
}

/// Grant (or refresh) `AFF_FLYING` for `rounds` combat rounds.
pub fn grant_flying(world: &mut World, entity: Entity, rounds: u32) {
    with_affects(world, entity, |a| a.flying = rounds.max(1));
}

/// Grant (or refresh) `AFF_WATERWALK` for `rounds` combat rounds.
pub fn grant_water_walk(world: &mut World, entity: Entity, rounds: u32) {
    with_affects(world, entity, |a| a.water_walk = rounds.max(1));
}

/// Grant (or refresh) `AFF_SANCTUARY` for `rounds` combat rounds.
pub fn grant_sanctuary(world: &mut World, entity: Entity, rounds: u32) {
    with_affects(world, entity, |a| a.sanctuary = rounds.max(1));
}

/// Grant (or refresh) `AFF_PROTECT_EVIL` for `rounds` combat rounds.
pub fn grant_protect_evil(world: &mut World, entity: Entity, rounds: u32) {
    with_affects(world, entity, |a| a.protect_evil = rounds.max(1));
}

/// Grant (or refresh) `AFF_SLEEP` for `rounds` combat rounds.
pub fn grant_sleep(world: &mut World, entity: Entity, rounds: u32) {
    with_affects(world, entity, |a| a.sleep = rounds.max(1));
}

/// Clear `AFF_SLEEP` without touching the character's position.
pub fn clear_sleep(world: &mut World, entity: Entity) {
    if world
        .get::<TbaSpellAffects>(entity)
        .is_some_and(|a| a.sleep > 0)
    {
        with_affects(world, entity, |a| a.sleep = 0);
    }
}

/// Whether `entity` is magically asleep (`AFF_SLEEP`, not plain `sleep`).
pub fn is_magically_asleep(world: &World, entity: Entity) -> bool {
    world
        .get::<TbaSpellAffects>(entity)
        .is_some_and(|a| a.sleep > 0)
}

/// Whether `entity` has `AFF_SANCTUARY`.
pub fn has_sanctuary(world: &World, entity: Entity) -> bool {
    world
        .get::<TbaSpellAffects>(entity)
        .is_some_and(|a| a.sanctuary > 0)
}

/// Whether `entity` has a movement spell (`AFF_FLYING`/`AFF_WATERWALK`).
pub fn has_movement_affect(world: &World, entity: Entity) -> bool {
    world
        .get::<TbaSpellAffects>(entity)
        .is_some_and(|a| a.flying > 0 || a.water_walk > 0)
}

/// Circle's sanctuary damage reduction (`fight.c:681`): halve a blow of at
/// least 2, with integer truncation. Pure over the affect component.
pub fn sanctuary_reduction(affects: Option<&TbaSpellAffects>, damage: i32) -> i32 {
    if affects.is_some_and(|a| a.sanctuary > 0) && damage >= 2 {
        damage / 2
    } else {
        damage
    }
}

/// [`sanctuary_reduction`] against a live entity.
pub fn reduce_damage(world: &World, victim: Entity, damage: i32) -> i32 {
    sanctuary_reduction(world.get::<TbaSpellAffects>(victim), damage)
}

/// TBA's spell ids whose `affected_by_spell` query reads [`TbaSpellAffects`].
pub fn spell_affect_active(world: &World, entity: Entity, spell_id: &str) -> bool {
    let Some(affects) = world.get::<TbaSpellAffects>(entity) else {
        return false;
    };
    match spell_id {
        "fly" => affects.flying > 0,
        "waterwalk" => affects.water_walk > 0,
        "sanctuary" => affects.sanctuary > 0,
        "protection_from_evil" => affects.protect_evil > 0,
        "sleep" => affects.sleep > 0,
        _ => false,
    }
}

/// `TbaRound`: age every categorical affect one round and drop the component
/// once all its flags have expired.
pub fn tick_spell_affects(
    mut commands: Commands,
    mut affected: Query<(Entity, &mut TbaSpellAffects)>,
) {
    for (entity, mut affects) in &mut affected {
        tick_field(&mut affects.flying);
        tick_field(&mut affects.water_walk);
        tick_field(&mut affects.sanctuary);
        tick_field(&mut affects.protect_evil);
        tick_field(&mut affects.sleep);
        if affects.is_empty() {
            commands.entity(entity).remove::<TbaSpellAffects>();
        }
    }
}

/// Mirror [`TbaSpellAffects`] into the engine [`MovementMode`] carrier.
///
/// Writes a `MovementMode` while either flight or water-walking is active and
/// removes it when both clear, so the engine movement gate reads one source of
/// truth. The comparison keeps a steady state from writing every frame.
#[allow(clippy::type_complexity)]
pub fn sync_movement_mode(
    mut commands: Commands,
    subjects: Query<
        (Entity, Option<&TbaSpellAffects>, Option<&MovementMode>),
        Or<(With<TbaSpellAffects>, With<MovementMode>)>,
    >,
) {
    for (entity, affects, current) in &subjects {
        let desired = affects.and_then(|a| {
            let flying = a.flying > 0;
            let water_walk = a.water_walk > 0;
            (flying || water_walk).then_some(MovementMode { flying, water_walk })
        });
        match (desired, current.copied()) {
            (Some(want), Some(have)) if want == have => {}
            (Some(want), _) => {
                commands.entity(entity).insert(want);
            }
            (None, Some(_)) => {
                commands.entity(entity).remove::<MovementMode>();
            }
            (None, None) => {}
        }
    }
}

/// A room darkened by the `darkness` spell (`magic.c:987-997`), lasting five
/// MUD hours. Runtime-only; the visible state is the `RoomState` `Dark` flag.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TbaDarkness {
    pub hours_left: u32,
}

/// `magic.c` `SPELL_DARKNESS`: shroud the caster's room in darkness for five
/// MUD hours. Fails if the room is already dark (authored or from a spell).
/// Returns whether the shroud took hold; the caller sends the caster/room
/// lines, matching `mag_rooms`.
pub fn cast_darkness(world: &mut World, room: Entity) -> bool {
    let Some(def) = world.get::<Room>(room) else {
        return false;
    };
    let already_dark = match world.get::<RoomState>(room) {
        Some(state) => def.effective_flags(state).contains(&RoomTag::Dark),
        None => def.tags.contains(&RoomTag::Dark),
    };
    if already_dark {
        return false;
    }
    if let Some(mut state) = world.get_mut::<RoomState>(room) {
        state.flags.insert(RoomTag::Dark, true);
    } else {
        let mut state = RoomState::default();
        state.flags.insert(RoomTag::Dark, true);
        world.entity_mut(room).insert(state);
    }
    world.entity_mut(room).insert(TbaDarkness { hours_left: 5 });
    true
}

/// `FixedUpdate` hourly: age every `darkness` shroud, lifting the runtime
/// `Dark` flag and announcing its end (`mud_event.c:74-77`, spelling included).
pub fn tick_room_darkness(world: &mut World, hours: u32) {
    if hours == 0 {
        return;
    }
    let shrouded: Vec<(Entity, u32)> = world
        .query::<(Entity, &TbaDarkness)>()
        .iter(world)
        .map(|(entity, darkness)| (entity, darkness.hours_left))
        .collect();
    for (room, remaining) in shrouded {
        if remaining > hours {
            if let Some(mut darkness) = world.get_mut::<TbaDarkness>(room) {
                darkness.hours_left = remaining - hours;
            }
            continue;
        }
        world.entity_mut(room).remove::<TbaDarkness>();
        if let Some(mut state) = world.get_mut::<RoomState>(room) {
            state.flags.remove(&RoomTag::Dark);
        }
        send_to_room(world, room, "The dark shroud disappates.", &[]);
    }
}
