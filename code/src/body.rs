//! A character's body: positions, recovery, and the character sheet.
//!
//! - [`position_gate`] is `command_interpreter`'s position check
//!   (`tbamud/src/interpreter.c`): a sleeping, sitting or fighting character is
//!   refused a command its `cmd_info[]` row needs a better position for. It is
//!   also what keeps a fighter from walking out of a fight.
//! - [`handle_position_commands`] is `stand`, `sit`, `rest`, `sleep` and `wake`
//!   (`act.movement.c`), run by the interpreter NPCs already use.
//! - [`recover`] is the character half of `point_update` (`limits.c`): once a
//!   MUD hour every living character regains hit points, mana and movement.
//! - [`project_vitals`] mirrors the pack's numbers into the engine's
//!   [`Vitals`], which the prompt, GMCP and `score` read.
//!
//! Not modelled: age (recovery uses a new character's, 17), and the writing
//! flag. Hunger, thirst and poison now slow recovery (and poison deals its
//! hourly 2 damage), from their persisted components.

use bevy::ecs::message::MessageCursor;
use mib_core::prelude::*;
use mib_protocol::prelude::{Command, parse_line};
use mib_stdlib::prelude::{
    Dead, Location, Npc, NpcKey, Player, PlayerDefeated, ScoreContributor, TimeOfDay, Vitals,
};

use crate::combat::{TbaAlignment, TbaCombatant, TbaProgress, xp_threshold};
use crate::content::Position;
use crate::dg::intake::commands::{claim_id, playing_commands};
use crate::dg::mobcmd;
use crate::dg::out::send_to_char;
use crate::dg::with_host;
use crate::items::TbaHourTicker;
use crate::module::TbaContent;

/// `graf(17, ...)` in `hit_gain`, `mana_gain` and `move_gain`: what a new
/// character regains in an hour on their feet.
const HIT_GAIN: i32 = 13;
const MANA_GAIN: i32 = 8;
const MOVE_GAIN: i32 = 20;

/// The word a command line is judged by: the engine's own name for a command it
/// parses (so an alias is judged as the command it stands for), else the first
/// word typed.
fn command_word(input: &PlayerInput) -> Option<String> {
    let named = |command: &Command| match command {
        Command::Move { .. } => "north".to_owned(),
        Command::Attack { .. } => "kill".to_owned(),
        Command::Unequip { .. } => "remove".to_owned(),
        Command::Equip { .. } => "wear".to_owned(),
        other => other.label().to_owned(),
    };
    match input {
        PlayerInput::Command(command) => Some(named(command)),
        PlayerInput::RawLine(line) => {
            let word = line.split_whitespace().next()?.to_lowercase();
            // A Circle word keeps its own row; the engine reads some of them
            // (`hold`, `rest`) as other commands.
            if mobcmd::minimum_position(&word).is_some() {
                return Some(word);
            }
            Some(parse_line(line).map_or(word, |command| named(&command)))
        }
    }
}

/// The first word of a typed command.
fn typed_verb(input: &PlayerInput) -> String {
    match input {
        PlayerInput::Command(command) => command.label().to_owned(),
        PlayerInput::RawLine(line) => line
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase(),
    }
}

/// `command_interpreter`'s refusal for a character in `position`.
fn refusal(position: Position) -> &'static str {
    match position {
        Position::Dead => "Lie still; you are DEAD!!! :-(",
        Position::MortallyWounded | Position::Incapacitated => {
            "You are in a pretty bad shape, unable to do anything!"
        }
        Position::Stunned => "All you can do right now is think about the stars!",
        Position::Sleeping => "In your dreams, or what?",
        Position::Resting => "Nah... You feel too relaxed to do that..",
        Position::Sitting => "Maybe you should get on your feet first?",
        Position::Fighting => "No way!  You're fighting for your life!",
        Position::Standing => "",
    }
}

/// `CommandSet::PreRoute`, after the `command` triggers: refuse a command the
/// character's position does not allow.
pub fn position_gate(world: &mut World, mut cursor: Local<MessageCursor<CommandReceived>>) {
    for msg in playing_commands(world, &mut cursor) {
        if handled(world, msg.id) {
            continue;
        }
        // The engine lets a lingering spirit look around, talk and `respawn`,
        // and refuses the rest itself.
        if world.get::<Dead>(msg.session).is_some()
            && matches!(typed_verb(&msg.input).as_str(), "look" | "l")
        {
            continue;
        }
        let Some(position) = world
            .get::<TbaCombatant>(msg.session)
            .map(|combatant| combatant.position)
        else {
            continue;
        };
        let Some(minimum) =
            command_word(&msg.input).and_then(|word| mobcmd::minimum_position(&word))
        else {
            continue;
        };
        if mobcmd::position_number(position) < minimum {
            send_to_char(world, msg.session, refusal(position));
            claim_id(world, msg.id, msg.session);
        }
    }
}

