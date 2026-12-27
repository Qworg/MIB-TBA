//! The player commands Circle has that the engine's fixed grammar does not:
//! `gold`, `where`, `scan`, `levels`, `title`, `split`, `report`, `order`,
//! `enter`, `leave`, `reply` and `track`, plus the last-tell record `reply`
//! needs.
//!
//! Each is ported from its `ACMD` routine in tbaMUD: `do_gold`, `do_where`,
//! `do_scan`, `do_levels`, `do_title`, `do_split`, `do_report`, `do_order`
//! (`act.other.c`, `act.informative.c`, `act.offensive.c`), `do_enter` and
//! `do_leave` (`act.movement.c`), `do_reply` (`act.comm.c`) and `do_track`
//! (`graph.c`). The pack has no sex, so level titles use the C's neutral/male
//! table and pronouns are neutral `they`. `report` with arguments is the
//! engine's staff report and is left to the router; only a bare `report` is
//! Circle's group health report.
//!
//! "Zone" is the `tba.zones` range holding the room number; "inside" is the
//! room's `inside` sector (the converter's `ROOM_INDOORS`).

use std::collections::{HashSet, VecDeque};

use bevy::ecs::message::MessageCursor;
use mib_core::prelude::*;
use mib_protocol::prelude::ExitKey;
use mib_stdlib::content::{ItemTag, Sector};
use mib_stdlib::prelude::{
    CarriedBy, Concealment, Doors, Exits, InParty, Item, Location, Npc, NpcKey, Party, Perceiver,
    Perception, Player, Room, RoomState, RoomTag, Session, SessionState, Wallet, perceive,
};

use crate::combat::{TbaCombatant, TbaProgress, TbaRng};
use crate::content::ItemAffectFlag;
use crate::dg::chardata::{TbaCharExtras, TbaDgAffects};
use crate::dg::host::exit_key;
use crate::dg::intake::commands::{claim_id, is_claimed, playing_commands};
use crate::dg::mobcmd;
use crate::dg::out::send_to_char;
use crate::dg::with_host;
use crate::module::TbaContent;
use crate::practice::TbaPractice;

/// The last player a character told (`GET_LAST_TELL`), for `reply`.
#[derive(Component, Debug, Clone, Copy)]
pub struct TbaLastTell(pub Entity);

/// `LVL_IMMORT`.
const LVL_IMMORT: u32 = 31;
/// `MAX_TITLE_LENGTH`.
const MAX_TITLE_LENGTH: usize = 80;
/// `DIR_COUNT`.
const DIR_COUNT: usize = 10;
/// The C's `dirs[]`, in `NORTH`..`SOUTHWEST` order.
const DIRS: [&str; DIR_COUNT] = [
    "north",
    "east",
    "south",
    "west",
    "up",
    "down",
    "northwest",
    "northeast",
    "southeast",
    "southwest",
];

/// The C's `how_far[]` for `list_scanned_chars`.
const HOW_FAR: [&str; 3] = ["close by", "a ways off", "far off to the"];

/// The player command animation. One exclusive system reads the frame's
/// commands after the router, so each command sees the live world.
pub fn handle_player_commands(
    world: &mut World,
    mut cursor: Local<MessageCursor<CommandReceived>>,
) {
    let messages = playing_commands(world, &mut cursor);
    for msg in messages {
        if is_claimed(world.get_resource::<HandledCommands>(), msg.id) {
            continue;
        }
        let line = match &msg.input {
            PlayerInput::RawLine(line) => line.as_str().to_owned(),
            PlayerInput::Command(Command::Custom { verb, args }) => {
                format!("{verb} {}", args.join(" "))
            }
            _ => continue,
        };
        let trimmed = line.trim();
        let (verb, rest) = trimmed
            .split_once(char::is_whitespace)
            .map_or((trimmed, ""), |(verb, rest)| (verb, rest.trim()));
        let verb = verb.to_ascii_lowercase();
        let session = msg.session;
        // `tell`, `whisper` and `ask` are the engine's commands; remember who
        // the speaker told so `reply` has a target.
        if matches!(verb.as_str(), "tell" | "whisper" | "ask") {
            record_last_tell(world, session, rest);
            continue;
        }
        let handled = match verb.as_str() {
            "gold" => cmd_gold(world, session),
            "where" => cmd_where(world, session, rest),
            "scan" => cmd_scan(world, session),
            "levels" => cmd_levels(world, session, rest),
            "title" => cmd_title(world, session, rest),
            "split" => cmd_split(world, session, rest),
            "report" if rest.is_empty() => cmd_report(world, session),
            "order" => cmd_order(world, session, rest),
            "enter" => cmd_enter(world, session, rest),
            "leave" if rest.is_empty() => cmd_leave(world, session),
            "reply" => cmd_reply(world, session, rest),
            "track" => cmd_track(world, session, rest),
            _ => false,
        };
        if handled {
            claim_id(world, msg.id, session);
        }
    }
}

