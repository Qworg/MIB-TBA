//! Circle's `AFF_POISON` affect: the poisoned bit as a small timed component.
//!
//! Poison in tbaMUD is an affect (`mag_affects` `SPELL_POISON`,
//! `magic.c:445-457`) whose duration is counted in MUD hours by
//! `affect_update` (`magic.c:57-78`). While it is active:
//!
//! - `point_update` deals 2 damage every MUD hour to the poisoned character
//!   (`limits.c:403-404`, `damage(..., SPELL_POISON)`);
//! - `hit_gain`/`mana_gain`/`move_gain` are quartered (`limits.c:95,136,172`);
//! - eating poisoned food or drinking poisoned liquid applies it
//!   (`act.item.c:975-982`, `:1050-1060`);
//! - `remove poison` removes it (`magic.c:848-870`);
//! - `%actor.hunger%`/`%actor.thirst%`/`%actor.drunk%` are unaffected, but the
//!   `affect` bit is visible to scripts through [`TbaPoison`]'s persisted state.
//!
//! The spell's numeric strength penalty (`APPLY_STR -2`) is carried by the
//! normal [`crate::spells::TbaBuffs`] entry; this component owns only the
//! `AFF_POISON` bit, its duration and its hourly damage. It is persisted with
//! the player (`DocKind::Player`) through the `SaveRegistry`.

use mib_core::prelude::*;
use serde::{Deserialize, Serialize};

use crate::dg::out::{is_playing, send_to_char};

/// The remaining lifetime of `AFF_POISON`, in MUD hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Component, Serialize, Deserialize)]
pub struct TbaPoison {
    #[serde(default)]
    pub hours_left: u32,
}

/// Whether `ch` is currently poisoned.
pub fn poisoned(world: &World, ch: Entity) -> bool {
    world.get::<TbaPoison>(ch).is_some()
}

/// `affect_join` for poison: start the poison, or extend an existing affect to
/// the longer of the two durations (as the C's `accum_duration` does).
pub fn apply(world: &mut World, ch: Entity, hours: u32) {
    if world.get_entity(ch).is_err() {
        return;
    }
    let hours = hours.max(1);
    if let Some(mut poison) = world.get_mut::<TbaPoison>(ch) {
        poison.hours_left = poison.hours_left.max(hours);
    } else {
        world.entity_mut(ch).insert(TbaPoison { hours_left: hours });
    }
}

/// `affect_from_char(ch, SPELL_POISON)`: remove the poison affect. Returns
/// whether anything was removed.
pub fn cure(world: &mut World, ch: Entity) -> bool {
    if world.get::<TbaPoison>(ch).is_none() {
        return false;
    }
    world.entity_mut(ch).remove::<TbaPoison>();
    true
}

/// `affect_update`: age every poison by `hours` MUD hours.
///
/// Mirroring `magic.c:57-78`, a positive duration counts down to zero and the
/// poison stays active through that hour (`point_update` still damages); it is
/// removed on the next hourly update, with `You feel less sick.`. A duration
/// already at zero is removed before `point_update` runs.
pub fn tick_hours(world: &mut World, hours: u32) {
    if hours == 0 {
        return;
    }
    let poisoned: Vec<Entity> = world
        .query::<(Entity, &TbaPoison)>()
        .iter(world)
        .map(|(entity, _)| entity)
        .collect();
    for entity in poisoned {
        let Some(remaining) = world.get::<TbaPoison>(entity).map(|p| p.hours_left) else {
            continue;
        };
        if remaining >= hours {
            // Positive durations decrement to zero and remain active.
            if let Some(mut poison) = world.get_mut::<TbaPoison>(entity) {
                poison.hours_left = remaining - hours;
            }
            continue;
        }
        // The countdown reached zero during these hours and at least one more
        // hourly update passed, so the affect is removed (`duration == 0`).
        world.entity_mut(entity).remove::<TbaPoison>();
        if is_playing(world, entity) {
            send_to_char(world, entity, "You feel less sick.");
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn poison_applies_extends_ages_and_cures() {
        let mut world = World::new();
        let entity = world.spawn_empty().id();
        assert!(!poisoned(&world, entity));
        apply(&mut world, entity, 3);
        assert_eq!(world.get::<TbaPoison>(entity).unwrap().hours_left, 3);
        apply(&mut world, entity, 1);
        assert_eq!(world.get::<TbaPoison>(entity).unwrap().hours_left, 3);
        apply(&mut world, entity, 5);
        assert_eq!(world.get::<TbaPoison>(entity).unwrap().hours_left, 5);
        tick_hours(&mut world, 2);
        assert_eq!(world.get::<TbaPoison>(entity).unwrap().hours_left, 3);
        tick_hours(&mut world, 3);
        assert_eq!(
            world.get::<TbaPoison>(entity).unwrap().hours_left,
            0,
            "the poison stays active for the hour it counts down to zero"
        );
        tick_hours(&mut world, 1);
        assert!(
            !poisoned(&world, entity),
            "removed on the next hourly update"
        );
        apply(&mut world, entity, 2);
        assert!(cure(&mut world, entity));
        assert!(!poisoned(&world, entity));
        assert!(!cure(&mut world, entity));
    }
}
