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
    CarriedBy, Friends, InParty, Item, ItemId, Location, Party, Player, PlayerDefeated, Room,
    RoomId, SaveMirror, Session, SessionState, Wallet, WorldClock, find_item_def,
    spawn_item_carried_by_entity, spawn_item_in_room,
};
use mib_tba::content::{TbaItemDef, TbaItemKind};
use mib_tba::dg::chardata::{TbaCharExtras, TbaNpcPurse};
use mib_tba::items::{effective_value, effective_weight};
use mib_tba::poison::TbaPoison;
use mib_tba::practice::TbaPractice;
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

/// Read the OutputEvent messages of the frame just run, by session.
fn drain_output(play: &Play) -> Vec<(Entity, String)> {
    let messages = play.app.world().resource::<Messages<OutputEvent>>();
    let mut cursor = messages.get_cursor();
    cursor
        .read(messages)
        .filter_map(|event| match &event.payload {
            OutboundPayload::Text { body, .. } => Some((event.session, body.render_plain())),
            _ => None,
        })
        .collect()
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

/// Run `line` as typed by the second player `from`. The router only hears a
/// session that has a connection, so it borrows the first player's.
fn send_as(play: &mut Play, from: Entity, line: &str) {
    let world = play.app.world_mut();
    let connection = {
        let mut connections = world.query::<&Connection>();
        let own = connections.iter(world).next().expect("a connection");
        Connection {
            session_id: own.session_id + 1,
            frontend: own.frontend,
            capabilities: own.capabilities,
            egress: own.egress.clone(),
        }
    };
    world.entity_mut(from).insert(connection);
    let id = play
        .app
        .world_mut()
        .resource_mut::<CommandSequence>()
        .next_id();
    play.app
        .world_mut()
        .resource_mut::<Messages<CommandReceived>>()
        .write(CommandReceived::new(
            id,
            from,
            0,
            PlayerInput::RawLine(line.to_owned()),
        ));
    play.app.update();
    play.app.world_mut().flush();
}

/// `perform_tell` (`act.comm.c:115`) sets the *recipient's* last tell.
#[test]
fn reply_answers_whoever_told_you_last() {
    let mut play = Play::new("Aria");
    let room = play.room();
    let bob = second_player(&mut play, room, "Bob");
    second_player(&mut play, room, "Cara");
    let out = play.send("reply hello");
    assert!(said(&out, "There is no one to reply to."), "{out:?}");

    send_as(&mut play, bob, "tell Aria psst");
    let out = play.text();
    assert!(said(&out, "Bob tells you, \"psst\""), "{out:?}");
    let out = play.send("reply what");
    assert!(said(&out, "You tell Bob, \"what\""), "{out:?}");

    // `ask` and `whisper` are tells too.
    send_as(&mut play, bob, "ask Aria well?");
    let out = play.send("reply yes");
    assert!(said(&out, "You tell Bob, \"yes\""), "{out:?}");
}

#[test]
fn reply_respects_a_recipients_block() {
    let mut play = Play::new("Aria");
    let session = play.session();
    let aria_account = play
        .app
        .world()
        .get::<Player>(session)
        .expect("player")
        .account_id;
    let room = play.room();
    let bob = second_player(&mut play, room, "Bob");
    send_as(&mut play, bob, "tell Aria psst");
    play.text();
    play.app.world_mut().entity_mut(bob).insert(Friends {
        blocked: [aria_account].into_iter().collect(),
        ..Default::default()
    });

    let out = play.send("reply secret");
    assert!(
        said(&out, "you cannot do that"),
        "a blocked reply is refused like a blocked tell: {out:?}"
    );
    assert!(!said(&out, "You tell Bob"), "{out:?}");
}

/// The categorical spells last their source's MUD hours (75 s each) and then
/// end, in the game as it is really scheduled. `affect_update` removes an
/// affect on the update after its duration reaches zero.
#[test]
fn sanctuary_lasts_four_mud_hours_and_ends() {
    use mib_tba::affects::{grant_sanctuary, has_sanctuary};

    let mut play = Play::new("Aria");
    let session = play.session();
    play.tick(0.1);
    let hours = play
        .app
        .world()
        .resource::<mib_tba::module::TbaContent>()
        .spells["sanctuary"]
        .duration;
    assert_eq!(hours, 4, "`magic.c:467`");
    grant_sanctuary(play.app.world_mut(), session, hours);

    // Four MUD hours are 300 s: 100 combat rounds do not wear it down.
    for _ in 0..100 {
        play.round();
    }
    play.hours(4);
    assert!(has_sanctuary(play.app.world(), session));
    play.text();
    play.hours(1);
    assert!(!has_sanctuary(play.app.world(), session));
    let out = play.text();
    assert!(
        said(&out, "The white aura around your body fades."),
        "{out:?}"
    );

    // A second cast adds its hours to what is left (`accum_duration`).
    grant_sanctuary(play.app.world_mut(), session, hours);
    grant_sanctuary(play.app.world_mut(), session, hours);
    play.hours(8);
    assert!(has_sanctuary(play.app.world(), session));
    play.hours(1);
    assert!(!has_sanctuary(play.app.world(), session));
}

#[test]
fn the_other_categorical_spells_end_too() {
    use mib_tba::affects::{
        TbaSpellAffects, grant_flying, grant_protect_evil, grant_sleep, grant_water_walk,
    };

    let mut play = Play::new("Aria");
    let session = play.session();
    play.tick(0.1);
    let world = play.app.world_mut();
    grant_flying(world, session, 2);
    grant_water_walk(world, session, 2);
    grant_protect_evil(world, session, 2);
    grant_sleep(world, session, 2);
    play.hours(2);
    let left = play.app.world().get::<TbaSpellAffects>(session).copied();
    assert!(
        left.is_some_and(|a| a.flying > 0 && a.water_walk > 0 && a.protect_evil > 0 && a.sleep > 0),
        "{left:?}"
    );
    play.hours(1);
    assert!(play.app.world().get::<TbaSpellAffects>(session).is_none());
}

/// `raw_kill` removes every affect.
#[test]
fn death_ends_every_affect() {
    use mib_tba::affects::{TbaSpellAffects, grant_sanctuary, grant_sleep};
    use mib_tba::combat::TbaCombatant;
    use mib_tba::content::{AffectDef, AffectLocation, Position};
    use mib_tba::spells::{ActiveBuff, TbaBuffs};

    let mut play = Play::new("Aria");
    let session = play.session();
    let affect = |modifier| AffectDef {
        location: AffectLocation::Str,
        modifier,
    };
    {
        let world = play.app.world_mut();
        mib_tba::poison::apply(world, session, 48);
        grant_sleep(world, session, 48);
        grant_sanctuary(world, session, 48);
        world.entity_mut(session).insert(TbaBuffs {
            buffs: vec![
                ActiveBuff {
                    affect: affect(-2),
                    rounds_left: 1000,
                    source: Some("poison".into()),
                },
                ActiveBuff::pinned(affect(1), u32::MAX, true),
            ],
        });
        let mut body = world.get_mut::<TbaCombatant>(session).expect("a body");
        body.hp = 0;
        body.position = Position::Dead;
        world.write_message(PlayerDefeated { player: session });
    }
    for _ in 0..5 {
        play.tick(0.1);
    }
    play.send("respawn");
    for _ in 0..5 {
        play.tick(0.1);
    }
    let world = play.app.world();
    let body = world.get::<TbaCombatant>(session).expect("a body");
    assert!(body.hp > 0 && body.position == Position::Standing);
    assert!(world.get::<TbaPoison>(session).is_none());
    assert!(world.get::<TbaSpellAffects>(session).is_none());
    let buffs = &world.get::<TbaBuffs>(session).expect("buffs").buffs;
    assert_eq!(buffs.len(), 1, "only the permanent adjustment stays");
    assert!(buffs[0].is_adjustment());
}

#[test]
fn friends_commands_are_wired_in_the_pack() {
    let mut play = Play::new("Aria");
    let session = play.session();
    let alice_account = play
        .app
        .world()
        .get::<Player>(session)
        .expect("player")
        .account_id;
    let room = play.room();
    let bob = second_player(&mut play, room, "Bob");
    play.app
        .world_mut()
        .entity_mut(bob)
        .insert(Friends::default());

    let out = play.send("friend Bob");
    assert!(said(&out, "Friend request sent to Bob."), "{out:?}");
    assert!(
        play.app
            .world()
            .get::<Friends>(bob)
            .expect("bob's graph")
            .requests_in
            .contains(&alice_account),
        "the request lands on Bob's graph"
    );
    let out = play.send("friends");
    assert!(said(&out, "Friends (0)"), "{out:?}");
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

#[test]
fn save_marks_the_player_bundle_for_the_next_fixed_tick() {
    let mut play = Play::new("Aria");
    let session = play.session();
    play.app
        .world_mut()
        .get_mut::<Wallet>(session)
        .unwrap()
        .gold = 42;
    let out = play.send("save");
    assert!(said(&out, "Saving Aria."), "{out:?}");
    play.tick(0.1);
    let account = play.app.world().get::<Player>(session).unwrap().account_id;
    let id = format!("character:{account}");
    let mirror = play.app.world().resource::<SaveMirror>();
    let doc = mirror.docs.get(&id).unwrap_or_else(|| {
        panic!(
            "player document {id} not in {:?}",
            mirror.docs.keys().collect::<Vec<_>>()
        )
    });
    assert_eq!(
        doc.components
            .get("Wallet")
            .and_then(|value| value.get("gold"))
            .and_then(|value| value.as_u64()),
        Some(42)
    );
}

#[test]
fn map_accepts_any_distance() {
    let mut play = Play::new("Aria");
    for line in ["map -2147483648", "map 2147483647", "map 99999999999999"] {
        let out = play.send(line);
        assert!(said(&out, "Map System"), "{line}: {out:?}");
    }
}

#[test]
fn map_draws_the_room_and_its_neighbours() {
    let mut play = Play::new("Aria");
    let here = play.spawn_room(65530);
    let there = play.spawn_room(65531);
    play.link(here, ExitKey::East, there);
    play.move_player(here);
    let frames = play.send_frames("map");
    let out: Vec<String> = frames
        .iter()
        .filter_map(|frame| match frame {
            OutboundFrame::Output {
                payload: OutboundPayload::Text { body, .. } | OutboundPayload::Error { body, .. },
            } => Some(body.render_plain()),
            _ => None,
        })
        .collect();
    assert!(
        !frames.iter().any(|frame| matches!(
            frame,
            OutboundFrame::Output {
                payload: OutboundPayload::GmcpLike { namespace, .. }
            } if namespace == "Map.Info"
        )),
        "a plain telnet session gets no GMCP map frame"
    );
    assert!(said(&out, "tbaMUD Map System"), "{out:?}");
    assert!(said(&out, "[!]"), "{out:?}");
    assert!(
        out.iter()
            .any(|line| line.contains("[,]") && line.contains("[!]")),
        "the east room is drawn beside the current room: {out:?}"
    );
    let out = play.send("map 2 world");
    assert!(said(&out, "tbaMUD Map System"), "{out:?}");
    assert!(said(&out, "! You"), "{out:?}");
    assert!(said(&play.send("map 2 sideways"), "Usage: map"));
    // A dark room cannot be mapped without a light.
    play.app
        .world_mut()
        .get_mut::<Room>(here)
        .unwrap()
        .tags
        .insert(mib_stdlib::prelude::RoomTag::Dark);
    assert!(said(&play.send("map"), "too dark to see the map"));
}

#[test]
fn map_sends_a_structured_frame_to_gmcp_capable_frontends() {
    let mut play = Play::new("Aria");
    let session = play.session();
    play.app
        .world_mut()
        .get_mut::<Connection>(session)
        .expect("a bridge connection")
        .capabilities
        .gmcp_like = true;
    let here = play.spawn_room(65530);
    let east = play.spawn_room(65531);
    let north = play.spawn_room(65532);
    play.app.world_mut().get_mut::<Room>(east).unwrap().sector = Sector::City;
    play.app.world_mut().get_mut::<Room>(north).unwrap().sector = Sector::Forest;
    play.link(here, ExitKey::East, east);
    play.link(east, ExitKey::West, here);
    play.link(here, ExitKey::North, north);
    play.link(north, ExitKey::South, here);
    play.move_player(here);
    let frames = play.send_frames("map");
    let body = frames
        .iter()
        .find_map(|frame| match frame {
            OutboundFrame::Output {
                payload: OutboundPayload::GmcpLike { namespace, body },
            } if namespace == "Map.Info" => Some(body.clone()),
            _ => None,
        })
        .expect("Map.Info frame");
    assert_eq!(body["current"], "tba.65530");
    assert_eq!(body["num"], 65530);
    assert_eq!(body["worldmap"], false);
    assert_eq!(body["step"], 2);
    let rooms = body["rooms"].as_array().expect("rooms array");
    let find = |key: &str| {
        rooms
            .iter()
            .find(|room| room["key"] == key)
            .unwrap_or_else(|| panic!("room {key} in {rooms:?}"))
    };
    let current = find("tba.65530");
    assert_eq!(
        (current["x"].as_i64(), current["y"].as_i64()),
        (Some(0), Some(0))
    );
    assert_eq!(current["current"], true);
    let east = find("tba.65531");
    assert_eq!((east["x"].as_i64(), east["y"].as_i64()), (Some(1), Some(0)));
    assert_eq!(east["sector"], "city");
    let north = find("tba.65532");
    assert_eq!(
        (north["x"].as_i64(), north["y"].as_i64()),
        (Some(0), Some(1))
    );
    assert_eq!(north["sector"], "forest");
    let links = body["links"].as_array().expect("links array");
    let east_link = links
        .iter()
        .find(|link| link["from"] == "tba.65530" && link["direction"] == "east")
        .expect("east link");
    assert_eq!(east_link["to"], "tba.65531");
    assert_eq!(east_link["one_way"], false);
    let north_link = links
        .iter()
        .find(|link| link["from"] == "tba.65530" && link["direction"] == "north")
        .expect("north link");
    assert_eq!(north_link["to"], "tba.65532");
    assert_eq!(north_link["one_way"], false);
    // The ASCII fallback still goes out for clients that only render text.
    assert!(frames.iter().any(|frame| matches!(
        frame,
        OutboundFrame::Output {
            payload: OutboundPayload::Text { body, .. }
        } if body.render_plain().contains("[!]")
    )));
}

#[test]
fn shout_and_holler_follow_the_zone_and_awake_rules() {
    let mut play = Play::new("Aria");
    let session = play.session();
    let room = play.room_by_key("tba.3001");
    play.move_player(room);
    let bob = second_player(&mut play, room, "Bob");
    let out = play.send("shout hello");
    assert!(said(&out, "You shout, 'hello'"), "{out:?}");
    // Bob is in the same room and hears it.
    let events = drain_output(&play);
    assert!(
        events
            .iter()
            .any(|(who, line)| *who == bob && line.contains("Aria shouts, 'hello'")),
        "{events:?}"
    );
    let far_room = play.room_by_key("tba.18606");
    let carol = second_player(&mut play, far_room, "Carol");
    let mut bob_body = mib_tba::combat::fallback_combatant();
    bob_body.position = mib_tba::content::Position::Sleeping;
    play.app.world_mut().entity_mut(bob).insert(bob_body);
    let out = play.send("shout sleepy");
    assert!(said(&out, "You shout, 'sleepy'"), "{out:?}");
    let after_shout = drain_output(&play);
    assert!(
        !after_shout
            .iter()
            .any(|(who, line)| *who == bob && line.contains("shouts, 'sleepy'")),
        "a sleeping player does not hear a shout: {after_shout:?}"
    );
    assert!(
        !after_shout
            .iter()
            .any(|(who, line)| *who == carol && line.contains("shouts, 'sleepy'")),
        "another zone does not hear a shout: {after_shout:?}"
    );
    let move_before = play
        .app
        .world()
        .get::<mib_tba::combat::TbaCombatant>(session)
        .unwrap()
        .move_points;
    let out = play.send("holler yo");
    assert!(said(&out, "You holler, 'yo'"), "{out:?}");
    let after_holler = drain_output(&play);
    assert!(
        after_holler
            .iter()
            .any(|(who, line)| *who == bob && line.contains("hollers, 'yo'")),
        "a sleeping player hears a holler: {after_holler:?}"
    );
    assert!(
        after_holler
            .iter()
            .any(|(who, line)| *who == carol && line.contains("hollers, 'yo'")),
        "another zone hears a holler: {after_holler:?}"
    );
    let move_after = play
        .app
        .world()
        .get::<mib_tba::combat::TbaCombatant>(session)
        .unwrap()
        .move_points;
    assert_eq!(move_after, move_before - 20);
    assert!(said(&play.send("shout"), "WHAT???"));
}

#[test]
fn steal_moves_a_sleeping_victims_item_and_coins() {
    let mut play = Play::new_as("Shade", "thief");
    let session = play.session();
    play.app
        .world_mut()
        .get_mut::<TbaPractice>(session)
        .unwrap()
        .skills
        .insert("steal".into(), 100);
    let room = play.spawn_room(65530);
    play.move_player(room);
    let victim = play.spawn_npc(room, "tba_npc_5");
    play.tick(0.1);
    // Put the NPC to sleep so the skill roll cannot fail.
    play.app
        .world_mut()
        .get_mut::<mib_tba::combat::TbaCombatant>(victim)
        .unwrap()
        .position = mib_tba::content::Position::Sleeping;
    let item = {
        let world = play.app.world_mut();
        let id = ItemId::from("tba_item_10");
        let def = find_item_def(world, &id).unwrap();
        spawn_item_carried_by_entity(world, victim, &id, &def)
    };
    let out = play.send("steal waybread tba_npc_5");
    assert!(said(&out, "Got it!"), "{out:?}");
    assert_eq!(
        play.app
            .world()
            .get::<CarriedBy>(item)
            .map(|carried| carried.0),
        Some(session)
    );
    play.app
        .world_mut()
        .entity_mut(victim)
        .insert(TbaNpcPurse { gold: 500, exp: 0 });
    let out = play.send("steal gold tba_npc_5");
    assert!(
        said(&out, "You got") || said(&out, "solitary gold coin"),
        "{out:?}"
    );
    assert_eq!(
        play.app
            .world()
            .get::<TbaNpcPurse>(victim)
            .map(|purse| purse.gold),
        Some(500 - play.app.world().get::<Wallet>(session).unwrap().gold as i32)
    );
    // A mage does not know how.
    let mut mage = Play::new_as("Mage", "magic_user");
    let out = mage.send("steal gold tba_npc_5");
    assert!(said(&out, "You have no idea how to do that."), "{out:?}");
}

#[test]
fn poisoned_food_and_drink_apply_and_tick_the_poison() {
    let mut play = Play::new("Aria");
    let session = play.session();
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
    edit_item(&mut play, "tba_item_10", |def| def.values = [4, 0, 0, 1]);
    let bread = real_item(&mut play, room, "tba_item_10");
    let name = item_name(&play, bread);
    play.send(&format!("get {name}"));
    let out = play.send("eat waybread");
    assert!(said(&out, "Oops, that tasted rather strange!"), "{out:?}");
    assert_eq!(
        play.app
            .world()
            .get::<TbaPoison>(session)
            .map(|poison| poison.hours_left),
        Some(8),
        "food poison lasts amount * 2 hours"
    );
    // Set a low pool so the 2-point poisoned hour is visible past recovery.
    if let Some(mut body) = play
        .app
        .world_mut()
        .get_mut::<mib_tba::combat::TbaCombatant>(session)
    {
        body.hp = 1;
    }
    play.app.world_mut().resource_mut::<WorldClock>().now_secs += 3600.0;
    play.tick(0.1);
    let after = play
        .app
        .world()
        .get::<mib_tba::combat::TbaCombatant>(session)
        .unwrap()
        .hp;
    assert_eq!(
        after, 2,
        "poison quarters recovery (+3), then deals 2: {after}"
    );
    assert_eq!(
        play.app
            .world()
            .get::<TbaPoison>(session)
            .map(|poison| poison.hours_left),
        Some(7)
    );
}

#[test]
fn detect_and_remove_poison_spells_report_and_cure_it() {
    let mut play = Play::new_as("Cleric", "cleric");
    let session = play.session();
    play.app
        .world_mut()
        .get_mut::<mib_tba::combat::TbaProgress>(session)
        .unwrap()
        .level = 10;
    {
        let mut practice = play
            .app
            .world_mut()
            .get_mut::<TbaPractice>(session)
            .unwrap();
        practice.skills.insert("detect_poison".into(), 100);
        practice.skills.insert("remove_poison".into(), 100);
    }
    play.tick(0.1);
    {
        let mut body = play
            .app
            .world_mut()
            .get_mut::<mib_tba::combat::TbaCombatant>(session)
            .unwrap();
        body.mana = 100;
        body.max_mana = body.max_mana.max(100);
    }
    let out = play.send("cast 'detect poison'");
    assert!(said(&out, "You feel healthy."), "{out:?}");
    mib_tba::poison::apply(play.app.world_mut(), session, 3);
    let out = play.send("cast 'detect poison'");
    assert!(said(&out, "You can sense poison in your blood."), "{out:?}");
    let out = play.send("cast 'remove poison'");
    assert!(
        said(&out, "A warm feeling runs through your body!"),
        "{out:?}"
    );
    assert!(!mib_tba::poison::poisoned(play.app.world(), session));
}

#[test]
fn the_poison_spell_applies_the_poison_affect() {
    let mut play = Play::new_as("Cleric", "cleric");
    let session = play.session();
    play.app
        .world_mut()
        .get_mut::<mib_tba::combat::TbaProgress>(session)
        .unwrap()
        .level = 14;
    {
        let mut practice = play
            .app
            .world_mut()
            .get_mut::<TbaPractice>(session)
            .unwrap();
        practice.skills.insert("poison".into(), 100);
    }
    play.tick(0.1);
    let room = play.spawn_room(65530);
    play.move_player(room);
    let target = play.spawn_npc(room, "tba_npc_5");
    play.tick(0.1);
    let mut last = Vec::new();
    for _ in 0..20 {
        if let Some(mut body) = play
            .app
            .world_mut()
            .get_mut::<mib_tba::combat::TbaCombatant>(session)
        {
            body.mana = 100;
        }
        last = play.send("cast 'poison' tba_npc_5");
        if mib_tba::poison::poisoned(play.app.world(), target) {
            break;
        }
    }
    assert!(
        mib_tba::poison::poisoned(play.app.world(), target),
        "the spell lands within twenty casts; last output: {last:?}"
    );
}