/// The display name of a character entity.
fn name_of(world: &World, entity: Entity) -> String {
    if let Some(player) = world.get::<Player>(entity) {
        return player.name.clone();
    }
    world
        .get::<Npc>(entity)
        .map(|npc| npc.name.clone())
        .unwrap_or_else(|| "someone".to_owned())
}

/// The entity's room, if it is in the world.
fn room_of(world: &World, entity: Entity) -> Option<Entity> {
    world.get::<Location>(entity).map(|location| location.room)
}

/// Whether `viewer` can perceive `target` through the engine's concealment
/// rule (darkness is handled by the callers that need it).
fn can_see(world: &World, viewer: Entity, target: Entity) -> bool {
    let observer = Perceiver::from_perception(world.get::<Perception>(viewer), true);
    let concealment = world
        .get::<Concealment>(target)
        .copied()
        .unwrap_or_default();
    perceive(&observer, &concealment, false)
}

/// The `(zone number, zone name)` holding `room`.
fn zone_of_room(world: &World, room: Entity) -> (Option<u32>, String) {
    let Some(data) = world.get::<Room>(room) else {
        return (None, String::new());
    };
    if let Some(content) = world.get_resource::<TbaContent>()
        && let Some((number, zone)) = content
            .zones
            .iter()
            .find(|(_, zone)| data.num >= zone.bot && data.num <= zone.top)
    {
        return (Some(*number), zone.name.clone());
    }
    (None, data.area.to_string())
}

/// Whether a room is dark, from its authored tags and runtime overrides.
fn room_is_dark(world: &World, room: Entity) -> bool {
    let Some(data) = world.get::<Room>(room) else {
        return false;
    };
    match world.get::<RoomState>(room) {
        Some(state) => data.effective_flags(state).contains(&RoomTag::Dark),
        None => data.tags.contains(&RoomTag::Dark),
    }
}

/// Whether a character carries a light source (`ItemTag::LightSource`).
fn has_light(world: &World, ch: Entity) -> bool {
    let Some(mut query) = world.try_query::<(&Item, &CarriedBy)>() else {
        return false;
    };
    query
        .iter(world)
        .any(|(item, carried)| carried.0 == ch && item.tags.contains(&ItemTag::LightSource))
}

/// Whether an exit exists, is not hidden, and its door is not closed/locked.
fn exit_open(world: &World, room: Entity, key: ExitKey) -> Option<Entity> {
    let exits = world.get::<Exits>(room)?;
    let destination = *exits.map.get(&key)?;
    if exits.hidden.contains(&key) {
        return None;
    }
    if let Some(door) = world
        .get::<Doors>(room)
        .and_then(|doors| doors.by_dir.get(&key))
    {
        let (closed, locked) = world
            .get::<RoomState>(room)
            .and_then(|state| state.doors.get(&key))
            .map_or((door.default_closed, door.default_locked), |state| {
                (state.closed, state.locked)
            });
        if closed || locked {
            return None;
        }
    }
    Some(destination)
}

/// Whether a room is indoors (its sector is `inside`).
fn room_is_indoors(world: &World, room: Entity) -> bool {
    world
        .get::<Room>(room)
        .is_some_and(|room| room.sector == Sector::Inside)
}

/// `do_gold`.
fn cmd_gold(world: &mut World, session: Entity) -> bool {
    if world.get::<Player>(session).is_none() {
        return false;
    }
    let gold = world.get::<Wallet>(session).map_or(0, |wallet| wallet.gold);
    let line = match gold {
        0 => "You're broke!".to_owned(),
        1 => "You have one miserable little gold coin.".to_owned(),
        n => format!("You have {n} gold coins."),
    };
    send_to_char(world, session, &line);
    true
}

