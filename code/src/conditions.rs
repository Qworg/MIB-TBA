//! A player's hunger, thirst and drunkenness (`GET_COND` in tbaMUD).
//!
//! Circle keeps three conditions per player, each `0..=24` (`conditions.h`):
//! [`HUNGER`], [`THIRST`] and [`DRUNK`]. `point_update` (`limits.c:385`) takes
//! one from hunger and thirst and one from drunkenness every MUD hour, and
//! `gain_condition` (`limits.c:312`) clamps the result and tells the player
//! when hunger or thirst reaches zero or drunkenness wears off. Food and drink
//! raise them again ([`crate::consume`]).
//!
//! The values live in the player's persisted [`TbaCharExtras`], which scripts
//! already read and write as `%actor.hunger%` and friends. When either hunger
//! or thirst is zero the hourly recovery is a quarter of normal
//! (`hit_gain`/`mana_gain`/`move_gain`, `limits.c:91-170`).
//!
//! Poison (`AFF_POISON`) has its own persisted component in [`crate::poison`],
//! ticked here before recovery. Age and the writing flag are still not modelled.

use mib_core::prelude::*;
use mib_stdlib::prelude::{Player, TimeOfDay};

use crate::dg::chardata::TbaCharExtras;
use crate::dg::out::{is_playing, send_to_char};
use crate::items::WORLD_SECONDS_PER_HOUR;

/// `HUNGER` (`conditions.h`).
pub const HUNGER: usize = 0;
/// `DRUNK` (`conditions.h`).
pub const DRUNK: usize = 1;
/// `THIRST` (`conditions.h`).
pub const THIRST: usize = 2;

/// The hour edge detector for the conditions, kept apart from recovery and
/// item timers so each consumes the clock exactly once.
#[derive(Resource, Debug, Default)]
pub struct ConditionsTicker(crate::items::TbaHourTicker);

/// `GET_COND(ch, condition)` for a player; a missing record reads as a fresh
/// character's (`hunger` 24, `thirst` 24, `drunk` 0).
pub fn condition(world: &World, ch: Entity, which: usize) -> i32 {
    if world.get::<Player>(ch).is_none() {
        return 0;
    }
    let Some(extras) = world.get::<TbaCharExtras>(ch) else {
        return if which == DRUNK { 0 } else { 24 };
    };
    match which {
        HUNGER => extras.hunger,
        THIRST => extras.thirst,
        DRUNK => extras.drunk,
        _ => 0,
    }
}

/// `gain_condition(ch, condition, value)`: clamp to `0..=24` and announce a
/// condition reaching zero (or drunkenness ending).
pub fn gain_condition(world: &mut World, ch: Entity, which: usize, value: i32) {
    if world.get::<Player>(ch).is_none() || value == 0 {
        return;
    }
    let was_drunk = condition(world, ch, DRUNK) > 0;
    if world.get::<TbaCharExtras>(ch).is_none() {
        world.entity_mut(ch).insert(TbaCharExtras::default());
    }
    let next = match world.get_mut::<TbaCharExtras>(ch) {
        Some(mut extras) => {
            let slot = match which {
                HUNGER => &mut extras.hunger,
                THIRST => &mut extras.thirst,
                DRUNK => &mut extras.drunk,
                _ => return,
            };
            // A script can set -1 for "no change", as `GET_COND == -1` does in
            // the C; leave such a condition alone.
            if *slot == -1 {
                return;
            }
            *slot = slot.saturating_add(value).clamp(0, 24);
            *slot
        }
        None => return,
    };
    if next != 0 {
        return;
    }
    let line = match which {
        HUNGER => "You are hungry.",
        THIRST => "You are thirsty.",
        DRUNK if was_drunk => "You are now sober.",
        _ => return,
    };
    if is_playing(world, ch) {
        send_to_char(world, ch, line);
    }
}

/// `FixedUpdate`: once per MUD hour, take one from each player's hunger,
/// drunkenness and thirst, as `point_update` does.
pub fn hourly_conditions(world: &mut World) {
    let Some(clock) = world.get_resource::<TimeOfDay>().cloned() else {
        return;
    };
    let hours = {
        let mut ticker = world.get_resource_or_insert_with(ConditionsTicker::default);
        ticker.0.due_hours(&clock)
    };
    if hours == 0 {
        return;
    }
    let step = i32::try_from(hours).unwrap_or(i32::MAX);
    let players: Vec<Entity> = world
        .query_filtered::<Entity, With<Player>>()
        .iter(world)
        .collect();
    for player in players {
        gain_condition(world, player, HUNGER, -step);
        gain_condition(world, player, DRUNK, -step);
        gain_condition(world, player, THIRST, -step);
    }
    // `affect_update` runs immediately before `point_update` each MUD hour.
    crate::poison::tick_hours(world, hours);
    crate::affects::tick_spell_affects(world, hours);
    crate::affects::tick_room_darkness(world, hours);
}

/// Whether a player is too hungry or thirsty to recover at the full rate.
pub fn depleted(world: &World, ch: Entity) -> bool {
    world.get::<Player>(ch).is_some()
        && (condition(world, ch, HUNGER) == 0 || condition(world, ch, THIRST) == 0)
}

/// The world seconds in one MUD hour, for tests that advance the clock.
pub fn advance_clock_hours(world: &mut World, hours: f64) {
    if let Some(mut clock) = world.get_resource_mut::<TimeOfDay>() {
        clock.world_epoch_secs += WORLD_SECONDS_PER_HOUR * hours;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use mib_stdlib::prelude::{Session, SessionState};

    fn player(world: &mut World) -> Entity {
        world
            .spawn((
                Player {
                    account_id: 1,
                    name: "Aria".to_owned(),
                },
                Session {
                    state: SessionState::Playing,
                },
            ))
            .id()
    }

    #[test]
    fn fresh_player_is_full_and_sober() {
        let mut world = World::new();
        world.init_resource::<Messages<OutputEvent>>();
        let ch = player(&mut world);
        assert_eq!(condition(&world, ch, HUNGER), 24);
        assert_eq!(condition(&world, ch, THIRST), 24);
        assert_eq!(condition(&world, ch, DRUNK), 0);
    }

    #[test]
    fn gain_clamps_and_announces_zero() {
        let mut world = World::new();
        world.init_resource::<Messages<OutputEvent>>();
        let ch = player(&mut world);
        gain_condition(&mut world, ch, HUNGER, -24);
        assert_eq!(condition(&world, ch, HUNGER), 0);
        gain_condition(&mut world, ch, HUNGER, 30);
        assert_eq!(condition(&world, ch, HUNGER), 24);
        gain_condition(&mut world, ch, DRUNK, 3);
        gain_condition(&mut world, ch, DRUNK, -3);
        assert_eq!(condition(&world, ch, DRUNK), 0);
    }

    #[test]
    fn a_missing_record_reads_as_full_without_being_created() {
        let mut world = World::new();
        let ch = player(&mut world);
        let _ = condition(&world, ch, HUNGER);
        assert!(world.get::<TbaCharExtras>(ch).is_none());
    }
}
