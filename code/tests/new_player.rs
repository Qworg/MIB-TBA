//! What a new character can do: classes, starting numbers, positions, recovery
//! and the rules on starting a fight, all through the real router and content.
//!
//! Tests may unwrap/expect.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod playtest;

use mib_core::prelude::*;
use mib_protocol::command::ExitKey;
use mib_stdlib::prelude::{
    ContainedBy, Dead, ItemId, Room, RoomId, RoomState, RoomTag, Vitals, WorldClock, find_item_def,
    spawn_item_in_room,
};
use mib_tba::combat::{TbaCombatant, TbaProgress};
use mib_tba::content::Position;
use mib_tba::practice::TbaPractice;
use playtest::Play;

fn said(out: &[String], text: &str) -> bool {
    out.iter().any(|line| line.contains(text))
}

fn body(play: &Play) -> TbaCombatant {
    play.app
        .world()
        .get::<TbaCombatant>(play.session())
        .expect("the character has a body")
        .clone()
}

/// Two joined rooms of the test's own, with the character in the first.
fn arena(play: &mut Play) -> Entity {
    let here = play.spawn_room(65530);
    let there = play.spawn_room(65531);
    play.link(here, ExitKey::North, there);
    play.move_player(here);
    here
}

#[test]
fn a_new_character_has_the_class_it_asked_for() {
    for (class, max_hp) in [
        ("warrior", 23),
        ("thief", 20),
        ("cleric", 18),
        ("magic_user", 16),
    ] {
        let play = Play::new_as("Aria", class);
        let session = play.session();
        let world = play.app.world();
        assert_eq!(world.get::<TbaProgress>(session).unwrap().class, class);
        let body = body(&play);
        assert_eq!((body.max_hp, body.max_mana), (max_hp, 100), "{class}");
        assert!(world.get::<TbaPractice>(session).unwrap().practices > 0);
        let vitals = world.get::<Vitals>(session).unwrap();
        assert_eq!((vitals.hp, vitals.max_hp), (max_hp, max_hp), "{class}");
    }
}

#[test]
fn a_character_must_stand_to_walk() {
    let mut play = Play::new("Aria");
    let here = arena(&mut play);

    assert!(said(&play.send("sleep"), "sleep"));
    assert_eq!(body(&play).position, Position::Sleeping);
    assert!(said(&play.send("north"), "In your dreams, or what?"));
    assert_eq!(play.room(), here);

    play.send("wake");
    play.send("rest");
    assert_eq!(body(&play).position, Position::Resting);
    assert!(said(&play.send("n"), "too relaxed"));
    assert_eq!(play.room(), here);

    play.send("stand");
    assert_eq!(body(&play).position, Position::Standing);
    play.send("north");
    assert_ne!(play.room(), here);
}

#[test]
fn a_fighter_cannot_walk_away_and_stands_once_the_foe_is_gone() {
    let mut play = Play::new("Aria");
    let here = arena(&mut play);
    let foe = play.spawn_npc(here, "tba_npc_5");
    play.tick(0.1);
    let name = "tba_npc_5";
    play.send(&format!("kill {name}"));
    assert_eq!(body(&play).position, Position::Fighting);
    assert!(said(&play.send("north"), "fighting for your life"));
    assert_eq!(play.room(), here);

    play.app
        .world_mut()
        .get_mut::<TbaCombatant>(foe)
        .unwrap()
        .hp = 1;
    let mut fight = Vec::new();
    for _ in 0..200 {
        play.round();
        fight.extend(play.text());
        if play.app.world().get_entity(foe).is_err() {
            break;
        }
    }
    assert!(
        fight.iter().any(|line| line.starts_with("You ")),
        "the blows are told: {fight:?}"
    );
    assert!(said(&fight, "is dead!  R.I.P."), "{fight:?}");
    assert!(said(&play.send("look in corpse"), "In the corpse of"));
    assert_eq!(body(&play).position, Position::Standing);
}

#[test]
fn nobody_can_start_a_fight_in_a_peaceful_room() {
    let mut play = Play::new("Aria");
    let here = arena(&mut play);
    play.spawn_npc(here, "tba_npc_5");
    play.app
        .world_mut()
        .get_mut::<RoomState>(here)
        .unwrap()
        .flags
        .insert(RoomTag::Peaceful, true);
    assert!(said(&play.send("kill tba_npc_5"), "peaceful, easy feeling"));
    assert_eq!(body(&play).target, None);
}

