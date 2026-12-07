//! Issue #20 integration tests for TBA `follow` and the party XP split.
//!
//! Party **membership** and chat are stdlib D-05 (covered by
//! `mib-stdlib`'s own party tests); this file drives the two pack pieces that
//! remain: `handle_follow_commands` + `follow_system` for a player following
//! another player, and `award_kill_rewards` splitting a kill among a stdlib
//! `Party`'s present members.
//!
//! Tests may unwrap/expect — a panic here is a test failure, not a fault.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use mib_core::prelude::*;
use mib_stdlib::prelude::*;
use mib_tba::prelude::*;
use smol_str::SmolStr;

fn warrior() -> TbaClassDef {
    TbaClassDef {
        name: "Warrior".to_owned(),
        description: String::new(),
        hp_dice: Dice::new(1, 10, 0),
        mana_dice: None,
        xp_table: vec![0, 1, 100, 300, 600],
        thaco_table: vec![100, 20, 20, 19, 18],
        prime_attribute: None,
        starting_items: Vec::new(),
        granted_skills: Vec::new(),
    }
}

fn content() -> TbaContent {
    TbaContent {
        classes: BTreeMap::from([(SmolStr::new("warrior"), warrior())]),
        ..TbaContent::default()
    }
}

fn test_app() -> App {
    let mut app = App::new();
    app.insert_resource(content());
    app.add_message::<OutputEvent>();
    app.add_message::<CommandReceived>();
    app.add_message::<NpcDefeated>();
    app.add_systems(
        Update,
        (handle_follow_commands, follow_system, award_kill_rewards).chain(),
    );
    app
}

fn spawn_room(app: &mut App) -> Entity {
    app.world_mut().spawn_empty().id()
}

fn spawn_player(app: &mut App, room: Entity, name: &str) -> Entity {
    app.world_mut()
        .spawn((
            Player {
                account_id: 1,
                name: name.to_owned(),
            },
            Session {
                state: SessionState::Playing,
            },
            Location { room },
            TbaProgress::new(SmolStr::new("warrior")),
            Wallet::new(0),
            TbaAlignment(0),
        ))
        .id()
}

fn send_line(app: &mut App, session: Entity, line: &str) {
    app.world_mut()
        .resource_mut::<Messages<CommandReceived>>()
        .write(CommandReceived {
            id: CommandId::default(),
            session,
            session_id: 0,
            input: PlayerInput::RawLine(line.to_owned()),
        });
}

fn drain_text(app: &mut App) -> Vec<(Entity, String)> {
    let events: Vec<OutputEvent> = app
        .world_mut()
        .resource_mut::<Messages<OutputEvent>>()
        .drain()
        .collect();
    events
        .into_iter()
        .filter_map(|event| match event.payload {
            OutboundPayload::Text { body, .. } | OutboundPayload::Error { body, .. } => {
                Some((event.session, body.render_plain()))
            }
            _ => None,
        })
        .collect()
}

