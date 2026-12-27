//! The engine's own item commands, carried out here with their triggers.
//!
//! `get`, `drop`, `put` and the pack's `equip` / `unequip` are done by the
//! engine and the equipment module after the router, which would commit a
//! different object than the one a trigger approved whenever a script changed
//! the world in between (an actor teleported by a `get` trigger no longer finds
//! the object in the room the router looks in), and would run them after the
//! intake's own verbs from the same frame. Each is therefore resolved here as
//! the engine resolves it (its name matching is mirrored by
//! [`EngineView`]), the C's triggers run, and the move is committed on the very
//! object that was resolved, with the engine's messages. The command is then
//! marked handled.

use bevy::prelude::{Fixed, Time};
use dg_vm::BaseHost;
use dg_vm::dispatch::{drop_otrigger, drop_wtrigger, get_otrigger, remove_otrigger, wear_otrigger};
use dg_vm::{Uid, WorldHost};
use mib_core::prelude::*;
use mib_stdlib::prelude::{
    CarriedBy, ContainedBy, Container, ContainerContents, GroundItem, Item, Location, QuestEvent,
};

use super::common::{Dots, EngineView, article, find_all_dots, name_matches, prompt, tell};
use crate::content::{ItemExtraFlag, WearSlot};
use crate::dg::host::{EcsHost, wear_position};
use crate::dg::mobcmd::act::cap;
use crate::dg::mobcmd::quest_item;
use crate::equipment::{TbaEquipment, choose_slot, clear_worn, forget_worn, set_worn};
use crate::items::is_fixture;
use crate::module::TbaContent;

/// One of the engine's item commands, as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gated {
    Get { item: String, from: Option<String> },
    Drop { item: String },
    Put { item: String, into: String },
    LookIn { container: String },
    Equip { item: String },
    Unequip { slot: String },
}

/// Carry out `command` for `actor` in `room`, the C's triggers first.
pub fn perform(host: &mut EcsHost<'_>, actor: Entity, room: Entity, command: &Gated) {
    match command {
        Gated::Get { item, from } => get(host, actor, room, item, from.as_deref()),
        Gated::LookIn { container } => look_in(host, actor, room, container),
        Gated::Drop { item } => drop_item(host, actor, item),
        Gated::Put { item, into } => put(host, actor, room, item, into),
        Gated::Equip { item } => equip(host, actor, item),
        Gated::Unequip { slot } => unequip(host, actor, slot),
    }
}

// -- the engine's replies ----------------------------------------------------------

/// A `NoSuchTarget` error and the prompt.
fn deny(world: &mut World, session: Entity, message: String) {
    if let Some(mut output) = world.get_resource_mut::<Messages<OutputEvent>>() {
        output.write(OutputEvent {
            session,
            payload: OutboundPayload::error(ErrorKind::NoSuchTarget, message),
        });
    }
    prompt(world, session);
}

/// A system-channel notice and the prompt.
fn notice(world: &mut World, session: Entity, message: String) {
    if let Some(mut output) = world.get_resource_mut::<Messages<OutputEvent>>() {
        output.write(OutputEvent {
            session,
            payload: OutboundPayload::text(TextChannel::System, message),
        });
    }
    prompt(world, session);
}

// -- moving an object ----------------------------------------------------------------

/// Take an object out of the container that holds it: dropping `ContainedBy`
/// updates the container's `ContainerContents` relationship target.
fn leave_container(world: &mut World, item: Entity) {
    if let Ok(mut entity) = world.get_entity_mut(item) {
        entity.remove::<ContainedBy>();
    }
}

/// Take an object out of wherever it is: a wearer's equipment, a container,
/// the floor.
fn lift(world: &mut World, item: Entity) {
    forget_worn(world, item);
    leave_container(world, item);
    if let Ok(mut entity) = world.get_entity_mut(item) {
        entity.remove::<(Location, GroundItem, ContainedBy, CarriedBy)>();
    }
}

/// `obj_from_*` then `obj_to_char`.
fn take_into_hand(host: &mut EcsHost<'_>, item: Entity, actor: Entity) {
    lift(host.world, item);
    if let Ok(mut entity) = host.world.get_entity_mut(item) {
        entity.insert(CarriedBy(actor));
    }
    host.stamp_order(item);
}

/// The engine's `QuestEvent::Collected` for an item a player now carries.
fn collected(world: &mut World, player: Entity, item: Entity) {
    quest_item(world, player, item, |item, units| QuestEvent::Collected {
        player,
        item,
        units,
    });
}

