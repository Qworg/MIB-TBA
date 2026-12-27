//! Which of the pack's commands the stdlib router must leave alone.
//!
//! The router answers every line it is given, if only with a prompt, and some
//! of the pack's words are its own commands (`kick` is a staff command, `offer`
//! a trade). [`take_pack_verbs`] runs last in `CommandSet::PreRoute` and marks
//! a line the pack answers as already routed: the router then skips it, and the
//! pack's handler, which reads everything not *claimed*, answers it alone.

use bevy::ecs::message::MessageCursor;
use mib_core::prelude::*;
use mib_stdlib::prelude::{Accounts, Location, Player};

use crate::content::SpecProc;
use crate::dg::intake::commands::{claim_id, playing_commands};
use crate::dg::out::send_to_char;
use crate::spec::TbaSpecProc;

/// Commands a pack handler always answers.
const ANSWERED: &[&str] = &[
    "cast",
    "list",
    "buy",
    "sell",
    "value",
    "social",
    "socials",
    "balance",
    "deposit",
    "withdraw",
    "practice",
    "skills",
    "time",
    "backstab",
    "kick",
    "bash",
    "rescue",
    "assist",
    "consider",
    "sneak",
    "hide",
    "pick_lock",
    "use",
    "recite",
    "fill",
    "pour",
    "junk",
    "donate",
    "gold",
    "where",
    "scan",
    "levels",
    "title",
    "split",
    "order",
    "enter",
    "reply",
    "track",
    "map",
    "save",
    "steal",
    "shout",
    "holler",
];

/// Commands the engine leaves to a genre module and Circle has no form of
/// (`use`, for wands and staves, is not modelled).
const UNKNOWN: &[&str] = &[
    "skill", "craft", "recipes", "repair", "recall", "advance", "retreat",
];

/// Whether `line` is a staff member's `kick <player>`: the engine's command to
/// disconnect someone, not the skill. Staff who name nobody online still kick
/// what stands in front of them.
pub fn is_staff_kick<'a>(
    accounts: Option<&Accounts>,
    actor: Option<&Player>,
    target: &str,
    mut online: impl Iterator<Item = &'a Player>,
) -> bool {
    let (Some(accounts), Some(actor)) = (accounts, actor) else {
        return false;
    };
    accounts.allows(actor.account_id, "admin.kick")
        && online.any(|player| player.name.eq_ignore_ascii_case(target))
}

/// Whether a receptionist or cryogenicist stands in the player's room.
fn receptionist_here(world: &mut World, player: Entity) -> bool {
    let Some(room) = world.get::<Location>(player).map(|location| location.room) else {
        return false;
    };
    let mut query = world.query::<(&TbaSpecProc, &Location)>();
    query.iter(world).any(|(proc, location)| {
        location.room == room && matches!(proc.0, SpecProc::Receptionist | SpecProc::Cryogenicist)
    })
}

/// `CommandSet::PreRoute`, after every interceptor: see the module docs.
pub fn take_pack_verbs(world: &mut World, mut cursor: Local<MessageCursor<CommandReceived>>) {
    for msg in playing_commands(world, &mut cursor) {
        let PlayerInput::RawLine(line) = &msg.input else {
            continue;
        };
        let handled = world
            .get_resource::<HandledCommands>()
            .is_some_and(|handled| handled.is_handled(msg.id));
        if handled {
            continue;
        }
        let mut words = line.split_whitespace();
        let word = words.next().unwrap_or_default().to_lowercase();
        let refusal = match word.as_str() {
            "report" | "leave" if line.split_whitespace().nth(1).is_none() => None,
            "kick" => {
                let target = words.next().unwrap_or_default();
                let mut players = world.query::<&Player>();
                if is_staff_kick(
                    world.get_resource::<Accounts>(),
                    world.get::<Player>(msg.session),
                    target,
                    players.iter(world),
                ) {
                    continue;
                }
                None
            }
            "offer" | "rent" => {
                if receptionist_here(world, msg.session) {
                    None
                } else if word == "offer" {
                    // Elsewhere `offer` is the engine's trade command.
                    continue;
                } else {
                    Some("Sorry, but you cannot do that here!\r\n")
                }
            }
            "train" => Some("Find your guildmaster, and `practice` there.\r\n"),
            word if UNKNOWN.contains(&word) => Some("Huh!?!\r\n"),
            word if ANSWERED.contains(&word) => None,
            _ => continue,
        };
        if let Some(refusal) = refusal {
            send_to_char(world, msg.session, refusal);
            claim_id(world, msg.id, msg.session);
        } else if let Some(mut handled) = world.get_resource_mut::<HandledCommands>() {
            handled.mark_routed(msg.id);
        }
    }
}
