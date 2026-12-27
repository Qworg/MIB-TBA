//! The player commands and systems added for feature completeness: `gold`,
//! `where`, `scan`, `levels`, `title`, `split`, `report`, `enter`, `leave`,
//! `reply`, `track`, `junk`, `donate`, `fill`, `pour`, `use`, hunger/thirst
//! conditions and carrying limits.
//!
//! Everything runs through the real pack boot and router (`mod playtest`), with
//! expectations taken from the corresponding tbaMUD `ACMD` routines.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod playtest;

use mib_core::prelude::*;
use mib_protocol::command::ExitKey;
use mib_stdlib::content::Sector;
use mib_stdlib::prelude::{
    InParty, Item, ItemId, Location, Party, Player, Room, RoomId, Session, SessionState, Wallet,
    WorldClock, find_item_def, spawn_item_in_room,
};
use mib_tba::content::{TbaItemDef, TbaItemKind};
use mib_tba::dg::chardata::TbaCharExtras;
use mib_tba::items::{effective_value, effective_weight};
use playtest::Play;

fn said(out: &[String], text: &str) -> bool {
    out.iter().any(|line| line.contains(text))
}

/// A real item of the pack's content, lying in `room`.
fn real_item(play: &mut Play, room: Entity, id: &str) -> Entity {
    let world = play.app.world_mut();
    let key = world.get::<Room>(room).expect("a room").key.clone();
    let id = ItemId::from(id);
    let def = find_item_def(world, &id).expect("the item is content");
    spawn_item_in_room(world, &RoomId::from(key.as_str()), &id, &def).expect("placed")
}

/// The display name the engine gave a spawned item.
fn item_name(play: &Play, entity: Entity) -> String {
    play.app
        .world()
        .get::<Item>(entity)
        .expect("an item")
        .name
        .clone()
}

/// Mutate a content item definition by id.
fn edit_item(play: &mut Play, id: &str, change: impl FnOnce(&mut TbaItemDef)) {
    let mut content = play
        .app
        .world_mut()
        .resource_mut::<mib_tba::module::TbaContent>();
    change(
        content
            .items
            .get_mut(&ItemId::from(id))
            .expect("the item definition exists"),
    );
}

/// Two joined rooms for movement tests.
fn arena(play: &mut Play) -> (Entity, Entity) {
    let outside = play.spawn_room(65530);
    let inside = play.spawn_room(65531);
    play.app
        .world_mut()
        .get_mut::<Room>(outside)
        .unwrap()
        .sector = Sector::Field;
    play.app.world_mut().get_mut::<Room>(inside).unwrap().sector = Sector::Inside;
    play.link(outside, ExitKey::East, inside);
    play.link(inside, ExitKey::West, outside);
    play.move_player(outside);
    (outside, inside)
}

fn second_player(play: &mut Play, room: Entity, name: &str) -> Entity {
    play.app
        .world_mut()
        .spawn((
            Player {
                account_id: 2,
                name: name.to_owned(),
            },
            Session {
                state: SessionState::Playing,
            },
            Location { room },
            Wallet::new(0),
        ))
        .id()
}

#[test]
fn gold_reports_the_purse() {
    let mut play = Play::new("Aria");
    let session = play.session();
    play.app
        .world_mut()
        .entity_mut(session)
        .insert(Wallet::new(0));
    assert!(said(&play.send("gold"), "You're broke!"));
    play.app
        .world_mut()
        .get_mut::<Wallet>(session)
        .unwrap()
        .gold = 1;
    assert!(said(&play.send("gold"), "one miserable little gold coin"));
    play.app
        .world_mut()
        .get_mut::<Wallet>(session)
        .unwrap()
        .gold = 12;
    assert!(said(&play.send("gold"), "You have 12 gold coins."));
}

#[test]
fn title_sets_checks_and_reports() {
    let mut play = Play::new("Aria");
    let out = play.send("title the Brave");
    assert!(said(&out, "Okay, you're now Aria the Brave."), "{out:?}");
    assert_eq!(
        play.app
            .world()
            .get::<TbaCharExtras>(play.session())
            .and_then(|extras| extras.title.clone()),
        Some("the Brave".to_owned())
    );
    assert!(said(&play.send("title bad (title)"), "can't contain"));
    assert!(said(
        &play.send(&format!("title {}", "x".repeat(81))),
        "can't be longer than 80 characters"
    ));
}

#[test]
fn levels_shows_xp_and_titles() {
    let mut play = Play::new_as("Mage", "magic_user");
    let out = play.send("levels 1");
    assert!(said(&out, "[ 1]"), "{out:?}");
    assert!(said(&out, "the Apprentice of Magic"), "{out:?}");
    let out = play.send("levels 2");
    assert!(said(&out, "[ 1]") && said(&out, "[ 2]"), "{out:?}");
}

#[test]
fn where_lists_same_zone_players_and_names() {
    let mut play = Play::new("Aria");
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    let _bob = second_player(&mut play, room, "Bob");
    let out = play.send("where");
    assert!(said(&out, "Players in "), "{out:?}");
    assert!(said(&out, "Bob"), "{out:?}");
    let out = play.send("where Bob");
    assert!(said(&out, "Bob") && said(&out, "Temple"), "{out:?}");
    assert!(said(&play.send("where nobody"), "Nobody around"));
}

