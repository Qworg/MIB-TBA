//! Circle `follow` (issue #20).
//!
//! Party **membership**, invitations, the roster and party chat are the
//! stdlib's (D-05: `Party`/`InParty` and the `Command::Party*` family). This
//! module keeps the one Circle feature the stdlib does not model: a player
//! following another player. (stdlib `follower` is ownership of NPCs — pets,
//! summons — not player-follow-player.)
//!
//! [`TbaFollowing`] is private to the follower: who to chase and where the
//! leader was last seen. [`follow_system`] drags a follower into the leader's
//! new room only when it was standing where the leader just was, so a follower
//! that wandered off is never teleported.
//!
//! Circle's `group <player>` direct add and the `gtell`/`;` spellings are not
//! reproduced: the stdlib surface is `ginvite`/`gaccept` and `gsay`/`gt`. This
//! departure is recorded in `docs/runbook.md` §8.

use std::collections::HashMap;

use mib_core::prelude::*;
use mib_stdlib::dialogue::write_prompt;
use mib_stdlib::prelude::{Location, Player, Session, SessionState};

use crate::combat::commands::{deny, text};
use crate::dg::intake::commands::{DgClaimed, is_claimed};

/// `follow <target>` state on the follower entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Component)]
pub struct TbaFollowing {
    /// The entity being followed.
    pub leader: Entity,
    /// The room the leader was last known to occupy; a follower is only moved
    /// when it is standing where the leader just was.
    pub last_room: Entity,
}

/// One parsed follow command, before the target is resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowCommand {
    /// `follow [<player>]`; an empty target asks/answers who is followed.
    Follow { target: String },
    /// `unfollow`.
    Unfollow,
}

/// Parse a raw line as a follow command, or `None` when it is not one.
pub fn parse_follow_line(line: &str) -> Option<FollowCommand> {
    let line = line.trim();
    let (verb, rest) = split_first_word(line);
    match verb.to_ascii_lowercase().as_str() {
        "unfollow" => Some(FollowCommand::Unfollow),
        "follow" => Some(FollowCommand::Follow {
            target: rest.trim().to_owned(),
        }),
        _ => None,
    }
}

fn split_first_word(line: &str) -> (&str, &str) {
    match line.find(char::is_whitespace) {
        Some(index) => (&line[..index], line[index + 1..].trim()),
        None => (line, ""),
    }
}

/// The display name of a player (or `someone` when it is off-line).
fn player_name(entity: Entity, players: &Query<(Entity, &Player, &Location)>) -> String {
    players
        .iter()
        .find(|(candidate, _, _)| *candidate == entity)
        .map(|(_, player, _)| player.name.clone())
        .unwrap_or_else(|| "someone".to_owned())
}

/// Find a same-room player whose name contains `needle` (case-insensitive),
/// excluding `actor`.
fn find_player_in_room(
    actor: Entity,
    room: Entity,
    needle: &str,
    players: &Query<(Entity, &Player, &Location)>,
) -> Option<(Entity, String)> {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    players
        .iter()
        .find(|(entity, player, location)| {
            *entity != actor
                && location.room == room
                && player.name.to_lowercase().contains(&needle)
        })
        .map(|(entity, player, _)| (entity, player.name.clone()))
}

/// Would making `actor` follow `target` close a follow cycle?
fn would_loop(chain: &HashMap<Entity, Entity>, actor: Entity, target: Entity) -> bool {
    let mut cursor = target;
    for _ in 0..=chain.len() {
        match chain.get(&cursor) {
            Some(&next) if next == actor => return true,
            Some(&next) => cursor = next,
            None => return false,
        }
    }
    // A chain longer than the map means it already contains a cycle.
    true
}