/// `CommandSet::PreRoute`, after [`position_gate`]: the position commands.
pub fn handle_position_commands(
    world: &mut World,
    mut cursor: Local<MessageCursor<CommandReceived>>,
) {
    for msg in playing_commands(world, &mut cursor) {
        let PlayerInput::RawLine(line) = &msg.input else {
            continue;
        };
        if handled(world, msg.id) {
            continue;
        }
        let ran = with_host(world, |host| {
            host.uid(msg.session)
                .is_some_and(|ch| mobcmd::position_command(host, ch, line))
        });
        if ran {
            claim_id(world, msg.id, msg.session);
        }
    }
}

fn handled(world: &World, id: CommandId) -> bool {
    world
        .get_resource::<HandledCommands>()
        .is_some_and(|handled| handled.is_handled(id))
}

/// The hour clock of [`recover`], apart from the item timers' so neither
/// consumes the other's hours.
#[derive(Resource, Debug, Default)]
pub struct RecoveryTicker(TbaHourTicker);

/// What a player regains in one MUD hour, as (hit points, mana, movement).
pub fn hourly_gain(position: Position, caster: bool) -> (i32, i32, i32) {
    let (mut hit, mut mana, mut movement) = (HIT_GAIN, MANA_GAIN, MOVE_GAIN);
    match position {
        Position::Sleeping => {
            hit += hit / 2;
            mana *= 2;
            movement += movement / 2;
        }
        Position::Resting => {
            hit += hit / 4;
            mana += mana / 2;
            movement += movement / 4;
        }
        Position::Sitting => {
            hit += hit / 8;
            mana += mana / 4;
            movement += movement / 8;
        }
        _ => {}
    }
    if caster {
        hit /= 2;
        mana *= 2;
    }
    (hit, mana, movement)
}

/// `FixedUpdate`: the hourly recovery of every character that is not dying.
///
/// Runs after the conditions have been aged by [`crate::conditions`] for the
/// same hour, so a hungry or thirsty player recovers at a quarter rate, as
/// `hit_gain`/`mana_gain`/`move_gain` do (`tbamud/src/limits.c:91-170`).
pub fn recover(world: &mut World) {
    let Some(clock) = world.get_resource::<TimeOfDay>().cloned() else {
        return;
    };
    let hours = {
        let mut ticker = world.get_resource_or_insert_with(RecoveryTicker::default);
        i32::try_from(ticker.0.due_hours(&clock)).unwrap_or(i32::MAX)
    };
    if hours == 0 {
        return;
    }
    let bodies: Vec<Entity> = world
        .query_filtered::<Entity, With<TbaCombatant>>()
        .iter(world)
        .collect();
    let mut poison_hits: Vec<(Entity, bool)> = Vec::new();
    for entity in bodies {
        let Some((position, alive, max_hp, max_mana, max_move)) =
            world.get::<TbaCombatant>(entity).map(|body| {
                (
                    body.position,
                    body.is_alive(),
                    body.max_hp,
                    body.max_mana,
                    body.max_move_points,
                )
            })
        else {
            continue;
        };
        if position < Position::Stunned || !alive {
            continue;
        }
        let (hit, mana, movement) = match world.get::<TbaProgress>(entity) {
            Some(progress) => {
                let caster = world
                    .get_resource::<TbaContent>()
                    .and_then(|content| content.classes.get(&progress.class))
                    .is_some_and(|class| class.mana_dice.is_some());
                hourly_gain(position, caster)
            }
            None => {
                let level = world
                    .get::<NpcKey>(entity)
                    .and_then(|npc| {
                        world
                            .get_resource::<TbaContent>()
                            .and_then(|content| content.npc_stats.get(&npc.0))
                    })
                    .map_or(1, |stats| i32::try_from(stats.level).unwrap_or(1));
                (level, level, level)
            }
        };
        let poisoned = crate::poison::poisoned(world, entity);
        let (hit, mana, movement) = if crate::conditions::depleted(world, entity) || poisoned {
            (hit / 4, mana / 4, movement / 4)
        } else {
            (hit, mana, movement)
        };
        let Some(mut body) = world.get_mut::<TbaCombatant>(entity) else {
            continue;
        };
        let gained = |current: i32, gain: i32, max: i32| {
            current.max(current.saturating_add(gain.saturating_mul(hours)).min(max))
        };
        let next = (
            gained(body.hp, hit, max_hp),
            gained(body.mana, mana, max_mana),
            gained(body.move_points, movement, max_move),
        );
        // Written only on a real change, so a healthy world saves nothing.
        if next != (body.hp, body.mana, body.move_points) {
            (body.hp, body.mana, body.move_points) = next;
        }
        if poisoned {
            // `point_update`: after recovering, `damage(i, i, 2, SPELL_POISON)`.
            let before = body.hp;
            let damage = 2i32.saturating_mul(hours);
            body.hp = (before - damage).max(0);
            let dead = body.hp == 0;
            if dead {
                body.position = Position::Dead;
                body.target = None;
            }
            poison_hits.push((entity, dead));
        }
    }
    for (entity, dead) in poison_hits {
        let name = world
            .get::<Player>(entity)
            .map(|player| player.name.clone())
            .or_else(|| world.get::<Npc>(entity).map(|npc| npc.name.clone()))
            .unwrap_or_else(|| "someone".to_owned());
        let (victim_line, room_line) = if dead {
            (
                "Poison burns intensely in your veins... you shiver... you die.",
                format!("{name} screams in pain, keels over and dies."),
            )
        } else {
            (
                "You feel burning poison in your blood, and suffer.",
                format!("{name} looks really sick and shivers uncomfortably."),
            )
        };
        send_to_char(world, entity, victim_line);
        if let Some(room) = world.get::<Location>(entity).map(|location| location.room) {
            crate::dg::out::send_to_room(world, room, &room_line, &[entity]);
        }
        if !dead {
            continue;
        }
        if world.get::<Player>(entity).is_some() {
            if let Some(mut messages) = world.get_resource_mut::<Messages<PlayerDefeated>>() {
                messages.write(PlayerDefeated { player: entity });
            }
        } else if world.get_entity(entity).is_ok() {
            crate::dg::intake::combat::finish_kill(world, entity, entity);
        }
    }
}