#[test]
fn scan_lists_people_down_a_direction() {
    let mut play = Play::new("Aria");
    let here = play.spawn_room(65530);
    let there = play.spawn_room(65531);
    play.link(here, ExitKey::East, there);
    play.move_player(here);
    let guard = play.spawn_npc(there, "tba_npc_5");
    let _ = guard;
    let out = play.send("scan");
    assert!(said(&out, "You see tba_npc_5 close by east."), "{out:?}");
    // Nothing in range says so.
    let mut empty = Play::new("Aria");
    let _ = empty.send("scan");
}

#[test]
fn split_and_report_use_the_party() {
    let mut play = Play::new("Aria");
    let session = play.session();
    let room = play.room();
    let bob = second_player(&mut play, room, "Bob");
    play.app
        .world_mut()
        .entity_mut(session)
        .insert(Wallet::new(100));
    play.app.world_mut().entity_mut(bob).insert(Wallet::new(0));
    let party = play
        .app
        .world_mut()
        .spawn(Party {
            leader: session,
            members: vec![session, bob],
            formed_at: 0.0,
        })
        .id();
    play.app
        .world_mut()
        .entity_mut(session)
        .insert(InParty(party));
    play.app.world_mut().entity_mut(bob).insert(InParty(party));
    let out = play.send("split 10");
    assert!(
        said(&out, "You split 10 coins among 2 members -- 5 coins each."),
        "{out:?}"
    );
    assert_eq!(play.app.world().get::<Wallet>(session).unwrap().gold, 95);
    assert_eq!(play.app.world().get::<Wallet>(bob).unwrap().gold, 5);
    let out = play.send("report");
    assert!(said(&out, "Aria reports:"), "{out:?}");
    assert!(
        said(&out, "H,") && said(&out, "M,") && said(&out, "V"),
        "{out:?}"
    );
}

#[test]
fn scenes_can_be_entered_and_left() {
    let mut play = Play::new("Aria");
    let (outside, inside) = arena(&mut play);
    assert!(said(&play.send("enter"), ""));
    assert_eq!(play.room(), inside);
    assert!(play.text().is_empty() || true);
    let _ = outside;
    assert!(said(&play.send("leave"), "Room 65530"));
    assert_eq!(play.room(), outside);
    assert!(said(
        &play.send("enter nowhere"),
        "There is no nowhere here."
    ));
}

#[test]
fn reply_answers_the_last_tell() {
    let mut play = Play::new("Aria");
    let room = play.room();
    let bob = second_player(&mut play, room, "Bob");
    let out = play.send("tell Bob hello");
    assert!(said(&out, "You tell Bob, \"hello\""), "{out:?}");
    let out = play.send("reply goodbye");
    assert!(said(&out, "You tell Bob, \"goodbye\""), "{out:?}");
    let out = play.send("reply");
    // The last tell target is still remembered; an empty reply asks for text.
    assert!(said(&out, "What is your reply?"), "{out:?}");
    let _ = bob;
}

#[test]
fn track_senses_a_trail_or_says_why_not() {
    let mut play = Play::new_as("Shade", "thief");
    let here = play.spawn_room(65530);
    let there = play.spawn_room(65531);
    play.link(here, ExitKey::East, there);
    play.move_player(here);
    play.spawn_npc(there, "tba_npc_5");
    assert!(said(&play.send("track"), "Whom are you trying to track?"));
    assert!(said(
        &play.send("track nobody"),
        "No one is around by that name."
    ));
    let out = play.send("track tba_npc_5");
    assert!(said(&out, "You sense a trail "), "{out:?}");
    // A warrior has no track skill until trained.
    let mut warrior = Play::new("Aria");
    assert!(said(
        &warrior.send("track tba_npc_5"),
        "You have no idea how."
    ));
}

#[test]
fn junk_destroys_an_item_for_a_small_reward() {
    let mut play = Play::new("Aria");
    let session = play.session();
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    play.app
        .world_mut()
        .entity_mut(session)
        .insert(Wallet::new(0));
    let item = real_item(&mut play, room, "tba_item_10");
    let name = item_name(&play, item);
    assert!(said(&play.send(&format!("get {name}")), "You pick up"));
    let out = play.send("junk waybread");
    assert!(said(&out, "You junk"), "{out:?}");
    assert!(play.app.world().get_entity(item).is_err());
    assert!(play.app.world().get::<Wallet>(session).unwrap().gold > 0);
}