/// `do_where`, the mortal branch (`perform_mortal_where`).
fn cmd_where(world: &mut World, session: Entity, arg: &str) -> bool {
    let Some(here) = room_of(world, session) else {
        return false;
    };
    let Some(here_zone) = zone_of_room(world, here).0 else {
        send_to_char(world, session, "Nobody around by that name.");
        return true;
    };
    let needle = arg.split_whitespace().next().unwrap_or("").to_lowercase();
    let all_players: Vec<(Entity, String)> = world
        .query::<(Entity, &Player)>()
        .iter(world)
        .map(|(entity, player)| (entity, player.name.clone()))
        .collect();
    if needle.is_empty() {
        let zone_name = zone_of_room(world, here).1;
        send_to_char(world, session, &format!("Players in {zone_name}."));
        send_to_char(world, session, "--------------------");
        for (entity, name) in all_players {
            if entity == session {
                continue;
            }
            let playing = world
                .get::<Session>(entity)
                .is_some_and(|session| session.state == SessionState::Playing);
            if !playing {
                continue;
            }
            let Some(room) = room_of(world, entity) else {
                continue;
            };
            if zone_of_room(world, room).0 != Some(here_zone) || !can_see(world, session, entity) {
                continue;
            }
            let room_name = world
                .get::<Room>(room)
                .map(|room| room.name.clone())
                .unwrap_or_default();
            send_to_char(world, session, &format!("{:<20} - {room_name}", name));
        }
        return true;
    }
    // `character_list`: players first, then NPCs, matching the C's linked list
    // order (newest first) closely enough for a name lookup.
    let mut found: Option<(String, Entity)> = None;
    for (entity, name) in &all_players {
        if *entity == session {
            continue;
        }
        let Some(room) = room_of(world, *entity) else {
            continue;
        };
        if zone_of_room(world, room).0 != Some(here_zone) || !can_see(world, session, *entity) {
            continue;
        }
        if name_matches_simple(needle.as_str(), name) {
            found = Some((name.clone(), room));
            break;
        }
    }
    if found.is_none() {
        let mut npcs = world
            .query::<(Entity, &Npc)>()
            .iter(world)
            .map(|(e, n)| (e, n.name.clone()))
            .collect::<Vec<_>>();
        npcs.sort_by_key(|(entity, _)| {
            std::cmp::Reverse(
                world
                    .get::<crate::dg::ids::DgOrder>(*entity)
                    .map_or(0, |order| order.0),
            )
        });
        for (entity, name) in npcs {
            let Some(room) = room_of(world, entity) else {
                continue;
            };
            if zone_of_room(world, room).0 != Some(here_zone) || !can_see(world, session, entity) {
                continue;
            }
            let keywords = world
                .get::<NpcKey>(entity)
                .and_then(|key| {
                    world
                        .get_resource::<TbaContent>()
                        .and_then(|content| content.npc_stats.get(&key.0))
                })
                .map(|stats| stats.keywords.join(" "))
                .unwrap_or_default();
            if name_matches_simple(needle.as_str(), &name)
                || name_matches_simple(needle.as_str(), &keywords)
            {
                found = Some((name, room));
                break;
            }
        }
    }
    if let Some((name, room)) = found {
        let room_name = world
            .get::<Room>(room)
            .map(|room| room.name.clone())
            .unwrap_or_default();
        send_to_char(world, session, &format!("{:<25} - {room_name}", name));
    } else {
        send_to_char(world, session, "Nobody around by that name.");
    }
    true
}

/// `do_scan`.
fn cmd_scan(world: &mut World, session: Entity) -> bool {
    let Some(here) = room_of(world, session) else {
        return false;
    };
    let mut found = false;
    for (door, direction) in DIRS.iter().enumerate() {
        let Some(key) = exit_key(door) else {
            continue;
        };
        let mut scanned = here;
        for range in 1..=3usize {
            let Some(next) = exit_open(world, scanned, key) else {
                break;
            };
            scanned = next;
            if room_is_dark(world, scanned) && !has_light(world, session) {
                let people = !world
                    .query::<&Location>()
                    .iter(world)
                    .filter(|location| location.room == scanned)
                    .collect::<Vec<_>>()
                    .is_empty();
                let line = if people {
                    format!("{direction}: It's too dark to see, but you can hear shuffling.")
                } else {
                    format!("{direction}: It is too dark to see anything.")
                };
                send_to_char(world, session, &line);
                found = true;
                continue;
            }
            let occupants: Vec<(Entity, String)> = {
                let mut list = Vec::new();
                for (entity, name) in world
                    .query::<(Entity, &Player)>()
                    .iter(world)
                    .map(|(e, p)| (e, p.name.clone()))
                {
                    if room_of(world, entity) == Some(scanned) && can_see(world, session, entity) {
                        list.push((entity, name));
                    }
                }
                for (entity, name) in world
                    .query::<(Entity, &Npc)>()
                    .iter(world)
                    .map(|(e, n)| (e, n.name.clone()))
                {
                    if room_of(world, entity) == Some(scanned) && can_see(world, session, entity) {
                        list.push((entity, name));
                    }
                }
                list
            };
            if !occupants.is_empty() {
                let names: Vec<String> = occupants.into_iter().map(|(_, name)| name).collect();
                let joined = match names.len() {
                    1 => names[0].clone(),
                    2 => format!("{} and {}", names[0], names[1]),
                    _ => {
                        let last = names[names.len() - 1].clone();
                        format!("{} and {}", names[..names.len() - 1].join(", "), last)
                    }
                };
                send_to_char(
                    world,
                    session,
                    &format!("You see {joined} {} {direction}.", HOW_FAR[range - 1]),
                );
                found = true;
            }
        }
    }
    if !found {
        send_to_char(world, session, "You don't see anything nearby!");
    }
    true
}