fn text_for(events: &[(Entity, String)], session: Entity) -> String {
    events
        .iter()
        .filter(|(target, _)| *target == session)
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn xp_of(app: &App, entity: Entity) -> u64 {
    app.world()
        .get::<TbaProgress>(entity)
        .map(|progress| progress.xp)
        .unwrap_or(0)
}

fn gold_of(app: &App, entity: Entity) -> u32 {
    app.world()
        .get::<Wallet>(entity)
        .map(|gold| u32::try_from(gold.gold).unwrap_or(u32::MAX))
        .unwrap_or(0)
}

/// Put `members` in one stdlib party led by `leader`.
fn form_party(app: &mut App, leader: Entity, members: &[Entity]) {
    let party = app
        .world_mut()
        .spawn(Party {
            leader,
            members: members.to_vec(),
            formed_at: 0.0,
        })
        .id();
    for member in members {
        app.world_mut().entity_mut(*member).insert(InParty(party));
    }
}

#[test]
fn experience_is_split_among_present_party_members_and_gold_stays_with_the_killer() {
    let mut app = test_app();
    let room = spawn_room(&mut app);
    let elsewhere = spawn_room(&mut app);
    let alice = spawn_player(&mut app, room, "Alice");
    let bob = spawn_player(&mut app, room, "Bob");
    let carol = spawn_player(&mut app, room, "Carol");
    let dave = spawn_player(&mut app, room, "Dave");

    // Alice leads a party of Alice + Bob + Dave; Carol is an outsider.
    form_party(&mut app, alice, &[alice, bob, dave]);

    // Dave wanders to another room, so he is in the party but not present.
    app.world_mut()
        .entity_mut(dave)
        .insert(Location { room: elsewhere });

    let victim = app.world_mut().spawn_empty().id();
    app.world_mut()
        .resource_mut::<Messages<NpcDefeated>>()
        .write(NpcDefeated {
            victim,
            killer: alice,
            npc: NpcId::from("tba_npc_194"),
            experience: 90,
            gold: 9,
            alignment: 0,
        });
    app.update();

    assert_eq!(xp_of(&app, alice), 45, "the killer receives one share");
    assert_eq!(
        xp_of(&app, bob),
        45,
        "the present member receives one share"
    );
    assert_eq!(xp_of(&app, dave), 0, "an absent member receives nothing");
    assert_eq!(xp_of(&app, carol), 0, "an outsider receives nothing");
    assert_eq!(gold_of(&app, alice), 9, "gold stays with the killer");
    assert_eq!(gold_of(&app, bob), 0, "gold is not split");
    assert_eq!(gold_of(&app, dave), 0);
    assert_eq!(gold_of(&app, carol), 0);
}

#[test]
fn a_solo_kill_still_awards_the_full_experience() {
    let mut app = test_app();
    let room = spawn_room(&mut app);
    let alice = spawn_player(&mut app, room, "Alice");
    let victim = app.world_mut().spawn_empty().id();

    app.world_mut()
        .resource_mut::<Messages<NpcDefeated>>()
        .write(NpcDefeated {
            victim,
            killer: alice,
            npc: NpcId::from("tba_npc_194"),
            experience: 42,
            gold: 5,
            alignment: 0,
        });
    app.update();

    assert_eq!(
        xp_of(&app, alice),
        42,
        "a solo killer keeps the full reward"
    );
    assert_eq!(gold_of(&app, alice), 5);
}

#[test]
fn follow_moves_a_follower_into_the_leaders_new_room() {
    let mut app = test_app();
    let room1 = spawn_room(&mut app);
    let room2 = spawn_room(&mut app);
    let room3 = spawn_room(&mut app);
    let alice = spawn_player(&mut app, room1, "Alice");
    let bob = spawn_player(&mut app, room1, "Bob");

    send_line(&mut app, bob, "follow Alice");
    app.update();
    assert_eq!(
        app.world().get::<TbaFollowing>(bob),
        Some(&TbaFollowing {
            leader: alice,
            last_room: room1,
        }),
        "Bob now follows Alice"
    );

    // Alice walks to another room; Bob was where she was and follows.
    app.world_mut()
        .entity_mut(alice)
        .insert(Location { room: room2 });
    app.update();
    assert_eq!(
        app.world().get::<Location>(bob).unwrap().room,
        room2,
        "the follower was dragged along"
    );

    // A follower who wandered off is not teleported: Bob leaves the room Alice
    // just vacated, then Alice moves again into a third room.
    app.world_mut()
        .entity_mut(bob)
        .insert(Location { room: room1 });
    app.world_mut()
        .entity_mut(alice)
        .insert(Location { room: room3 });
    app.update();
    assert_eq!(
        app.world().get::<Location>(bob).unwrap().room,
        room1,
        "an out-of-position follower is left alone"
    );

    send_line(&mut app, bob, "unfollow");
    app.update();
    assert!(
        app.world().get::<TbaFollowing>(bob).is_none(),
        "unfollow clears the state"
    );
}

#[test]
fn follow_rejects_loops() {
    let mut app = test_app();
    let room = spawn_room(&mut app);
    let alice = spawn_player(&mut app, room, "Alice");
    let bob = spawn_player(&mut app, room, "Bob");

    send_line(&mut app, alice, "follow Bob");
    app.update();
    send_line(&mut app, bob, "follow Alice");
    app.update();

    assert!(
        app.world().get::<TbaFollowing>(bob).is_none(),
        "the loop-forming follow is refused"
    );
    let events = drain_text(&mut app);
    assert!(
        text_for(&events, bob).contains("loops"),
        "the refusal names the loop"
    );
}