/// The engine's `QuestEvent::Released` for an item a player put down.
fn released(world: &mut World, player: Entity, item: Entity) {
    quest_item(world, player, item, |item, units| QuestEvent::Released {
        player,
        item,
        units,
    });
}

/// The items the actor wears.
fn worn_items(world: &World, actor: Entity) -> Vec<Entity> {
    world
        .get::<TbaEquipment>(actor)
        .map(|equipment| equipment.slots.values().copied().collect())
        .unwrap_or_default()
}

/// Whether the object a trigger just ran for is still in the world.
fn alive(host: &EcsHost<'_>, obj: Uid) -> bool {
    host.entity(obj).is_some()
}

// -- get -----------------------------------------------------------------------------

/// The things in `pool` that `all` or `all.<name>` asks for, or `None` when
/// `typed` names a single one.
fn all_of(host: &EcsHost<'_>, typed: &str, pool: Vec<Entity>) -> Option<Vec<Entity>> {
    match find_all_dots(typed) {
        Dots::Indiv => None,
        Dots::All => Some(pool),
        Dots::AllDot(name) => Some(
            pool.into_iter()
                .filter(|entity| name_matches(&name, &item_name(host, *entity)))
                .collect(),
        ),
    }
}

/// What a container holds, or `None` when it holds nothing.
fn contents_of(world: &World, container: Entity) -> Option<Vec<Entity>> {
    world
        .get::<ContainerContents>(container)
        .map(|contents| contents.entities().to_vec())
        .filter(|contents| !contents.is_empty())
}

/// `look in <container>` (`look_in_obj`).
fn look_in(host: &mut EcsHost<'_>, actor: Entity, room: Entity, typed: &str) {
    let view = EngineView::new(host.world);
    let Some(container) = view.container(actor, room, typed) else {
        let other = view
            .carried(actor, typed)
            .or_else(|| view.ground(room, typed));
        let message = match other {
            Some(_) => "There's nothing inside that!".to_owned(),
            None => format!("There doesn't seem to be {} {typed} here.", article(typed)),
        };
        deny(host.world, actor, message);
        return;
    };
    let names: Vec<String> = contents_of(host.world, container)
        .unwrap_or_default()
        .into_iter()
        .map(|entity| item_name(host, entity))
        .collect();
    let name = item_name(host, container);
    notice(
        host.world,
        actor,
        if names.is_empty() {
            format!("In {name}: nothing.")
        } else {
            format!("In {name}: {}.", names.join(", "))
        },
    );
}

/// `get`, for one thing or `all` of them (`do_get`).
fn get(host: &mut EcsHost<'_>, actor: Entity, room: Entity, item: &str, from: Option<&str>) {
    let view = EngineView::new(host.world);
    // The C's `get <item> <container>` has no "from".
    let short_form = item
        .rsplit_once(char::is_whitespace)
        .filter(|(_, last)| from.is_none() && view.container(actor, room, last).is_some())
        .filter(|_| view.ground(room, item).is_none());
    if let Some((item, container)) = short_form {
        get(host, actor, room, item.trim(), Some(container));
        return;
    }
    let (pool, nothing) = match from {
        Some(name) => match view.container(actor, room, name) {
            Some(container) => (
                contents_of(host.world, container).unwrap_or_default(),
                format!("{} seems to be empty.", cap(&item_name(host, container))),
            ),
            None => (Vec::new(), format!("You see no {name} here.")),
        },
        None => (
            view.lying_in(room),
            "There doesn't seem to be anything here.".to_owned(),
        ),
    };
    let Some(targets) = all_of(host, item, pool) else {
        get_named(host, actor, room, item, from);
        return;
    };
    if targets.is_empty() {
        deny(host.world, actor, nothing);
        return;
    }
    for target in targets {
        // A trigger the last one ran may have taken this one away.
        if host.world.get_entity(target).is_ok() {
            take(host, actor, target, from);
        }
    }
}

/// `get` of a single named thing, resolved as the engine resolves it.
fn get_named(host: &mut EcsHost<'_>, actor: Entity, room: Entity, item: &str, from: Option<&str>) {
    let view = EngineView::new(host.world);
    let (target, source) = match from {
        Some(container_name) => {
            let Some(container) = view.container(actor, room, container_name) else {
                deny(
                    host.world,
                    actor,
                    format!("You see no {container_name} here."),
                );
                return;
            };
            let Some(contents) = host
                .world
                .get::<ContainerContents>(container)
                .map(|contents| contents.entities().to_vec())
            else {
                prompt(host.world, actor);
                return;
            };
            let Some(target) = view.in_contents(&contents, item) else {
                deny(
                    host.world,
                    actor,
                    format!("You see no {item} in the {container_name}."),
                );
                return;
            };
            (target, Some(container_name))
        }
        None => {
            if let Some(carried) = view.carried(actor, item) {
                let name = item_name(host, carried);
                notice(
                    host.world,
                    actor,
                    format!("You are already carrying {name}."),
                );
                return;
            }
            let Some(target) = view.ground(room, item) else {
                deny(host.world, actor, format!("You don't see {item} here."));
                return;
            };
            (target, None)
        }
    };
    take(host, actor, target, source);
}