/// `do_levels`.
fn cmd_levels(world: &mut World, session: Entity, arg: &str) -> bool {
    let Some(progress) = world.get::<TbaProgress>(session).cloned() else {
        return false;
    };
    let content = world
        .get_resource::<TbaContent>()
        .cloned()
        .unwrap_or_default();
    let class = content.classes.get(progress.class.as_str()).cloned();
    let mut min_lev: i32 = 1;
    let mut max_lev: i32 = LVL_IMMORT as i32;
    let arg = arg.split_whitespace().next().unwrap_or("");
    if !arg.is_empty() {
        if !arg.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            send_to_char(world, session, "Usage: levels [<min>-<max> | <range>]");
            send_to_char(world, session, "");
            send_to_char(world, session, "Displays exp required for levels.");
            send_to_char(world, session, "levels       - shows all levels (1-30)");
            send_to_char(
                world,
                session,
                "levels 5     - shows 5 levels either side of your current level",
            );
            send_to_char(world, session, "levels 10-40 - shows level 10 to level 40");
            return true;
        }
        let (first, second) = match arg.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (arg, None),
        };
        let parsed_first = first.parse::<i32>().unwrap_or(0);
        if let Some(second) = second {
            let parsed_second = second.parse::<i32>().unwrap_or(0);
            min_lev = parsed_first.max(1);
            max_lev = (parsed_second + 1).min(LVL_IMMORT as i32);
        } else {
            let val = parsed_first;
            max_lev = ((progress.level as i32) + val).min(LVL_IMMORT as i32);
            min_lev = ((progress.level as i32) - val).max(1);
        }
    }
    let level_exp = |level: i32| -> u64 {
        usize::try_from(level)
            .ok()
            .and_then(|i| {
                class
                    .as_ref()
                    .and_then(|class| class.xp_table.get(i).copied())
            })
            .unwrap_or(0)
    };
    let mut out = String::new();
    for level in min_lev..max_lev {
        let next = level_exp(level + 1).saturating_sub(1);
        let title = title_male(progress.class.as_str(), u32::try_from(level).unwrap_or(0));
        out.push_str(&format!(
            "[{:2}] {:8}-{:<8} : {}\n",
            level,
            level_exp(level),
            next,
            title
        ));
    }
    if max_lev == LVL_IMMORT as i32 {
        out.push_str(&format!(
            "[{:2}] {:8}          : Immortality\n",
            LVL_IMMORT,
            level_exp(LVL_IMMORT as i32)
        ));
    }
    for line in out.lines() {
        send_to_char(world, session, line);
    }
    true
}

/// The C's male/neutral default title (`title_male`, `class.c:1850`).
fn title_male(class: &str, level: u32) -> &'static str {
    if level == 0 {
        return "the Man";
    }
    if level == LVL_IMMORT {
        return match class {
            "magic_user" => "the Immortal Warlock",
            "cleric" => "the Immortal Cardinal",
            "thief" => "the Immortal Assassin",
            "warrior" => "the Immortal Warlord",
            _ => "the Classless",
        };
    }
    let titles: &[&str] = match class {
        "magic_user" => &[
            "the Apprentice of Magic",
            "the Spell Student",
            "the Scholar of Magic",
            "the Delver in Spells",
            "the Medium of Magic",
            "the Scribe of Magic",
            "the Seer",
            "the Sage",
            "the Illusionist",
            "the Abjurer",
            "the Invoker",
            "the Enchanter",
            "the Conjurer",
            "the Magician",
            "the Creator",
            "the Savant",
            "the Magus",
            "the Wizard",
            "the Warlock",
            "the Sorcerer",
            "the Necromancer",
            "the Thaumaturge",
            "the Student of the Occult",
            "the Disciple of the Uncanny",
            "the Minor Elemental",
            "the Greater Elemental",
            "the Crafter of Magics",
            "the Shaman",
            "the Keeper of Talismans",
            "the Archmage",
        ],
        "cleric" => &[
            "the Believer",
            "the Attendant",
            "the Acolyte",
            "the Novice",
            "the Missionary",
            "the Adept",
            "the Deacon",
            "the Vicar",
            "the Priest",
            "the Minister",
            "the Canon",
            "the Levite",
            "the Curate",
            "the Monk",
            "the Healer",
            "the Chaplain",
            "the Expositor",
            "the Bishop",
            "the Arch Bishop",
            "the Patriarch",
        ],
        "thief" => &[
            "the Pilferer",
            "the Footpad",
            "the Filcher",
            "the Pick-Pocket",
            "the Sneak",
            "the Pincher",
            "the Cut-Purse",
            "the Snatcher",
            "the Sharper",
            "the Rogue",
            "the Robber",
            "the Magsman",
            "the Highwayman",
            "the Burglar",
            "the Thief",
            "the Knifer",
            "the Quick-Blade",
            "the Killer",
            "the Brigand",
            "the Cut-Throat",
        ],
        "warrior" => &[
            "the Swordpupil",
            "the Recruit",
            "the Sentry",
            "the Fighter",
            "the Soldier",
            "the Warrior",
            "the Veteran",
            "the Swordsman",
            "the Fencer",
            "the Combatant",
            "the Hero",
            "the Myrmidon",
            "the Swashbuckler",
            "the Mercenary",
            "the Swordmaster",
            "the Lieutenant",
            "the Champion",
            "the Dragoon",
            "the Cavalier",
            "the Knight",
        ],
        _ => return "the Classless",
    };
    let index = usize::try_from(level.saturating_sub(1)).unwrap_or(usize::MAX);
    let fallback = match class {
        "magic_user" => "the Mage",
        "cleric" => "the Cleric",
        "thief" => "the Thief",
        "warrior" => "the Warrior",
        _ => "the Classless",
    };
    titles.get(index).copied().unwrap_or(fallback)
}

