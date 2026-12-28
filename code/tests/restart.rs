//! What a server restart must bring back: save a running world, boot a second
//! one from those documents through the real restore, and look.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod playtest;

use mib_core::prelude::*;
use mib_stdlib::prelude::{
    BoardConfig, BoardPosts, ContainedBy, GroundItem, Item, ItemId, Location, Room, RoomId,
    RoomIndex, RoomState, RoomTag, find_item_def, spawn_item_in_room,
};
use mib_tba::affects::{TbaDarkness, cast_darkness, tick_room_darkness};
use mib_tba::content::ZoneCommandKind;
use mib_tba::module::TbaContent;
use playtest::{boot_with_docs, saved_docs, settle};

fn room(app: &App, key: &str) -> Entity {
    app.world().resource::<RoomIndex>().map[&RoomId::from(key)]
}

fn is_dark(app: &App, room: Entity) -> bool {
    let world = app.world();
    let state = world.get::<RoomState>(room).expect("a room state");
    world
        .get::<Room>(room)
        .expect("a room")
        .effective_flags(state)
        .contains(&RoomTag::Dark)
}

/// Every board standing in a room, with how many posts it has.
fn boards(app: &mut App) -> Vec<(Entity, usize)> {
    let world = app.world_mut();
    world
        .query_filtered::<(Entity, &BoardPosts), With<Location>>()
        .iter(world)
        .map(|(entity, posts)| (entity, posts.posts.len()))
        .collect()
}

/// Age every zone past its lifespan and run the resets.
fn reset_every_zone(app: &mut App) {
    for zone in &mut app
        .world_mut()
        .resource_mut::<mib_tba::zones::ZoneTracker>()
        .zones
    {
        zone.age_mins = 1.0e6;
    }
    settle(app);
}

/// A zone's container on a floor, and its room's key.
fn stocked_container(app: &mut App) -> (Entity, String) {
    let world = app.world_mut();
    let content = world.resource::<TbaContent>().clone();
    for command in content.zones.values().flat_map(|zone| &zone.commands) {
        let ZoneCommandKind::PutItem { container, .. } = &command.command else {
            continue;
        };
        let found = world
            .query::<(Entity, &Item, &Location)>()
            .iter(world)
            .find(|(_, item, _)| &item.def_id == container)
            .map(|(entity, _, location)| (entity, location.room));
        if let Some((entity, room)) = found {
            let key = world.get::<Room>(room).expect("a room").key.to_string();
            return (entity, key);
        }
    }
    panic!("some zone fills a container on a floor");
}

fn count(app: &mut App, id: &ItemId) -> usize {
    let world = app.world_mut();
    world
        .query::<&Item>()
        .iter(world)
        .filter(|item| &item.def_id == id)
        .count()
}

/// Booting the whole world is slow, so one pair of boots serves every check.
#[test]
fn a_restart_keeps_what_players_and_spells_did() {
    let mut app = boot_with_docs(Vec::new());

    // A darkness spell in the Temple of Midgaard, two of its five hours gone.
    // The temple is indoors, so no daylight pass clears its flag.
    let temple = room(&app, "tba.3001");
    assert!(cast_darkness(app.world_mut(), temple));
    tick_room_darkness(app.world_mut(), 2);

    // A post on every board.
    let placed = boards(&mut app);
    assert!(placed.len() > 1, "the world has boards");
    for (board, _) in &placed {
        let id = app.world().get::<Item>(*board).unwrap().def_id.clone();
        let def = app.world().resource::<BoardConfig>().0[&id].clone();
        let mut posts = app.world_mut().get_mut::<BoardPosts>(*board).unwrap();
        posts
            .push(&def, "Aria", "hello", "a post", 1_700_000_000)
            .expect("posted");
    }

    // The zone files remove and re-drop each board on every reset; Circle keeps
    // the posts in a file, so that loses nothing.
    reset_every_zone(&mut app);
    let after = boards(&mut app);
    assert_eq!(
        after.len(),
        placed.len(),
        "a reset loses or doubles no board"
    );
    assert!(after.iter().all(|(_, posts)| *posts == 1), "{after:?}");

    // A player's bread in a container a zone put on a floor.
    let (chest, key) = stocked_container(&mut app);
    let chest_id = app.world().get::<Item>(chest).unwrap().def_id.clone();
    let bread = ItemId::from("tba_item_3010");
    let world = app.world_mut();
    let def = find_item_def(world, &bread).expect("bread");
    let mine = spawn_item_in_room(world, &RoomId::from(key.as_str()), &bread, &def).unwrap();
    world.get_mut::<Item>(mine).unwrap().name = "Aria's bread".to_owned();
    world
        .entity_mut(mine)
        .remove::<(Location, GroundItem)>()
        .insert(ContainedBy(chest));
    settle(&mut app);
    let chests = count(&mut app, &chest_id);

    let mut app = boot_with_docs(saved_docs(&app));

    let after = boards(&mut app);
    assert_eq!(
        after.len(),
        placed.len(),
        "a boot loses or doubles no board"
    );
    assert!(after.iter().all(|(_, posts)| *posts == 1), "{after:?}");

    assert_eq!(
        count(&mut app, &chest_id),
        chests,
        "the container is replaced"
    );
    let world = app.world_mut();
    let mine = world
        .query::<(Entity, &Item)>()
        .iter(world)
        .find(|(_, item)| item.name == "Aria's bread")
        .map(|(entity, _)| entity)
        .expect("the bread survives");
    let holder = world.get::<ContainedBy>(mine).expect("in a container").0;
    assert_eq!(world.get::<Item>(holder).unwrap().def_id, chest_id);
    let at = world.get::<Location>(holder).expect("on a floor").room;
    assert_eq!(world.get::<Room>(at).unwrap().key.as_str(), key);

    // The darkness resumes its countdown, ends, and is saved as over.
    let temple = room(&app, "tba.3001");
    assert!(is_dark(&app, temple));
    assert_eq!(
        app.world().get::<TbaDarkness>(temple).map(|d| d.hours_left),
        Some(3)
    );
    tick_room_darkness(app.world_mut(), 3);
    assert!(!is_dark(&app, temple));
    settle(&mut app);
    let saved = saved_docs(&app);
    let saved = saved
        .iter()
        .find(|doc| doc.save_id == "room:tba.3001")
        .expect("the temple is saved");
    assert!(!saved.components.contains_key("TbaDarkness"), "{saved:?}");
    assert!(
        !saved.components["RoomState"].to_string().contains("dark"),
        "{saved:?}"
    );
}