/// `perform_get_from_room` / `perform_get_from_container`: `get_otrigger`
/// before the object moves.
fn take(host: &mut EcsHost<'_>, actor: Entity, target: Entity, source: Option<&str>) {
    if is_fixture(host.world, target) {
        let name = cap(&item_name(host, target));
        deny(host.world, actor, format!("{name}: you can't take that!"));
        return;
    }
    let name = item_name(host, target);
    match crate::carry::check_add(host.world, actor, target) {
        Ok(()) => {}
        Err(crate::carry::CarryRefusal::Count) => {
            deny(
                host.world,
                actor,
                format!("{}: you can't carry that many items.", cap(&name)),
            );
            return;
        }
        Err(crate::carry::CarryRefusal::Weight) => {
            deny(
                host.world,
                actor,
                format!("{}: you can't carry that much weight.", cap(&name)),
            );
            return;
        }
    }
    let (Some(obj), Some(ch)) = (host.uid(target), host.uid(actor)) else {
        prompt(host.world, actor);
        return;
    };
    if get_otrigger(host, obj, ch) == 0 || !alive(host, obj) {
        prompt(host.world, actor);
        return;
    }
    // Out of a bag they already carry is not an acquisition.
    let had = host
        .world
        .get::<ContainedBy>(target)
        .and_then(|bag| host.world.get::<CarriedBy>(bag.0))
        .is_some_and(|holder| holder.0 == actor);
    take_into_hand(host, target, actor);
    if !had {
        collected(host.world, actor, target);
    }
    let message = match source {
        Some(container_name) => format!("You take {name} from the {container_name}."),
        None => format!("You pick up {name}."),
    };
    notice(host.world, actor, message);
}

// -- drop and put ------------------------------------------------------------------------

/// `drop`, for one thing or `all` of them (`do_drop`).
fn drop_item(host: &mut EcsHost<'_>, actor: Entity, item: &str) {
    let worn = worn_items(host.world, actor);
    let view = EngineView::new(host.world);
    if let Some(targets) = all_of(host, item, view.held_unworn(actor, &worn)) {
        if targets.is_empty() {
            deny(
                host.world,
                actor,
                "You don't seem to be carrying anything.".to_owned(),
            );
        }
        for target in targets {
            if host.world.get_entity(target).is_ok() {
                drop_one(host, actor, target);
            }
        }
        return;
    }
    let Some(target) = view.carried_unworn(actor, item, &worn) else {
        deny(host.world, actor, "You aren't carrying that.".to_owned());
        return;
    };
    drop_one(host, actor, target);
}

/// `perform_drop`: `drop_otrigger`, then `drop_wtrigger`, then the cursed
/// check. The pack has no junk or donate. Only what the actor carries and does
/// not wear can be dropped, as in the C.
fn drop_one(host: &mut EcsHost<'_>, actor: Entity, target: Entity) {
    let (Some(obj), Some(ch)) = (host.uid(target), host.uid(actor)) else {
        prompt(host.world, actor);
        return;
    };
    if drop_otrigger(host, obj, ch) == 0 || !alive(host, obj) {
        prompt(host.world, actor);
        return;
    }
    if drop_wtrigger(host, obj, ch) == 0 || !alive(host, obj) {
        prompt(host.world, actor);
        return;
    }
    let name = item_name(host, target);
    if has_extra_flag(host, target, ItemExtraFlag::NoDrop) {
        tell(
            host.world,
            actor,
            &format!("You can't drop {name}, it must be CURSED!"),
        );
        prompt(host.world, actor);
        return;
    }
    let Some(room) = host
        .world
        .get::<Location>(actor)
        .map(|location| location.room)
    else {
        prompt(host.world, actor);
        return;
    };
    let spawned_at = host
        .world
        .get_resource::<Time<Fixed>>()
        .map_or(0.0, |time| time.elapsed_secs());
    lift(host.world, target);
    if let Ok(mut entity) = host.world.get_entity_mut(target) {
        entity.insert((Location { room }, GroundItem { spawned_at }));
    }
    host.stamp_order(target);
    released(host.world, actor, target);
    notice(host.world, actor, format!("You drop {name}."));
}