/// `do_title`.
fn cmd_title(world: &mut World, session: Entity, arg: &str) -> bool {
    if world.get::<Player>(session).is_none() {
        return false;
    }
    let mut title = arg.trim().to_owned();
    // `delete_doubledollar`.
    let mut cleaned = String::with_capacity(title.len());
    let mut chars = title.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '$' && chars.peek() == Some(&'$') {
            chars.next();
        }
        cleaned.push(ch);
    }
    title = cleaned;
    // `parse_at`: a single @ becomes a tab, @@ stays.
    let mut parsed = String::with_capacity(title.len());
    let mut chars = title.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '@' {
            if chars.peek() == Some(&'@') {
                chars.next();
                parsed.push_str("@@");
            } else {
                parsed.push('\t');
            }
        } else {
            parsed.push(ch);
        }
    }
    if parsed.contains('(') || parsed.contains(')') {
        send_to_char(
            world,
            session,
            "Titles can't contain the ( or ) characters.",
        );
        return true;
    }
    if parsed.len() > MAX_TITLE_LENGTH {
        send_to_char(
            world,
            session,
            &format!("Sorry, titles can't be longer than {MAX_TITLE_LENGTH} characters."),
        );
        return true;
    }
    if world.get::<TbaCharExtras>(session).is_none() {
        world.entity_mut(session).insert(TbaCharExtras::default());
    }
    if let Some(mut extras) = world.get_mut::<TbaCharExtras>(session) {
        extras.title = Some(parsed.clone());
    }
    let name = name_of(world, session);
    let space = if parsed.is_empty() { "" } else { " " };
    send_to_char(
        world,
        session,
        &format!("Okay, you're now {name}{space}{parsed}."),
    );
    true
}

/// The same-room party members of `session`, if it is in a party.
fn party_members_here(world: &World, session: Entity) -> Vec<Entity> {
    let Some(link) = world.get::<InParty>(session) else {
        return Vec::new();
    };
    let Some(party) = world.get::<Party>(link.0) else {
        return Vec::new();
    };
    let members = party.members.clone();
    let Some(room) = room_of(world, session) else {
        return Vec::new();
    };
    members
        .into_iter()
        .filter(|member| {
            world.get::<Player>(*member).is_some()
                && world
                    .get::<Session>(*member)
                    .is_some_and(|session| session.state == SessionState::Playing)
                && room_of(world, *member) == Some(room)
        })
        .collect()
}

/// `do_split`.
fn cmd_split(world: &mut World, session: Entity, arg: &str) -> bool {
    if world.get::<Player>(session).is_none() {
        return false;
    }
    let word = arg.split_whitespace().next().unwrap_or("");
    let Ok(amount) = word.parse::<i64>() else {
        send_to_char(
            world,
            session,
            "How many coins do you wish to split with your group?",
        );
        return true;
    };
    if amount <= 0 {
        send_to_char(world, session, "Sorry, you can't do that.");
        return true;
    }
    let gold = world.get::<Wallet>(session).map_or(0, |wallet| wallet.gold);
    if amount as u64 > gold {
        send_to_char(
            world,
            session,
            "You don't seem to have that much gold to split.",
        );
        return true;
    }
    let members = party_members_here(world, session);
    let num = members.len() as i64;
    let has_party = world.get::<InParty>(session).is_some()
        && world
            .get::<InParty>(session)
            .and_then(|link| world.get::<Party>(link.0))
            .is_some();
    if num == 0 || !has_party {
        send_to_char(world, session, "With whom do you wish to share your gold?");
        return true;
    }
    let share = amount / num;
    let rest = amount % num;
    let _ = gold;
    let actor_name = name_of(world, session);
    if let Some(mut wallet) = world.get_mut::<Wallet>(session) {
        wallet.gold = wallet
            .gold
            .saturating_sub((share * (num - 1)).max(0) as u64);
    }
    let mut message = format!("{actor_name} splits {amount} coins; you receive {share}.");
    if rest != 0 {
        message.push_str(&format!(
            " {rest} coin{} {} not splitable, so {actor_name} keeps the money.",
            if rest == 1 { "" } else { "s" },
            if rest == 1 { "was" } else { "were" }
        ));
    }
    for member in &members {
        if *member == session {
            continue;
        }
        if let Some(mut wallet) = world.get_mut::<Wallet>(*member) {
            wallet.gold = wallet.gold.saturating_add(share.max(0) as u64);
        }
        send_to_char(world, *member, &message);
    }
    send_to_char(
        world,
        session,
        &format!("You split {amount} coins among {num} members -- {share} coins each."),
    );
    if rest != 0 {
        send_to_char(
            world,
            session,
            &format!(
                "{rest} coin{} {} not splitable, so you keep the money.",
                if rest == 1 { "" } else { "s" },
                if rest == 1 { "was" } else { "were" }
            ),
        );
    }
    true
}