/// `BridgeSet::Game`: translate the `follow`/`unfollow` raw lines into state.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_follow_commands(
    mut reader: MessageReader<CommandReceived>,
    claimed: Option<Res<DgClaimed>>,
    sessions: Query<&Session>,
    players: Query<(Entity, &Player, &Location)>,
    mut followers: Query<(Entity, &mut TbaFollowing)>,
    mut commands: Commands,
    mut output: MessageWriter<OutputEvent>,
) {
    for msg in reader.read() {
        let session = msg.session;
        let playing = sessions
            .get(session)
            .map(|session| session.state == SessionState::Playing)
            .unwrap_or(false);
        if !playing {
            continue;
        }
        if is_claimed(claimed.as_deref(), msg.id) {
            continue;
        }
        let PlayerInput::RawLine(line) = &msg.input else {
            continue;
        };
        let Some(command) = parse_follow_line(line) else {
            continue;
        };
        let Some(room) = players
            .get(session)
            .ok()
            .map(|(_, _, location)| location.room)
        else {
            continue;
        };
        match command {
            FollowCommand::Follow { target } if target.is_empty() => {
                match followers.get(session) {
                    Ok((_, following)) => {
                        let name = player_name(following.leader, &players);
                        output.write(text(session, format!("You are following {name}.")));
                    }
                    Err(_) => {
                        output.write(text(session, "Whom do you wish to follow?"));
                    }
                }
                write_prompt(&mut output, session);
            }
            FollowCommand::Follow { target } => {
                let Some((target_entity, target_name)) =
                    find_player_in_room(session, room, &target, &players)
                else {
                    deny(&mut output, session, "There is no such player here.");
                    continue;
                };
                if target_entity == session {
                    if followers.get(session).is_ok() {
                        commands.entity(session).remove::<TbaFollowing>();
                        output.write(text(session, "You are no longer following anyone."));
                    } else {
                        deny(&mut output, session, "You are already following yourself.");
                    }
                    write_prompt(&mut output, session);
                    continue;
                }
                let chain: HashMap<Entity, Entity> = followers
                    .iter()
                    .map(|(entity, following)| (entity, following.leader))
                    .collect();
                if would_loop(&chain, session, target_entity) {
                    deny(
                        &mut output,
                        session,
                        "Sorry, but following in loops is not allowed.",
                    );
                    continue;
                }
                match followers.get_mut(session) {
                    Ok((_, mut following)) => {
                        following.leader = target_entity;
                        following.last_room = room;
                    }
                    Err(_) => {
                        commands.entity(session).insert(TbaFollowing {
                            leader: target_entity,
                            last_room: room,
                        });
                    }
                }
                output.write(text(
                    session,
                    format!("You are now following {target_name}."),
                ));
                write_prompt(&mut output, session);
            }
            FollowCommand::Unfollow => {
                if followers.get(session).is_ok() {
                    commands.entity(session).remove::<TbaFollowing>();
                    output.write(text(session, "You are no longer following anyone."));
                } else {
                    deny(&mut output, session, "You are not following anyone.");
                }
                write_prompt(&mut output, session);
            }
        }
    }
}

/// `FixedUpdate`: move followers that were standing in the leader's previous
/// room into the leader's new room.
///
/// Conservative by design: a follower is only dragged when it is exactly where
/// the leader just was (`follower.room == following.last_room`). A follower
/// that wandered off is left where it is, and the anchor is updated to the
/// leader's new room so a later move cannot teleport it across the world.
///
/// `Location` is a Bevy relationship, so a move is an `insert` (the relationship
/// hook updates the room's `Occupants`); an in-place write would leave it stale.
pub fn follow_system(
    locations: Query<(Entity, &Location), Changed<Location>>,
    mut followers: Query<(Entity, &Location, &mut TbaFollowing)>,
    mut commands: Commands,
) {
    let changed: Vec<(Entity, Entity)> = locations
        .iter()
        .map(|(entity, location)| (entity, location.room))
        .collect();
    for (leader, room) in changed {
        for (follower, location, mut following) in &mut followers {
            if following.leader != leader {
                continue;
            }
            if location.room == following.last_room && location.room != room {
                commands.entity(follower).insert(Location { room });
            }
            following.last_room = room;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_follow_and_unfollow_only() {
        assert_eq!(
            parse_follow_line("follow Alice"),
            Some(FollowCommand::Follow {
                target: "Alice".to_owned()
            })
        );
        assert_eq!(
            parse_follow_line("  FOLLOW   Bob "),
            Some(FollowCommand::Follow {
                target: "Bob".to_owned()
            })
        );
        assert_eq!(
            parse_follow_line("follow"),
            Some(FollowCommand::Follow {
                target: String::new()
            })
        );
        assert_eq!(parse_follow_line("unfollow"), Some(FollowCommand::Unfollow));
        assert_eq!(parse_follow_line("group"), None);
        assert_eq!(parse_follow_line("gtell hi"), None);
    }
}