#[test]
fn wounds_heal_with_the_hours() {
    let mut play = Play::new("Aria");
    arena(&mut play);
    let session = play.session();
    play.tick(0.1);
    {
        let mut combatant = play
            .app
            .world_mut()
            .get_mut::<TbaCombatant>(session)
            .unwrap();
        combatant.hp = 1;
        combatant.mana = 10;
    }
    play.app.world_mut().resource_mut::<WorldClock>().now_secs += 3600.0;
    play.tick(0.1);
    let healed = body(&play);
    assert!(healed.hp > 1 && healed.hp <= healed.max_hp, "{healed:?}");
    assert!(healed.mana > 10, "{healed:?}");
    let vitals = play.app.world().get::<Vitals>(session).unwrap();
    assert_eq!(vitals.hp, healed.hp, "the prompt shows the healed total");
}

#[test]
fn a_spell_above_the_caster_is_refused() {
    let mut play = Play::new_as("Aria", "magic_user");
    let here = arena(&mut play);
    play.spawn_npc(here, "tba_npc_5");
    assert!(said(
        &play.send("cast fireball tba_npc_5"),
        "You do not know that spell!"
    ));
}

/// `boot_db` resets every zone, so a new world has its people from the start.
#[test]
fn the_town_is_populated_when_the_server_starts() {
    let play = Play::populated("Aria");
    for (room, keeper) in [("tba.3009", "baker"), ("tba.3023", "guildmaster")] {
        let room = play.room_by_key(room);
        let mut people = play
            .app
            .world()
            .try_query::<(&mib_stdlib::prelude::Npc, &mib_stdlib::prelude::Location)>()
            .unwrap();
        assert!(
            people
                .iter(play.app.world())
                .any(|(npc, at)| at.room == room && npc.name.contains(keeper)),
            "the {keeper} is at work"
        );
    }
}

/// `kick` is also the engine's staff command; a player gets the skill.
#[test]
fn a_player_kicks_with_the_skill() {
    let mut play = Play::new("Aria");
    arena(&mut play);
    let out = play.send("kick nobody");
    assert_eq!(out, ["Kick who?", "> "]);
}

#[test]
fn a_command_with_no_shop_or_guild_says_so_once() {
    let mut play = Play::new("Aria");
    arena(&mut play);
    for line in [
        "list",
        "rent",
        "deposit 5",
        "practice kick",
        "craft",
        "train",
    ] {
        let out = play.send(line);
        assert_eq!(out.len(), 2, "{line}: one line and a prompt, {out:?}");
    }
}

/// Circle's channel words reach the engine's channels.
#[test]
fn gossip_is_a_channel_everyone_hears() {
    let mut play = Play::new("Aria");
    assert!(said(&play.send("gossip well met"), "Aria: well met"));
}

/// An item as content defines it, dropped in `room`.
fn real_item(play: &mut Play, room: Entity, id: &str) -> Entity {
    let world = play.app.world_mut();
    let key = world.get::<Room>(room).expect("a room").key.clone();
    let id = ItemId::from(id);
    let def = find_item_def(world, &id).expect("the item is content");
    spawn_item_in_room(world, &RoomId::from(key.as_str()), &id, &def).expect("placed")
}

/// `get`, `put`, `drop` of `all`, the short forms without "from" and "in", and
/// `look in`.
#[test]
fn everything_can_be_handled_at_once() {
    let mut play = Play::new("Aria");
    let here = play.room_by_key("tba.3014");
    play.move_player(here);
    for item in ["tba_item_3022", "tba_item_3010", "tba_item_3032"] {
        real_item(&mut play, here, item);
    }
    play.tick(0.1);

    let out = play.send("get all");
    assert!(said(&out, "a long sword") && said(&out, "a bag"), "{out:?}");
    assert!(said(&play.send("get all"), "anything here"));
    let out = play.send("put all bag");
    assert!(said(&out, "You put a long sword in a bag"), "{out:?}");
    let out = play.send("look in bag");
    assert!(
        said(&out, "In a bag:") && said(&out, "a long sword"),
        "{out:?}"
    );
    let out = play.send("get sword bag");
    assert!(said(&out, "You take a long sword from the bag"), "{out:?}");
    play.send("get all from bag");
    assert!(said(&play.send("look in bag"), "nothing"));
    let out = play.send("drop all");
    assert!(said(&out, "You drop a long sword"), "{out:?}");
    assert!(said(&play.send("drop all"), "carrying anything"));
}