/// `do_report`.
fn cmd_report(world: &mut World, session: Entity) -> bool {
    if world.get::<Player>(session).is_none() {
        return false;
    }
    let Some(link) = world.get::<InParty>(session) else {
        send_to_char(world, session, "But you are not a member of any group!");
        return true;
    };
    let Some(party) = world.get::<Party>(link.0) else {
        send_to_char(world, session, "But you are not a member of any group!");
        return true;
    };
    let members = party.members.clone();
    let Some(body) = world.get::<TbaCombatant>(session).cloned() else {
        return true;
    };
    let name = name_of(world, session);
    let line = format!(
        "{name} reports: {}/{}H, {}/{}M, {}/{}V",
        body.hp, body.max_hp, body.mana, body.max_mana, body.move_points, body.max_move_points
    );
    for member in members {
        send_to_char(world, member, &line);
    }
    true
}

/// `do_order`.
fn cmd_order(world: &mut World, session: Entity, arg: &str) -> bool {
    let mut words = arg.splitn(2, char::is_whitespace);
    let name = words.next().unwrap_or("").trim();
    let message = words.next().unwrap_or("").trim();
    if name.is_empty() || message.is_empty() {
        send_to_char(world, session, "Order who to do what?");
        return true;
    }
    let needle = name.to_lowercase();
    let followers_word = !needle.is_empty() && "followers".starts_with(&needle);
    let target = if followers_word {
        None
    } else {
        let found = world
            .get::<Location>(session)
            .map(|location| location.room)
            .and_then(|room| {
                let mut query = world.query::<(Entity, &Npc, &Location)>();
                let npc = query
                    .iter(world)
                    .find(|(_, npc, location)| {
                        location.room == room && npc.name.to_lowercase().contains(&needle)
                    })
                    .map(|(entity, _, _)| entity);
                if npc.is_some() {
                    return npc;
                }
                let mut players = world.query::<(Entity, &Player, &Location)>();
                players
                    .iter(world)
                    .find(|(_, player, location)| {
                        location.room == room
                            && (player.name.eq_ignore_ascii_case(name)
                                || player.name.to_lowercase().starts_with(&needle))
                    })
                    .map(|(entity, _, _)| entity)
            });
        let Some(target) = found else {
            send_to_char(world, session, "That person isn't here.");
            return true;
        };
        Some(target)
    };
    if target == Some(session) {
        send_to_char(world, session, "You obviously suffer from skitzofrenia.");
        return true;
    }
    let actor_name = name_of(world, session);
    if let Some(target) = target {
        let target_name = name_of(world, target);
        send_to_char(
            world,
            target,
            &format!("{actor_name} orders you to '{message}'"),
        );
        let room = room_of(world, session);
        if let Some(room) = room {
            let mut others = Vec::new();
            for (entity, _, location) in world.query::<(Entity, &Player, &Location)>().iter(world) {
                if location.room == room && entity != session && entity != target {
                    others.push(entity);
                }
            }
            for other in others {
                send_to_char(
                    world,
                    other,
                    &format!("{actor_name} gives {target_name} an order."),
                );
            }
        }
        let following = with_host(world, |host| {
            let Some(ch) = host.uid(session) else {
                return false;
            };
            let Some(vict) = host.uid(target) else {
                return false;
            };
            crate::dg::mobcmd::world::master(host, vict) == Some(ch)
        });
        if following && world.get::<Npc>(target).is_some() {
            send_to_char(world, session, "Okay.");
            with_host(world, |host| {
                if let (Some(ch), Some(vict)) = (host.uid(session), host.uid(target)) {
                    mobcmd::mud_command(host, vict, message);
                    let _ = ch;
                }
            });
        } else {
            send_to_char(
                world,
                session,
                &format!("{target_name} has an indifferent look."),
            );
        }
        return true;
    }
    // `order followers`.
    if let Some(room) = room_of(world, session) {
        let mut others = Vec::new();
        for (entity, _, location) in world.query::<(Entity, &Player, &Location)>().iter(world) {
            if location.room == room && entity != session {
                others.push(entity);
            }
        }
        for other in others {
            send_to_char(
                world,
                other,
                &format!("{actor_name} issues the order '{message}'."),
            );
        }
    }
    let followers: Vec<Entity> = {
        let my_room = room_of(world, session);
        let Some(mut query) = world.try_query::<(Entity, &mib_stdlib::prelude::Following)>() else {
            return true;
        };
        query
            .iter(world)
            .filter(|(entity, following)| {
                following.leader == session
                    && room_of(world, *entity).is_some()
                    && room_of(world, *entity) == my_room
            })
            .map(|(entity, _)| entity)
            .collect()
    };
    if followers.is_empty() {
        send_to_char(world, session, "Nobody here is a loyal subject of yours!");
    } else {
        send_to_char(world, session, "Okay.");
        with_host(world, |host| {
            for follower in followers {
                if let Some(uid) = host.uid(follower) {
                    mobcmd::mud_command(host, uid, message);
                }
            }
        });
    }
    true
}

