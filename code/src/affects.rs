//! Categorical spell affects and temporary room darkness.
//!
//! Circle tracks many spell effects as `AFF_*` bits on the character rather
//! than numeric `apply` modifiers. The pack keeps those in one runtime
//! component, [`TbaSpellAffects`], with an independent countdown per flag.
//! Unlike the round-ticked stat buffs they last as long as they do in Circle:
//! the source durations are MUD hours (75 s), and `affect_update` ages them on
//! the MUD hour pulse (`conditions::hourly_conditions`).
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
//! [`TbaDarkness`] is the room half of `darkness`: it writes the `RoomState`
//! `Dark` flag and counts its five-hour duration down on the same pulse. The
//! flag is saved with the room, so the countdown is too.

use mib_core::prelude::*;
use mib_stdlib::prelude::{MovementMode, Room, RoomState, RoomTag};
use serde::{Deserialize, Serialize};

use crate::combat::{TbaHidden, TbaSneaking};
use crate::dg::chardata::TbaDgAffects;
use crate::dg::out::{is_playing, send_to_char, send_to_room};
use crate::poison::TbaPoison;
use crate::spells::TbaBuffs;
use crate::stealth::{TbaInvisible, TbaTrueSight};

/// The runtime categorical spell affects carried by one character.
///
/// Every field counts the hourly updates left until the flag drops; zero means
/// it is off. `affect_update` (`magic.c:57-78`) counts a duration down to zero
/// and removes the affect on the update after that, so a source duration of `d`
/// hours is `d + 1` updates: sanctuary's 4 lasts between 4 and 5 MUD hours,
/// depending on when in the hour it was cast.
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

/// `affect_join` with `accum_duration`: start a flag for `hours` MUD hours, or
/// add them to what is left of it.
fn extend(field: &mut u32, hours: u32) {
    *field = if *field == 0 {
        hours.saturating_add(1)
    } else {
        field.saturating_add(hours)
    };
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

/// Grant `AFF_FLYING` for `hours` MUD hours, on top of any still running.
pub fn grant_flying(world: &mut World, entity: Entity, hours: u32) {
    with_affects(world, entity, |a| extend(&mut a.flying, hours));
}

/// Grant `AFF_WATERWALK` for `hours` MUD hours, on top of any still running.
pub fn grant_water_walk(world: &mut World, entity: Entity, hours: u32) {
    with_affects(world, entity, |a| extend(&mut a.water_walk, hours));
}

/// Grant `AFF_SANCTUARY` for `hours` MUD hours, on top of any still running.
pub fn grant_sanctuary(world: &mut World, entity: Entity, hours: u32) {
    with_affects(world, entity, |a| extend(&mut a.sanctuary, hours));
}

/// Grant `AFF_PROTECT_EVIL` for `hours` MUD hours, on top of any still running.
pub fn grant_protect_evil(world: &mut World, entity: Entity, hours: u32) {
    with_affects(world, entity, |a| extend(&mut a.protect_evil, hours));
}

/// Grant `AFF_SLEEP` for `hours` MUD hours. Sleep does not accumulate: Circle
/// refuses the spell on someone already under it.
pub fn grant_sleep(world: &mut World, entity: Entity, hours: u32) {
    with_affects(world, entity, |a| a.sleep = hours.saturating_add(1));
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

/// `affect_update`: age every categorical affect by `hours` MUD hours, dropping
/// what has run out with its wear-off line (`spell_parser.c`, `spello`).
pub fn tick_spell_affects(world: &mut World, hours: u32) {
    if hours == 0 {
        return;
    }
    let affected: Vec<Entity> = world
        .query_filtered::<Entity, With<TbaSpellAffects>>()
        .iter(world)
        .collect();
    for entity in affected {
        let mut ended: Vec<&'static str> = Vec::new();
        with_affects(world, entity, |a| {
            for (left, line) in [
                (&mut a.flying, "You drift slowly to the ground."),
                (&mut a.water_walk, "Your feet seem less buoyant."),
                (&mut a.sanctuary, "The white aura around your body fades."),
                (&mut a.protect_evil, "You feel less protected."),
                (&mut a.sleep, "You feel less tired."),
            ] {
                if *left > 0 {
                    *left = left.saturating_sub(hours);
                    if *left == 0 {
                        ended.push(line);
                    }
                }
            }
        });
        if is_playing(world, entity) {
            for line in ended {
                send_to_char(world, entity, line);
            }
        }
    }
}

/// `raw_kill` (`fight.c`) removes every affect of the dead: the spells above,
/// poison, the stat buffs, invisibility, true sight, stealth and whatever a
/// script applied. A script's permanent stat adjustment is a changed base
/// value, not an affect, and stays.
pub fn strip_affects(world: &mut World, entity: Entity) {
    let Ok(mut body) = world.get_entity_mut(entity) else {
        return;
    };
    body.remove::<(
        TbaSpellAffects,
        TbaPoison,
        TbaInvisible,
        TbaTrueSight,
        TbaSneaking,
        TbaHidden,
        TbaDgAffects,
    )>();
    if let Some(mut buffs) = body.get_mut::<TbaBuffs>()
        && buffs.buffs.iter().any(|buff| !buff.is_adjustment())
    {
        buffs.buffs.retain(|buff| buff.is_adjustment());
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
/// MUD hours. The visible state is the `RoomState` `Dark` flag, which persists;
/// this is saved in the same document so a restart resumes the countdown
/// instead of leaving the room dark for good.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