/// `put`, for one thing or `all` of them (`do_put`).
fn put(host: &mut EcsHost<'_>, actor: Entity, room: Entity, item: &str, into: &str) {
    let worn = worn_items(host.world, actor);
    let view = EngineView::new(host.world);
    let container = view.container(actor, room, into);
    let pool = view
        .held_unworn(actor, &worn)
        .into_iter()
        .filter(|entity| Some(*entity) != container)
        .collect();
    if let Some(targets) = all_of(host, item, pool) {
        if targets.is_empty() {
            deny(
                host.world,
                actor,
                format!("You don't seem to have anything to put in the {into}."),
            );
        }
        for target in targets {
            if host.world.get_entity(target).is_ok() {
                put_one(host, actor, room, Some(target), item, into);
            }
        }
        return;
    }
    let carried = view.carried_unworn(actor, item, &worn);
    put_one(host, actor, room, carried, item, into);
}

/// `perform_put`: `drop_otrigger` on the object going into the container. An
/// object lying on the floor is picked up by the engine's `put`, so it is asked
/// to be taken first.
fn put_one(
    host: &mut EcsHost<'_>,
    actor: Entity,
    room: Entity,
    carried: Option<Entity>,
    item: &str,
    into: &str,
) {
    let view = EngineView::new(host.world);
    let Some(target) = carried.or_else(|| view.ground(room, item)) else {
        deny(host.world, actor, format!("You don't have {item}."));
        return;
    };
    let Some(container) = view.container(actor, room, into) else {
        deny(host.world, actor, format!("You see no {into} here."));
        return;
    };
    if target == container {
        deny(
            host.world,
            actor,
            "You can't put something inside itself.".to_owned(),
        );
        return;
    }
    if carried.is_none() && is_fixture(host.world, target) {
        deny(host.world, actor, format!("You don't have {item}."));
        return;
    }
    if host.world.get::<Container>(container).is_none() {
        prompt(host.world, actor);
        return;
    }
    let (Some(obj), Some(ch)) = (host.uid(target), host.uid(actor)) else {
        prompt(host.world, actor);
        return;
    };
    if carried.is_none() && (get_otrigger(host, obj, ch) == 0 || !alive(host, obj)) {
        prompt(host.world, actor);
        return;
    }
    if drop_otrigger(host, obj, ch) == 0 || !alive(host, obj) {
        prompt(host.world, actor);
        return;
    }
    if has_extra_flag(host, target, ItemExtraFlag::NoDrop) {
        if host.world.get::<Location>(container).is_some() {
            // A cursed object cannot be left in a container on the floor.
            let name = item_name(host, target);
            deny(
                host.world,
                actor,
                format!("You can't get {name} out of your hand."),
            );
            return;
        }
        // The C curses a carried container that takes it; the pack keeps no
        // per-instance flags.
        host.unsupported(
            "put_curse_container",
            "the pack keeps no per-instance ITEM_NODROP to set on the container",
        );
    }
    // The script may have emptied or destroyed the container.
    let Some(capacity) = host.world.get::<Container>(container).map(|c| c.capacity) else {
        prompt(host.world, actor);
        return;
    };
    let held = host
        .world
        .get::<ContainerContents>(container)
        .map_or(0, |contents| contents.entities().len());
    if held as u64 >= u64::from(capacity) {
        let name = item_name(host, container);
        deny(host.world, actor, format!("{name} can't hold any more."));
        return;
    }
    lift(host.world, target);
    // `lift` removes any `ContainedBy`; inserting it here adds the item to the
    // container's `ContainerContents` relationship target.
    if let Ok(mut entity) = host.world.get_entity_mut(target) {
        entity.insert(ContainedBy(container));
    }
    host.stamp_order(target);
    let (name, container_name) = (item_name(host, target), item_name(host, container));
    notice(
        host.world,
        actor,
        format!("You put {name} in {container_name}."),
    );
    // Into a bag they carry, the item is still theirs.
    let kept = host
        .world
        .get::<CarriedBy>(container)
        .is_some_and(|holder| holder.0 == actor);
    match (carried.is_some(), kept) {
        (true, false) => released(host.world, actor, target),
        (false, true) => collected(host.world, actor, target),
        _ => {}
    }
}

// -- equip and unequip ----------------------------------------------------------------------