/// `do_enter`.
fn cmd_enter(world: &mut World, session: Entity, arg: &str) -> bool {
    let Some(room) = room_of(world, session) else {
        return false;
    };
    let arg = arg.split_whitespace().next().unwrap_or("").to_lowercase();
    if !arg.is_empty() {
        for door in 0..DIR_COUNT {
            let Some(key) = exit_key(door) else {
                continue;
            };
            let Some(door_def) = world
                .get::<Doors>(room)
                .and_then(|doors| doors.by_dir.get(&key))
            else {
                continue;
            };
            let matches = door_def
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&arg));
            if matches {
                return move_direction(world, session, door);
            }
        }
        send_to_char(world, session, &format!("There is no {arg} here."));
        return true;
    }
    if room_is_indoors(world, room) {
        send_to_char(world, session, "You are already indoors.");
        return true;
    }
    for door in 0..DIR_COUNT {
        let Some(key) = exit_key(door) else {
            continue;
        };
        let Some(destination) = exit_open(world, room, key) else {
            continue;
        };
        if room_is_indoors(world, destination) {
            return move_direction(world, session, door);
        }
    }
    send_to_char(world, session, "You can't seem to find anything to enter.");
    true
}

/// `do_leave`.
fn cmd_leave(world: &mut World, session: Entity) -> bool {
    let Some(room) = room_of(world, session) else {
        return false;
    };
    if !room_is_indoors(world, room) {
        send_to_char(world, session, "You are outside.. where do you want to go?");
        return true;
    }
    for door in 0..DIR_COUNT {
        let Some(key) = exit_key(door) else {
            continue;
        };
        let Some(destination) = exit_open(world, room, key) else {
            continue;
        };
        if !room_is_indoors(world, destination) {
            return move_direction(world, session, door);
        }
    }
    send_to_char(world, session, "I see no obvious exits to the outside.");
    true
}

/// Walk `session` through the direction exit with `perform_move`, then show
/// the room it arrives in.
fn move_direction(world: &mut World, session: Entity, door: usize) -> bool {
    let moved = with_host(world, |host| {
        let Some(ch) = host.uid(session) else {
            return false;
        };
        if host.world.get::<Npc>(session).is_some() {
            return false;
        }
        crate::dg::mobcmd::movement::perform_move(host, ch, door)
    });
    if moved && let Some(room) = room_of(world, session) {
        let text = crate::dg::intake::movement::describe_room(world, room);
        send_to_char(world, session, &text);
    }
    true
}

/// Record the target of a `tell`/`whisper`/`ask` for `reply`.
fn record_last_tell(world: &mut World, session: Entity, rest: &str) {
    let mut words = rest.split_whitespace();
    let Some(target) = words.next() else {
        return;
    };
    let Some(target_entity) = world
        .query::<(Entity, &Player)>()
        .iter(world)
        .find(|(_, player)| player.name.eq_ignore_ascii_case(target))
        .map(|(entity, _)| entity)
    else {
        return;
    };
    if world.get::<Player>(session).is_none() {
        return;
    }
    world.entity_mut(session).insert(TbaLastTell(target_entity));
}

/// `do_reply`.
fn cmd_reply(world: &mut World, session: Entity, arg: &str) -> bool {
    if world.get::<Player>(session).is_none() {
        return false;
    }
    let Some(TbaLastTell(target)) = world.get::<TbaLastTell>(session).copied() else {
        send_to_char(world, session, "You have nobody to reply to!");
        return true;
    };
    if arg.trim().is_empty() {
        send_to_char(world, session, "What is your reply?");
        return true;
    }
    let still_here = world.get::<Player>(target).is_some()
        && world
            .get::<Session>(target)
            .is_some_and(|session| session.state == SessionState::Playing);
    if !still_here {
        send_to_char(world, session, "That player is no longer here.");
        return true;
    }
    let target_name = name_of(world, target);
    let my_name = name_of(world, session);
    let text = arg.trim();
    output_chat(
        world,
        session,
        &format!("You tell {target_name}, \"{text}\""),
    );
    output_chat(world, target, &format!("{my_name} tells you, \"{text}\""));
    true
}

/// One Chat-channel output line through the engine's message queue.
fn output_chat(world: &mut World, session: Entity, text: &str) {
    if let Some(mut output) = world.get_resource_mut::<Messages<OutputEvent>>() {
        output.write(OutputEvent {
            session,
            payload: OutboundPayload::text(TextChannel::Chat, text),
        });
    }
}