/// `GamePhase::Project`: mirror a player's vitals and progression into the
/// engine's [`Vitals`].
#[allow(clippy::type_complexity)]
pub fn project_vitals(
    content: Option<Res<TbaContent>>,
    mut players: Query<
        (&TbaCombatant, &TbaProgress, &mut Vitals),
        (
            With<Player>,
            Or<(Changed<TbaCombatant>, Changed<TbaProgress>, Added<Vitals>)>,
        ),
    >,
) {
    for (body, progress, mut vitals) in &mut players {
        let next_level = content
            .as_deref()
            .and_then(|content| content.classes.get(&progress.class))
            .map_or(0, |class| xp_threshold(class, progress.level + 1));
        vitals.set_if_neq(Vitals {
            hp: body.hp,
            max_hp: body.max_hp,
            mp: body.mana,
            max_mp: body.max_mana,
            mv: body.move_points,
            max_mv: body.max_move_points,
            level: progress.level,
            xp: progress.xp,
            max_xp: next_level,
        });
    }
}

/// The Circle half of the `score` sheet.
#[derive(Debug, Clone, Copy)]
pub struct TbaScore;

impl ScoreContributor for TbaScore {
    fn contribute(&self, world: &World, player: Entity, lines: &mut Vec<String>) {
        let Some(body) = world.get::<TbaCombatant>(player) else {
            return;
        };
        let alignment = world
            .get::<TbaAlignment>(player)
            .map_or(0, |alignment| alignment.0);
        lines.push(format!(
            "Movement: {}/{}  Armor class: {}/10  Alignment: {alignment}",
            body.move_points, body.max_move_points, body.armor_class
        ));
        lines.push(format!(
            "Hitroll: {}  Damroll: {}",
            body.hitroll, body.damroll
        ));
        lines.push(
            match body.position {
                Position::Dead => "You are DEAD!",
                Position::MortallyWounded => "You are mortally wounded!  You should seek help!",
                Position::Incapacitated => "You are incapacitated, slowly fading away...",
                Position::Stunned => "You are stunned!  You can't move!",
                Position::Sleeping => "You are sleeping.",
                Position::Resting => "You are resting.",
                Position::Sitting => "You are sitting.",
                Position::Fighting => "You are fighting.",
                Position::Standing => "You are standing.",
            }
            .to_owned(),
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn raw(line: &str) -> Option<String> {
        command_word(&PlayerInput::RawLine(line.to_owned()))
    }

    #[test]
    fn a_line_is_judged_by_the_command_it_stands_for() {
        assert_eq!(raw("n").as_deref(), Some("north"));
        assert_eq!(raw("attack goblin").as_deref(), Some("kill"));
        assert_eq!(raw("REST").as_deref(), Some("rest"));
        assert_eq!(raw("   "), None);
    }

    #[test]
    fn walking_needs_a_character_on_their_feet_and_out_of_a_fight() {
        let north = mobcmd::minimum_position("north").unwrap();
        for position in [Position::Sleeping, Position::Resting, Position::Fighting] {
            assert!(mobcmd::position_number(position) < north);
        }
        assert!(mobcmd::position_number(Position::Standing) >= north);
        let flee = mobcmd::minimum_position("flee").unwrap();
        assert!(mobcmd::position_number(Position::Fighting) >= flee);
    }

    #[test]
    fn rest_recovers_faster_and_sleep_fastest() {
        for caster in [false, true] {
            let standing = hourly_gain(Position::Standing, caster);
            let resting = hourly_gain(Position::Resting, caster);
            let sleeping = hourly_gain(Position::Sleeping, caster);
            assert!(standing.0 < resting.0 && resting.0 < sleeping.0);
            assert!(standing.1 < resting.1 && resting.1 < sleeping.1);
        }
    }
}
