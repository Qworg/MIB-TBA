//! Issue #20 integration tests for the TBA party XP split.
//!
//! Party membership and chat are stdlib D-05 (covered by `mib-stdlib`'s own
//! `party` and `follow` tests); this file drives the one pack piece that
//! remains: `award_kill_rewards` splitting a kill among a stdlib `Party`'s
//! present members, with gold staying with the killer.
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
    app.add_message::<NpcDefeated>();
    app.add_systems(Update, award_kill_rewards);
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