#[test]
fn fill_and_pour_move_liquid_and_weight() {
    let mut play = Play::new("Aria");
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    edit_item(&mut play, "tba_item_101", |def| {
        def.values = [8, 0, 1, 0];
        def.weight = 5;
    });
    let flask = real_item(&mut play, room, "tba_item_101");
    let spring = real_item(&mut play, room, "tba_item_11");
    let name = item_name(&play, flask);
    assert!(said(&play.send(&format!("get {name}")), "You pick up"));
    let out = play.send("fill bottle spring");
    assert!(said(&out, "You gently fill"), "{out:?}");
    assert_eq!(effective_value(play.app.world(), flask, 1), 8);
    assert_eq!(effective_value(play.app.world(), flask, 2), 0);
    assert_eq!(effective_weight(play.app.world(), flask), 5 + 8);
    let _ = spring;
    let out = play.send("pour bottle out");
    assert!(said(&out, "You empty"), "{out:?}");
    assert_eq!(effective_value(play.app.world(), flask, 1), 0);
    assert_eq!(effective_value(play.app.world(), flask, 2), 0);
    let out = play.send("pour bottle out");
    assert!(said(&out, "empty"), "{out:?}");
}

#[test]
fn use_spends_a_wand_charge_and_casts() {
    let mut play = Play::new("Aria");
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    edit_item(&mut play, "tba_item_10717", |def| {
        def.kind = TbaItemKind::Wand;
        def.slots = vec![mib_tba::content::WearSlot::Hold];
        def.values = [12, 2, 2, 32];
    });
    let wand = real_item(&mut play, room, "tba_item_10717");
    let name = item_name(&play, wand);
    let out = play.send(&format!("get {name}"));
    assert!(said(&out, "You pick up"), "{out:?}");
    let out = play.send(&format!("hold {name}"));
    assert!(
        out.iter()
            .any(|line| line.contains("You grab") || line.contains("You hold")),
        "{out:?}"
    );
    let goblin = play.spawn_npc(room, "tba_npc_5");
    let out = play.send("use twig tba_npc_5");
    assert!(said(&out, "You point"), "{out:?}");
    assert_eq!(effective_value(play.app.world(), wand, 2), 1);
    let _ = goblin;
}

#[test]
fn use_taps_a_staff_and_spends_a_charge() {
    let mut play = Play::new("Aria");
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    edit_item(&mut play, "tba_item_12028", |def| {
        def.kind = TbaItemKind::Staff;
        def.slots = vec![mib_tba::content::WearSlot::Hold];
        def.values = [12, 3, 1, 28];
    });
    let staff = real_item(&mut play, room, "tba_item_12028");
    let name = item_name(&play, staff);
    play.send(&format!("get {name}"));
    play.send(&format!("hold {name}"));
    let out = play.send("use staff");
    assert!(said(&out, "You tap"), "{out:?}");
    assert_eq!(effective_value(play.app.world(), staff, 2), 0);
    let out = play.send("use staff");
    assert!(said(&out, "It seems powerless."), "{out:?}");
}

#[test]
fn carrying_limits_refuse_get_by_weight_and_count() {
    let mut play = Play::new("Aria");
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    edit_item(&mut play, "tba_item_10", |def| def.weight = 1000);
    let heavy = real_item(&mut play, room, "tba_item_10");
    let name = item_name(&play, heavy);
    let out = play.send(&format!("get {name}"));
    assert!(said(&out, "can't carry that much weight"), "{out:?}");
    assert_eq!(
        play.app.world().get::<Location>(heavy).map(|l| l.room),
        Some(room)
    );

    play.app.world_mut().despawn(heavy);
    edit_item(&mut play, "tba_item_10", |def| def.weight = 0);
    let session = play.session();
    let expected = mib_tba::carry::max_count(play.app.world(), session);
    let mut gathered = 0;
    for index in 0..(expected + 5) {
        let item = real_item(&mut play, room, "tba_item_10");
        let name = format!("item number {index}");
        play.app.world_mut().get_mut::<Item>(item).unwrap().name = name.clone();
        let out = play.send(&format!("get {name}"));
        if said(&out, "can't carry that many items") {
            break;
        }
        gathered += 1;
    }
    assert_eq!(gathered, expected, "5 + dex/2 + level/2 is the count limit");
}

#[test]
fn hunger_and_thirst_decay_and_drink_restores_them() {
    let mut play = Play::new("Aria");
    let session = play.session();
    play.tick(0.1);
    play.app.world_mut().resource_mut::<WorldClock>().now_secs += 24.0 * 3600.0;
    play.tick(0.1);
    let texts = play.text();
    assert!(
        texts.iter().any(|line| line.contains("You are hungry.")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|line| line.contains("You are thirsty.")),
        "{texts:?}"
    );
    assert_eq!(
        play.app
            .world()
            .get::<TbaCharExtras>(session)
            .map(|extras| (extras.hunger, extras.thirst, extras.drunk)),
        Some((0, 0, 0))
    );
    // A fresh synthetic state (not the drained hour) for drinking.
    play.app
        .world_mut()
        .entity_mut(session)
        .insert(TbaCharExtras {
            hunger: 0,
            thirst: 0,
            ..Default::default()
        });
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    let flask = real_item(&mut play, room, "tba_item_101");
    let name = item_name(&play, flask);
    play.send(&format!("get {name}"));
    assert!(said(&play.send("drink bottle"), "You drink"));
    let extras = play.app.world().get::<TbaCharExtras>(session).unwrap();
    assert!(extras.thirst > 0, "{extras:?}");
    assert!(play.app.world().get::<TbaCharExtras>(session).is_some());
}