/// `do_track`.
fn cmd_track(world: &mut World, session: Entity, arg: &str) -> bool {
    let Some(progress) = world.get::<TbaProgress>(session).cloned() else {
        return false;
    };
    let content = world
        .get_resource::<TbaContent>()
        .cloned()
        .unwrap_or_default();
    let known = content
        .classes
        .get(progress.class.as_str())
        .is_some_and(|class| {
            class
                .granted_skills
                .iter()
                .any(|skill| skill.eq_ignore_ascii_case("track"))
        });
    let percent = world
        .get::<TbaPractice>(session)
        .map_or(0, |practice| practice.percent("track"));
    if !known || percent <= 0 {
        send_to_char(world, session, "You have no idea how.");
        return true;
    }
    let needle = arg.split_whitespace().next().unwrap_or("");
    if needle.is_empty() {
        send_to_char(world, session, "Whom are you trying to track?");
        return true;
    }
    let mut found: Option<Entity> = None;
    let mut candidates: Vec<(Entity, String, String)> = Vec::new();
    for (entity, player) in world.query::<(Entity, &Player)>().iter(world) {
        candidates.push((entity, player.name.clone(), player.name.clone()));
    }
    for (entity, npc) in world.query::<(Entity, &Npc)>().iter(world) {
        let keywords = world
            .get::<NpcKey>(entity)
            .and_then(|key| {
                content
                    .npc_stats
                    .get(&key.0)
                    .map(|stats| stats.keywords.join(" "))
            })
            .unwrap_or_default();
        candidates.push((entity, npc.name.clone(), keywords));
    }
    candidates.sort_by_key(|(entity, _, _)| {
        std::cmp::Reverse(
            world
                .get::<crate::dg::ids::DgOrder>(*entity)
                .map_or(0, |order| order.0),
        )
    });
    for (entity, name, keywords) in candidates {
        if entity == session || !can_see(world, session, entity) {
            continue;
        }
        if self::name_matches(needle, &name) || self::name_matches(needle, &keywords) {
            found = Some(entity);
            break;
        }
    }
    let Some(victim) = found else {
        send_to_char(world, session, "No one is around by that name.");
        return true;
    };
    let no_track = world
        .get::<NpcKey>(victim)
        .and_then(|key| content.npc_stats.get(&key.0))
        .is_some_and(|stats| stats.aff_flags.contains(&ItemAffectFlag::NoTrack))
        || world
            .get::<TbaDgAffects>(victim)
            .is_some_and(|affects| affects.0.iter().any(|affect| affect.bit == Some(16)));
    if no_track {
        send_to_char(world, session, "You sense no trail.");
        return true;
    }
    let roll = {
        let mut rng = world.get_resource_or_insert_with(TbaRng::default);
        rng.range(0, 101)
    };
    if roll >= percent {
        let mut dir = {
            let mut rng = world.get_resource_or_insert_with(TbaRng::default);
            rng.range(0, DIR_COUNT as i32 - 1) as usize
        };
        let mut tries = 10;
        while let Some(key) = exit_key(dir) {
            if exit_open(world, room_of(world, session).unwrap_or(session), key).is_some() {
                break;
            }
            if tries <= 1 {
                break;
            }
            tries -= 1;
            let mut rng = world.get_resource_or_insert_with(TbaRng::default);
            dir = rng.range(0, DIR_COUNT as i32 - 1) as usize;
        }
        send_to_char(
            world,
            session,
            &format!("You sense a trail {} from here!", DIRS[dir]),
        );
        return true;
    }
    let Some(from) = room_of(world, session) else {
        return true;
    };
    let Some(to) = room_of(world, victim) else {
        send_to_char(world, session, "Hmm.. something seems to be wrong.");
        return true;
    };
    if from == to {
        send_to_char(world, session, "You're already in the same room!!");
        return true;
    }
    match first_step(world, from, to) {
        Some(dir) => send_to_char(
            world,
            session,
            &format!("You sense a trail {} from here!", DIRS[dir]),
        ),
        None => send_to_char(
            world,
            session,
            &format!(
                "You can't sense a trail to {} from here.",
                name_of(world, victim)
            ),
        ),
    }
    true
}

/// `find_first_step`: BFS over room exits, returning the first direction on
/// the shortest path, or `None` when there is no path.
fn first_step(world: &World, from: Entity, to: Entity) -> Option<usize> {
    let mut seen: HashSet<Entity> = HashSet::new();
    let mut queue: VecDeque<(Entity, usize)> = VecDeque::new();
    seen.insert(from);
    for door in 0..DIR_COUNT {
        let Some(key) = exit_key(door) else {
            continue;
        };
        let Some(dest) = exit_destination(world, from, key) else {
            continue;
        };
        if seen.insert(dest) {
            queue.push_back((dest, door));
        }
    }
    while let Some((room, first)) = queue.pop_front() {
        if room == to {
            return Some(first);
        }
        for door in 0..DIR_COUNT {
            let Some(key) = exit_key(door) else {
                continue;
            };
            let Some(dest) = exit_destination(world, room, key) else {
                continue;
            };
            if seen.insert(dest) {
                queue.push_back((dest, first));
            }
        }
    }
    None
}

/// `VALID_EDGE` for track: any exit that leads somewhere (doors are tracked
/// through by default).
fn exit_destination(world: &World, room: Entity, key: ExitKey) -> Option<Entity> {
    let exits = world.get::<Exits>(room)?;
    exits.map.get(&key).copied()
}

/// The pack's case-insensitive name match, mirroring `isname`-lite used by
/// these lookup commands.
pub(crate) fn name_matches_simple(needle: &str, namelist: &str) -> bool {
    if needle.is_empty() || namelist.is_empty() {
        return false;
    }
    let needle = needle.to_lowercase();
    namelist
        .split_whitespace()
        .any(|word| word.to_lowercase().starts_with(&needle))
        || namelist.to_lowercase().contains(&needle)
}

fn name_matches(needle: &str, name: &str) -> bool {
    name_matches_simple(needle, name)
}