/// `equip <item>` with `perform_wear`'s trigger: `wear_otrigger` with the
/// position the item will take.
fn equip(host: &mut EcsHost<'_>, actor: Entity, item: &str) {
    let view = EngineView::new(host.world);
    let Some(target) = view.carried(actor, item) else {
        deny(host.world, actor, "You aren't carrying that.".to_owned());
        return;
    };
    let name = item_name(host, target);
    let Some(def) = def_of(host, target) else {
        deny(host.world, actor, format!("You can't equip {name}."));
        return;
    };
    let worn = host
        .world
        .get::<TbaEquipment>(actor)
        .map(|equipment| equipment.slots.clone())
        .unwrap_or_default();
    if worn.values().any(|entity| *entity == target) {
        notice(
            host.world,
            actor,
            format!("You are already wearing {name}."),
        );
        return;
    }
    let Some(slot) = choose_slot(&def, &worn) else {
        if def.slots.is_empty() {
            deny(host.world, actor, format!("You can't equip {name}."));
        } else {
            let slots: Vec<String> = def
                .slots
                .iter()
                .map(|slot| slot.display_name().to_owned())
                .collect();
            deny(
                host.world,
                actor,
                format!("You have no free slot for {name} ({}).", slots.join(", ")),
            );
        }
        return;
    };
    let (Some(obj), Some(ch)) = (host.uid(target), host.uid(actor)) else {
        prompt(host.world, actor);
        return;
    };
    // `(obj->carried_by != ch)` after the trigger: a script that wore, moved
    // or destroyed the object ends the command, and so does one that filled
    // the position.
    if wear_otrigger(host, obj, ch, wear_position(slot)) == 0
        || host.obj_carried_by(obj) != Some(ch)
        || host
            .world
            .get::<TbaEquipment>(actor)
            .is_some_and(|equipment| equipment.worn(slot).is_some())
    {
        prompt(host.world, actor);
        return;
    }
    set_worn(host.world, actor, slot, target);
    host.stamp_order(target);
    notice(
        host.world,
        actor,
        format!("You equip {name} ({}).", slot.display_name()),
    );
}

/// `unequip <slot>` with `perform_remove`'s cursed check and `remove_otrigger`.
fn unequip(host: &mut EcsHost<'_>, actor: Entity, slot_word: &str) {
    let Some(slot) = WearSlot::parse(slot_word) else {
        deny(
            host.world,
            actor,
            format!("There's no such slot as {slot_word}."),
        );
        return;
    };
    let Some(target) = host
        .world
        .get::<TbaEquipment>(actor)
        .and_then(|equipment| equipment.worn(slot))
    else {
        deny(
            host.world,
            actor,
            format!(
                "You aren't wearing anything on your {}.",
                slot.display_name()
            ),
        );
        return;
    };
    let name = item_name(host, target);
    if has_extra_flag(host, target, ItemExtraFlag::NoDrop) {
        tell(
            host.world,
            actor,
            &format!("You can't remove {name}, it must be CURSED!"),
        );
        prompt(host.world, actor);
        return;
    }
    if crate::carry::carried_count(host.world, actor) >= crate::carry::max_count(host.world, actor)
    {
        tell(
            host.world,
            actor,
            &format!("{name}: you can't carry that many items."),
        );
        prompt(host.world, actor);
        return;
    }
    let (Some(obj), Some(ch)) = (host.uid(target), host.uid(actor)) else {
        prompt(host.world, actor);
        return;
    };
    if remove_otrigger(host, obj, ch) == 0
        || host
            .world
            .get::<TbaEquipment>(actor)
            .and_then(|equipment| equipment.worn(slot))
            != Some(target)
    {
        prompt(host.world, actor);
        return;
    }
    clear_worn(host.world, actor, slot);
    host.stamp_order(target);
    notice(host.world, actor, format!("You remove {name}."));
}

// -- the prototype --------------------------------------------------------------------------

/// The prototype definition of an item.
fn def_of(host: &EcsHost<'_>, item: Entity) -> Option<crate::content::TbaItemDef> {
    let def_id = host.world.get::<Item>(item)?.def_id.clone();
    host.world
        .get_resource::<TbaContent>()?
        .items
        .get(&def_id)
        .cloned()
}

/// Whether an item carries an extra flag (prototype or per-instance override).
pub fn has_extra_flag(host: &EcsHost<'_>, item: Entity, flag: ItemExtraFlag) -> bool {
    crate::items::has_extra_flag(host.world, item, flag)
}

/// The short description of an item.
pub fn item_name(host: &EcsHost<'_>, item: Entity) -> String {
    host.world
        .get::<Item>(item)
        .map(|item| item.name.clone())
        .unwrap_or_default()
}