/// What a zone reset puts on the floor is part of the world: the fountain
/// cannot be carried off, and nothing is swept away as litter.
#[test]
fn the_town_keeps_its_fountain() {
    let mut play = Play::populated("Aria");
    let square = play.room_by_key("tba.3005");
    play.move_player(square);
    let sword = real_item(&mut play, square, "tba_item_3022");
    mib_tba::items::part_of_the_world(play.app.world_mut(), sword);
    let litter = real_item(&mut play, square, "tba_item_3010");
    play.tick(0.1);
    assert!(said(&play.send("get fountain"), "you can't take that!"));

    let ttl = play
        .app
        .world()
        .resource::<mib_core::config::Config>()
        .game
        .ground_item_ttl_secs;
    play.app
        .world_mut()
        .resource_mut::<Time<Fixed>>()
        .advance_by(std::time::Duration::from_secs(ttl + 1));
    play.tick(1.0);
    let world = play.app.world();
    assert!(world.get_entity(litter).is_err(), "litter is cleared");
    assert!(world.get_entity(sword).is_ok(), "a zone's item stays");
    assert!(said(&play.send("get fountain"), "you can't take that!"));
}

/// Mid-fight, an attack spell needs no target.
#[test]
fn an_attack_spell_goes_at_the_opponent() {
    let mut play = Play::new_as("Aria", "magic_user");
    let here = arena(&mut play);
    play.spawn_npc(here, "tba_npc_5");
    let session = play.session();
    play.app
        .world_mut()
        .get_mut::<TbaPractice>(session)
        .unwrap()
        .skills
        .insert("magic_missile".into(), 80);
    play.tick(0.1);
    let out = play.send("cast 'magic missile'");
    assert!(said(&out, "Upon whom"), "{out:?}");
    play.send("kill tba_npc_5");
    assert!(!said(&play.send("cast 'magic missile'"), "Upon whom"));
}

/// Death leaves a corpse with everything in it, and `respawn` brings the
/// character back whole, without the bonuses of what the corpse holds.
#[test]
fn a_killed_player_returns_to_life() {
    let mut play = Play::new("Aria");
    let here = play.room_by_key("tba.3014");
    play.move_player(here);
    let plate = real_item(&mut play, here, "tba_item_3040");
    play.tick(0.1);
    play.send("get all");
    play.send("wear plate");
    play.tick(0.1);
    assert_eq!(body(&play).armor_class, 100 - 3 * 7);

    let foe = play.spawn_npc(here, "tba_npc_5");
    play.tick(0.1);
    play.send("kill tba_npc_5");
    let session = play.session();
    let world = play.app.world_mut();
    world.get_mut::<TbaCombatant>(foe).unwrap().hitroll = 100;
    world.get_mut::<TbaCombatant>(foe).unwrap().hp = 1000;
    world.get_mut::<TbaCombatant>(session).unwrap().hp = 1;
    let mut fight = Vec::new();
    for _ in 0..20 {
        play.round();
        fight.extend(play.text());
        if !body(&play).is_alive() {
            break;
        }
    }
    play.tick(0.1);
    fight.extend(play.text());
    assert!(said(&fight, "You are dead!  Sorry..."), "{fight:?}");
    assert!(play.app.world().get::<Dead>(session).is_some());
    assert!(!said(&play.send("respawn"), "not dead"));
    play.tick(0.1);

    let body = body(&play);
    assert_eq!((body.hp, body.position), (body.max_hp, Position::Standing));
    assert_eq!(body.armor_class, 100, "the plate is in the corpse");
    assert!(play.app.world().get::<ContainedBy>(plate).is_some());
    assert_ne!(play.room(), here, "back at the temple");
    // One death, not one a frame.
    play.tick(0.1);
    assert!(play.app.world().get::<Dead>(session).is_none());
}
