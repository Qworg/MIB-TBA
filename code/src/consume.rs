//! `eat`, `taste`, `drink`, `sip`, `quaff`, `fill`, `pour`, `use` and `recite`
//! (`do_eat`, `do_drink` and `do_pour` in `act.item.c`, `do_use` in
//! `act.other.c` and `mag_objectmagic` in `spell_parser.c`), each running the
//! object's `consume` trigger where the C does.
//!
//! Food and drink change the player's persisted conditions
//! ([`crate::conditions`]), and a limited drink container's remaining liquid,
//! liquid type, poison bit and weight are kept per object in
//! [`DgObjOverride`](crate::dg::host::DgObjOverride). Wands and staves spend a
//! charge and call `magic_call_magic`, which runs the cast triggers and the
//! pack's spell effect.

use dg_vm::dispatch::consume_otrigger;
use dg_vm::lookup::NUM_WEARS;
use dg_vm::magic::MagicHost;
use dg_vm::types::{OCMD_DRINK, OCMD_EAT, OCMD_QUAFF};
use dg_vm::{BaseHost, Uid, WorldHost};
use mib_core::prelude::*;
use mib_stdlib::content::Sector;
use mib_stdlib::prelude::{Item, Location, Room};

use super::common::{
    Number, article, bare, carrying, find_obj, is_name, names_thing, pick, split_number, tell,
    tell_room,
};
use crate::conditions::{DRUNK, HUNGER, THIRST, condition, gain_condition};
use crate::content::{TbaItemDef, TbaItemKind, WearSlot};
use crate::dg::host::EcsHost;
use crate::dg::host::magic::{MAG_AREAS, MAG_MASSES};
use crate::dg::mobcmd::act::{ActObj, ActVict, Flags, To, act_full};
use crate::dg::waits::DgWaits;
use crate::equipment::{TbaEquipment, forget_worn};
use crate::items::{
    effective_keywords, effective_values, effective_weight, set_effective_keywords,
    set_effective_value, set_effective_weight,
};
use crate::module::TbaContent;

/// `drinks[]`: what a drink container holds, by liquid number.
const LIQUIDS: [&str; 16] = [
    "water",
    "beer",
    "wine",
    "ale",
    "dark ale",
    "whisky",
    "lemonade",
    "firebreather",
    "local speciality",
    "slime mold juice",
    "milk",
    "tea",
    "coffee",
    "blood",
    "salt water",
    "clear water",
];

/// `drinknames[]`: the one-word alias added to a filled container (`LIQ_*`).
const DRINK_NAMES: [&str; 16] = [
    "water",
    "beer",
    "wine",
    "ale",
    "ale",
    "whisky",
    "lemonade",
    "firebreather",
    "local",
    "juice",
    "milk",
    "tea",
    "coffee",
    "blood",
    "salt",
    "water",
];

/// `drink_aff[][3]` (`constants.c:551`): effects on `DRUNK`, `HUNGER`, `THIRST`
/// per unit drunk, before the C's `/ 4`.
const DRINK_AFF: [[i32; 3]; 16] = [
    [0, 1, 10],
    [3, 2, 5],
    [5, 2, 5],
    [2, 2, 5],
    [1, 2, 5],
    [6, 1, 4],
    [0, 1, 8],
    [10, 0, 0],
    [3, 3, 3],
    [0, 4, -8],
    [0, 3, 6],
    [0, 1, 6],
    [0, 1, 6],
    [0, 2, -1],
    [0, 1, -2],
    [0, 0, 13],
];

/// `DEFAULT_WAND_LVL` and `DEFAULT_STAFF_LVL` (`spells.h`).
const DEFAULT_WAND_LVL: i32 = 14;
const DEFAULT_STAFF_LVL: i32 = 14;

/// The prototype definition of an object.
fn def_of(host: &EcsHost<'_>, obj: Uid) -> Option<TbaItemDef> {
    let entity = host.entity(obj)?;
    let def_id = host.world.get::<Item>(entity)?.def_id.clone();
    host.world
        .get_resource::<TbaContent>()?
        .items
        .get(&def_id)
        .cloned()
}

/// The entity of a script object id.
fn entity_of(host: &EcsHost<'_>, obj: Uid) -> Option<Entity> {
    host.entity(obj)
}

/// `extract_obj` for a consumed object: out of any wearer's equipment, its
/// waits cancelled, and gone.
fn extract_obj(host: &mut EcsHost<'_>, obj: Uid) {
    let Some(entity) = host.entity(obj) else {
        return;
    };
    forget_worn(host.world, entity);
    if let Some(mut waits) = host.world.get_resource_mut::<DgWaits>() {
        waits.cancel_owner(obj);
    }
    host.world.despawn(entity);
}

/// The liquid index a container holds (`DRINK_CON_LIQ`: out of range reads as
/// water).
fn liquid_index(values: [i32; 4]) -> usize {
    match usize::try_from(values[2]) {
        Ok(index) if index < LIQUIDS.len() => index,
        _ => 0,
    }
}

/// `LIMITED_DRINK_CONTAINER`: both capacity and remaining amount are present.
fn limited(values: [i32; 4]) -> bool {
    values[0] >= 0 && values[1] >= 0
}

/// `EMPTY_DRINK_CONTAINER`.
fn empty(values: [i32; 4]) -> bool {
    limited(values) && values[1] < 1
}

/// `name_from_drinkcon`: drop the liquid's alias word from the container's
/// keyword list when its last drop is gone.
fn remove_liquid_name(world: &mut World, entity: Entity, values: [i32; 4]) {
    let liq = liquid_index(values);
    let current = effective_keywords(world, entity);
    let kept: Vec<&str> = current
        .split_whitespace()
        .filter(|word| !word.eq_ignore_ascii_case(DRINK_NAMES[liq]))
        .collect();
    let next = kept.join(" ");
    if next != current {
        set_effective_keywords(world, entity, &next);
    }
}

/// `name_to_drinkcon`: append the liquid's alias word to the container's
/// keyword list.
fn add_liquid_name(world: &mut World, entity: Entity, liquid: usize) {
    let name = DRINK_NAMES[liquid.min(DRINK_NAMES.len() - 1)];
    let current = effective_keywords(world, entity);
    if current
        .split_whitespace()
        .any(|word| word.eq_ignore_ascii_case(name))
    {
        return;
    }
    let next = if current.trim().is_empty() {
        name.to_owned()
    } else {
        format!("{} {name}", current.trim())
    };
    set_effective_keywords(world, entity, &next);
}

/// `weight_change_object(obj, delta)` for a limited container: its own weight
/// changes by `delta`, never below zero.
fn change_weight(world: &mut World, entity: Entity, delta: i32) {
    let current = effective_weight(world, entity);
    set_effective_weight(world, entity, current.saturating_add(delta).max(0));
}

/// `spell_create_water` (`spells.c:29-55`): fill a drink container with water.
/// Returns whether the "`$p` is filled." line should be shown (the slime
/// conversion and an already-full container are silent).
pub fn spell_create_water(world: &mut World, item: Entity) -> bool {
    let kind = world.get::<Item>(item).and_then(|entry| {
        world
            .get_resource::<TbaContent>()?
            .items
            .get(&entry.def_id)
            .map(|def| def.kind)
    });
    if kind != Some(TbaItemKind::DrinkContainer) {
        return false;
    }
    let values = effective_values(world, item).unwrap_or([0; 4]);
    if values[2] != 0 && values[1] != 0 {
        // A non-water liquid is turned into slime, keeping its volume.
        remove_liquid_name(world, item, values);
        set_effective_value(world, item, 2, 9);
        add_liquid_name(world, item, 9);
        return false;
    }
    let water = (values[0] - values[1]).max(0);
    if water <= 0 {
        return false;
    }
    if values[1] >= 0 {
        remove_liquid_name(world, item, values);
    }
    set_effective_value(world, item, 2, 0);
    set_effective_value(world, item, 1, values[1].saturating_add(water));
    add_liquid_name(world, item, 0);
    change_weight(world, item, water);
    true
}

/// `do_eat`; `taste` nibbles instead.
pub fn do_eat(host: &mut EcsHost<'_>, ch: Entity, args: &str, taste: bool) {
    let (arg, _) = super::common::one_argument(args);
    if arg.is_empty() {
        tell(host.world, ch, "Eat what?");
        return;
    }
    let list = carrying(host, ch);
    let Some(food) = find_obj(host, &list, &arg) else {
        tell(
            host.world,
            ch,
            &format!(
                "You don't seem to have {} {}.",
                article(bare(&arg)),
                bare(&arg)
            ),
        );
        return;
    };
    let kind = def_of(host, food).map(|def| def.kind);
    if taste
        && matches!(
            kind,
            Some(TbaItemKind::DrinkContainer | TbaItemKind::Fountain)
        )
    {
        do_drink(host, ch, args, true);
        return;
    }
    if kind != Some(TbaItemKind::Food) {
        tell(host.world, ch, "You can't eat THAT!");
        return;
    }
    if condition(host.world, ch, HUNGER) > 20 {
        tell(host.world, ch, "You are too full to eat more!");
        return;
    }
    let Some(ch_uid) = host.uid(ch) else {
        return;
    };
    if consume_otrigger(host, food, ch_uid, OCMD_EAT) == 0 {
        return;
    }
    let Some(obj_entity) = entity_of(host, food) else {
        return;
    };
    let name = host.name(food);
    let who = host.name(ch_uid);
    if taste {
        tell(
            host.world,
            ch,
            &format!("You nibble a little bit of {name}."),
        );
        tell_room(
            host.world,
            ch,
            &format!("{who} tastes a little bit of {name}."),
            &[],
        );
    } else {
        tell(host.world, ch, &format!("You eat {name}."));
        tell_room(host.world, ch, &format!("{who} eats {name}."), &[]);
    }
    let values = effective_values(host.world, obj_entity).unwrap_or([0; 4]);
    let amount = if taste { 1 } else { values[0] };
    gain_condition(host.world, ch, HUNGER, amount);
    if condition(host.world, ch, HUNGER) > 20 {
        tell(host.world, ch, "You are full.");
    }
    if values[3] != 0 {
        tell(host.world, ch, "Oops, that tasted rather strange!");
        tell_room(
            host.world,
            ch,
            &format!("{who} coughs and utters some strange sounds."),
            &[],
        );
        let duration = u32::try_from(amount.max(0)).unwrap_or(0).saturating_mul(2);
        crate::poison::apply(host.world, ch, duration);
    }
    if taste {
        let left = values[0].wrapping_sub(1);
        set_effective_value(host.world, obj_entity, 0, left);
        if left == 0 {
            tell(host.world, ch, "There's nothing left now.");
            extract_obj(host, food);
        }
    } else {
        extract_obj(host, food);
    }
}

/// `do_drink`; `sip` takes a taste instead of a drink.
pub fn do_drink(host: &mut EcsHost<'_>, ch: Entity, args: &str, sip: bool) {
    let (arg, _) = super::common::one_argument(args);
    let Some(ch_uid) = host.uid(ch) else {
        return;
    };
    let who = host.name(ch_uid);
    if arg.is_empty() {
        let in_water = host
            .world
            .get::<Location>(ch)
            .and_then(|location| host.world.get::<Room>(location.room))
            .is_some_and(|room| {
                matches!(
                    room.sector,
                    Sector::WaterSwim | Sector::WaterNoSwim | Sector::Underwater
                )
            });
        if in_water {
            if condition(host.world, ch, HUNGER) > 20 && condition(host.world, ch, THIRST) > 0 {
                tell(host.world, ch, "Your stomach can't contain anymore!");
            }
            tell_room(
                host.world,
                ch,
                &format!("{who} takes a refreshing drink."),
                &[],
            );
            tell(host.world, ch, "You take a refreshing drink.");
            gain_condition(host.world, ch, THIRST, 1);
            if condition(host.world, ch, THIRST) > 20 {
                tell(host.world, ch, "You don't feel thirsty any more.");
            }
        } else {
            tell(host.world, ch, "Drink from what?");
        }
        return;
    }
    // One count runs through the carried objects and then the room's.
    let (number, name) = split_number(&arg);
    let carried = carrying(host, ch);
    let lying = lying_in_room(host, ch);
    let all: Vec<(Uid, bool)> = carried
        .into_iter()
        .map(|uid| (uid, false))
        .chain(lying.into_iter().map(|uid| (uid, true)))
        .collect();
    let matches = |(uid, _): (Uid, bool)| names_thing(name, &host.name(uid), &host.keywords(uid));
    // `last.name` is the last match of the carried list, and only without one
    // there the last of the room's.
    let picked = match number {
        Number::Last => {
            let (carried, lying): (Vec<_>, Vec<_>) = all.iter().copied().partition(|(_, g)| !g);
            pick(carried, number, matches).or_else(|| pick(lying, number, matches))
        }
        _ => pick(all.iter().copied(), number, matches),
    };
    let Some((temp, on_ground)) = picked else {
        tell(host.world, ch, "You can't find it!");
        return;
    };
    let Some(def) = def_of(host, temp) else {
        tell(host.world, ch, "You can't drink from that!");
        return;
    };
    if !matches!(
        def.kind,
        TbaItemKind::DrinkContainer | TbaItemKind::Fountain
    ) {
        tell(host.world, ch, "You can't drink from that!");
        return;
    }
    let Some(temp_entity) = entity_of(host, temp) else {
        return;
    };
    if on_ground && def.kind == TbaItemKind::DrinkContainer {
        tell(
            host.world,
            ch,
            "You have to be holding that to drink from it.",
        );
        return;
    }
    if condition(host.world, ch, DRUNK) > 10 && condition(host.world, ch, THIRST) > 0 {
        tell(
            host.world,
            ch,
            "You can't seem to get close enough to your mouth.",
        );
        tell_room(
            host.world,
            ch,
            &format!("{who} tries to drink but misses their mouth!"),
            &[],
        );
        return;
    }
    if condition(host.world, ch, HUNGER) > 20 && condition(host.world, ch, THIRST) > 0 {
        tell(host.world, ch, "Your stomach can't contain anymore!");
        return;
    }
    let values = effective_values(host.world, temp_entity).unwrap_or(def.values);
    if empty(values) {
        tell(host.world, ch, "It is empty.");
        return;
    }
    if consume_otrigger(host, temp, ch_uid, OCMD_DRINK) == 0 {
        return;
    }
    let liquid_idx = liquid_index(values);
    let liquid = LIQUIDS[liquid_idx];
    let name = host.name(temp);
    let mut amount = if sip {
        tell_room(host.world, ch, &format!("{who} sips from {name}."), &[]);
        tell(host.world, ch, &format!("It tastes like {liquid}."));
        1
    } else {
        tell_room(
            host.world,
            ch,
            &format!("{who} drinks {liquid} from {name}."),
            &[],
        );
        tell(host.world, ch, &format!("You drink the {liquid}."));
        if DRINK_AFF[liquid_idx][DRUNK] > 0 {
            (25 - condition(host.world, ch, THIRST)) / DRINK_AFF[liquid_idx][DRUNK]
        } else {
            i32::try_from(host.rand_number(3, 10)).unwrap_or(3)
        }
    };
    let limited_container = limited(values);
    if limited_container {
        amount = amount.min(values[1]).max(0);
    }
    if limited_container {
        let weight = amount.min(effective_weight(host.world, temp_entity));
        change_weight(host.world, temp_entity, -weight);
    }
    gain_condition(
        host.world,
        ch,
        DRUNK,
        DRINK_AFF[liquid_idx][DRUNK] * amount / 4,
    );
    gain_condition(
        host.world,
        ch,
        HUNGER,
        DRINK_AFF[liquid_idx][HUNGER] * amount / 4,
    );
    gain_condition(
        host.world,
        ch,
        THIRST,
        DRINK_AFF[liquid_idx][THIRST] * amount / 4,
    );
    if condition(host.world, ch, DRUNK) > 10 {
        tell(host.world, ch, "You feel drunk.");
    }
    if condition(host.world, ch, THIRST) > 20 {
        tell(host.world, ch, "You don't feel thirsty any more.");
    }
    if condition(host.world, ch, HUNGER) > 20 {
        tell(host.world, ch, "You are full.");
    }
    if values[3] != 0 {
        tell(host.world, ch, "Oops, it tasted rather strange!");
        tell_room(
            host.world,
            ch,
            &format!("{who} chokes and utters some strange sounds."),
            &[],
        );
        let duration = u32::try_from(amount.max(0)).unwrap_or(0).saturating_mul(3);
        crate::poison::apply(host.world, ch, duration);
    }
    if limited_container {
        let left = values[1].saturating_sub(amount);
        set_effective_value(host.world, temp_entity, 1, left);
        if left <= 0 {
            remove_liquid_name(host.world, temp_entity, values);
            set_effective_value(host.world, temp_entity, 2, 0);
            set_effective_value(host.world, temp_entity, 3, 0);
        }
    }
}

/// The objects lying in the character's room, oldest first.
fn lying_in_room(host: &EcsHost<'_>, ch: Entity) -> Vec<Uid> {
    let Some(room) = host
        .world
        .get::<Location>(ch)
        .and_then(|location| host.uid(location.room))
    else {
        return Vec::new();
    };
    host.room_contents(room)
}

/// One word and the rest, as the C's `two_arguments` produces them.
fn two_arguments(args: &str) -> (String, String) {
    let (first, rest) = super::common::one_argument(args);
    let (second, _) = super::common::one_argument(rest);
    (first, second)
}

/// `do_pour` with `SCMD_POUR`: `pour <from> out` or `pour <from> <into>`.
pub fn do_pour(host: &mut EcsHost<'_>, ch: Entity, args: &str) {
    let Some(ch_uid) = host.uid(ch) else {
        return;
    };
    let who = host.name(ch_uid);
    let (arg1, arg2) = two_arguments(args);
    if arg1.is_empty() {
        tell(host.world, ch, "From what do you want to pour?");
        return;
    }
    let carried = carrying(host, ch);
    let Some(from) = find_obj(host, &carried, &arg1) else {
        tell(host.world, ch, "You can't find it!");
        return;
    };
    let Some(from_def) = def_of(host, from) else {
        tell(host.world, ch, "You can't pour from that!");
        return;
    };
    if from_def.kind != TbaItemKind::DrinkContainer {
        tell(host.world, ch, "You can't pour from that!");
        return;
    }
    let Some(from_entity) = entity_of(host, from) else {
        return;
    };
    let from_values = effective_values(host.world, from_entity).unwrap_or(from_def.values);
    if empty(from_values) {
        tell(
            host.world,
            ch,
            &format!("The {} is empty.", host.name(from)),
        );
        return;
    }
    if arg2.is_empty() {
        tell(host.world, ch, "Where do you want it?  Out or in what?");
        return;
    }
    if arg2 == "out" {
        if !limited(from_values) {
            tell(
                host.world,
                ch,
                "You can't pour that out! There's simply too much in it.",
            );
            return;
        }
        tell_room(
            host.world,
            ch,
            &format!("{who} empties {}.", host.name(from)),
            &[],
        );
        tell(host.world, ch, &format!("You empty {}.", host.name(from)));
        let amount = from_values[1].max(0);
        change_weight(
            host.world,
            from_entity,
            -amount.min(effective_weight(host.world, from_entity)),
        );
        remove_liquid_name(host.world, from_entity, from_values);
        set_effective_value(host.world, from_entity, 1, 0);
        set_effective_value(host.world, from_entity, 2, 0);
        set_effective_value(host.world, from_entity, 3, 0);
        return;
    }
    let Some(to) = find_obj(host, &carried, &arg2) else {
        tell(host.world, ch, "You can't find it!");
        return;
    };
    let Some(to_def) = def_of(host, to) else {
        tell(host.world, ch, "You can't pour anything into that.");
        return;
    };
    if !matches!(
        to_def.kind,
        TbaItemKind::DrinkContainer | TbaItemKind::Fountain
    ) {
        tell(host.world, ch, "You can't pour anything into that.");
        return;
    }
    let Some(to_entity) = entity_of(host, to) else {
        return;
    };
    let to_values = effective_values(host.world, to_entity).unwrap_or(to_def.values);
    if to == from {
        tell(host.world, ch, "A most unproductive effort.");
        return;
    }
    if !empty(to_values) && to_values[2] != from_values[2] {
        tell(host.world, ch, "There is already another liquid in it!");
        return;
    }
    if !limited(to_values) || to_values[1] >= to_values[0] {
        tell(host.world, ch, "There is no room for more.");
        return;
    }
    let liquid = LIQUIDS[liquid_index(from_values)];
    tell(
        host.world,
        ch,
        &format!("You pour the {liquid} into the {arg2}."),
    );
    if empty(to_values) {
        add_liquid_name(host.world, to_entity, liquid_index(from_values));
    }
    set_effective_value(host.world, to_entity, 2, from_values[2]);
    let room = to_values[0].saturating_sub(to_values[1]);
    let (amount, from_left) = if limited(from_values) {
        let amount = from_values[1].min(room).max(0);
        (amount, Some(from_values[1].saturating_sub(amount)))
    } else {
        (room.max(0), None)
    };
    set_effective_value(
        host.world,
        to_entity,
        1,
        to_values[1].saturating_add(amount),
    );
    if let Some(left) = from_left {
        set_effective_value(host.world, from_entity, 1, left);
        change_weight(
            host.world,
            from_entity,
            -amount.min(effective_weight(host.world, from_entity)),
        );
        if left <= 0 {
            remove_liquid_name(host.world, from_entity, from_values);
            set_effective_value(host.world, from_entity, 2, 0);
            set_effective_value(host.world, from_entity, 3, 0);
        }
    }
    if from_values[3] != 0 || to_values[3] != 0 {
        set_effective_value(host.world, to_entity, 3, 1);
    }
    change_weight(host.world, to_entity, amount);
}

/// `do_pour` with `SCMD_FILL`: `fill <container> <fountain>`.
pub fn do_fill(host: &mut EcsHost<'_>, ch: Entity, args: &str) {
    let Some(ch_uid) = host.uid(ch) else {
        return;
    };
    let who = host.name(ch_uid);
    let (arg1, arg2) = two_arguments(args);
    if arg1.is_empty() {
        tell(
            host.world,
            ch,
            "What do you want to fill?  And what are you filling it from?",
        );
        return;
    }
    let carried = carrying(host, ch);
    let Some(to) = find_obj(host, &carried, &arg1) else {
        tell(host.world, ch, "You can't find it!");
        return;
    };
    let Some(to_def) = def_of(host, to) else {
        tell(host.world, ch, "You can't find it!");
        return;
    };
    if to_def.kind != TbaItemKind::DrinkContainer {
        tell(
            host.world,
            ch,
            &format!("You can't fill {}!", host.name(to)),
        );
        return;
    }
    let Some(to_entity) = entity_of(host, to) else {
        return;
    };
    if arg2.is_empty() {
        tell(
            host.world,
            ch,
            &format!("What do you want to fill {} from?", host.name(to)),
        );
        return;
    }
    let lying = lying_in_room(host, ch);
    let from = lying
        .into_iter()
        .find(|uid| names_thing(&arg2, &host.name(*uid), &host.keywords(*uid)));
    let Some(from) = from else {
        tell(
            host.world,
            ch,
            &format!("There doesn't seem to be {} {arg2} here.", article(&arg2)),
        );
        return;
    };
    let Some(from_def) = def_of(host, from) else {
        tell(host.world, ch, "There doesn't seem to be anything here.");
        return;
    };
    if from_def.kind != TbaItemKind::Fountain {
        tell(
            host.world,
            ch,
            &format!("You can't fill something from {}.", host.name(from)),
        );
        return;
    }
    let Some(from_entity) = entity_of(host, from) else {
        return;
    };
    let from_values = effective_values(host.world, from_entity).unwrap_or(from_def.values);
    if empty(from_values) {
        tell(
            host.world,
            ch,
            &format!("The {} is empty.", host.name(from)),
        );
        return;
    }
    let to_values = effective_values(host.world, to_entity).unwrap_or(to_def.values);
    if to == from {
        tell(host.world, ch, "A most unproductive effort.");
        return;
    }
    if !empty(to_values) && to_values[2] != from_values[2] {
        tell(host.world, ch, "There is already another liquid in it!");
        return;
    }
    if !limited(to_values) || to_values[1] >= to_values[0] {
        tell(host.world, ch, "There is no room for more.");
        return;
    }
    tell(
        host.world,
        ch,
        &format!(
            "You gently fill {} from {}.",
            host.name(to),
            host.name(from)
        ),
    );
    tell_room(
        host.world,
        ch,
        &format!(
            "{who} gently fills {} from {}.",
            host.name(to),
            host.name(from)
        ),
        &[],
    );
    if empty(to_values) {
        add_liquid_name(host.world, to_entity, liquid_index(from_values));
    }
    set_effective_value(host.world, to_entity, 2, from_values[2]);
    let room = to_values[0].saturating_sub(to_values[1]);
    let (amount, from_left) = if limited(from_values) {
        let amount = from_values[1].min(room).max(0);
        (amount, Some(from_values[1].saturating_sub(amount)))
    } else {
        (room.max(0), None)
    };
    set_effective_value(
        host.world,
        to_entity,
        1,
        to_values[1].saturating_add(amount),
    );
    if let Some(left) = from_left {
        set_effective_value(host.world, from_entity, 1, left);
        change_weight(
            host.world,
            from_entity,
            -amount.min(effective_weight(host.world, from_entity)),
        );
        if left <= 0 {
            remove_liquid_name(host.world, from_entity, from_values);
            set_effective_value(host.world, from_entity, 2, 0);
            set_effective_value(host.world, from_entity, 3, 0);
        }
    }
    if from_values[3] != 0 || to_values[3] != 0 {
        set_effective_value(host.world, to_entity, 3, 1);
    }
    change_weight(host.world, to_entity, amount);
}

/// The held object or the carried object matching `arg`, as `do_use` finds
/// the magic item.
fn magic_item(host: &mut EcsHost<'_>, ch: Entity, arg: &str, carried: bool) -> Option<Uid> {
    let held = host
        .world
        .get::<TbaEquipment>(ch)
        .and_then(|equipment| equipment.worn(WearSlot::Hold))
        .and_then(|entity| host.uid(entity))
        .filter(|uid| is_name(arg, &host.keywords(*uid)));
    if let Some(held) = held {
        return Some(held);
    }
    if !carried {
        return None;
    }
    let list = carrying(host, ch);
    find_obj(host, &list, arg)
}

/// The target of `mag_objectmagic`'s `generic_find(...)`: a character in the
/// room first, then a carried, room or worn object.
fn magic_target(host: &EcsHost<'_>, ch: Entity, arg: &str) -> (Option<Uid>, Option<Uid>) {
    if arg.is_empty() {
        return (None, None);
    }
    let ch_uid = host.uid(ch);
    if let Some(ch_uid) = ch_uid {
        if let Some(target) = super::common::find_char_in_room(host, ch, arg)
            && let Some(uid) = host.uid(target)
        {
            return (Some(uid), None);
        }
        let carried = host.carrying(ch_uid);
        if let Some(obj) = find_obj(host, &carried, arg) {
            return (None, Some(obj));
        }
        if let Some(room) = host.in_room(ch_uid) {
            let contents = host.room_contents(room);
            if let Some(obj) = find_obj(host, &contents, arg) {
                return (None, Some(obj));
            }
        }
        for pos in 0..NUM_WEARS {
            if let Some(obj) = host.equipment(ch_uid, pos)
                && is_name(arg, &host.keywords(obj))
            {
                return (None, Some(obj));
            }
        }
    }
    (None, None)
}

/// Whether a spell number is an area or mass spell (`HAS_SPELL_ROUTINE`).
fn area_or_mass(host: &EcsHost<'_>, spell: i32) -> bool {
    host.magic_spell_routines(spell) & (MAG_AREAS | MAG_MASSES) != 0
}

/// Announce a magic item's action to the room using the object's
/// `action_description` when it has one, else `fallback`.
fn act_magic_item(
    host: &mut EcsHost<'_>,
    ch_uid: Uid,
    item_uid: Uid,
    action: Option<&str>,
    fallback: &str,
    victim: Option<Uid>,
    victim_is_obj: Option<Uid>,
) {
    let text = action.filter(|text| !text.is_empty()).unwrap_or(fallback);
    let victim_kind = victim
        .map(ActVict::Char)
        .or_else(|| victim_is_obj.map(ActVict::Obj))
        .unwrap_or(ActVict::None);
    act_full(
        host,
        text,
        false,
        Some(ch_uid),
        ActObj::Obj(item_uid),
        victim_kind,
        To::Room,
        Flags::default(),
    );
}

/// `do_use` (`use`) and `recite` (`recite`), the two other subcommands of the
/// C's magic-item handler.
pub fn do_use(host: &mut EcsHost<'_>, ch: Entity, args: &str, recite: bool) {
    let (arg, rest) = super::common::one_argument(args);
    let verb = if recite { "recite" } else { "use" };
    if arg.is_empty() {
        tell(host.world, ch, &format!("What do you want to {verb}?"));
        return;
    }
    let Some(item) = magic_item(host, ch, &arg, recite) else {
        if recite {
            tell(
                host.world,
                ch,
                &format!("You don't seem to have {} {}.", article(&arg), arg),
            );
        } else {
            tell(
                host.world,
                ch,
                &format!("You don't seem to be holding {} {arg}.", article(&arg)),
            );
        }
        return;
    };
    let Some(def) = def_of(host, item) else {
        return;
    };
    if recite && def.kind != TbaItemKind::Scroll {
        tell(host.world, ch, "You can only recite scrolls.");
        return;
    }
    if !recite && !matches!(def.kind, TbaItemKind::Wand | TbaItemKind::Staff) {
        tell(
            host.world,
            ch,
            "You can't seem to figure out how to use it.",
        );
        return;
    }
    let Some(ch_uid) = host.uid(ch) else {
        return;
    };
    mag_objectmagic(host, ch, ch_uid, item, rest, &def);
}

/// `mag_objectmagic(ch, obj, argument)` for scrolls, wands and staves.
fn mag_objectmagic(
    host: &mut EcsHost<'_>,
    ch: Entity,
    ch_uid: Uid,
    item_uid: Uid,
    argument: &str,
    def: &TbaItemDef,
) {
    let Some(item_entity) = entity_of(host, item_uid) else {
        return;
    };
    let values = effective_values(host.world, item_entity).unwrap_or(def.values);
    let name = host.name(item_uid);
    let who = host.name(ch_uid);
    match def.kind {
        TbaItemKind::Scroll => {
            let (target_arg, _) = super::common::one_argument(argument);
            let (victim_char, victim_obj) = if target_arg.is_empty() {
                (Some(ch_uid), None)
            } else {
                magic_target(host, ch, &target_arg)
            };
            if !target_arg.is_empty() && victim_char.is_none() && victim_obj.is_none() {
                tell(
                    host.world,
                    ch,
                    &format!("There is nothing here to affect with {name}."),
                );
                return;
            }
            tell(
                host.world,
                ch,
                &format!("You recite {name} which dissolves."),
            );
            act_magic_item(
                host,
                ch_uid,
                item_uid,
                def.action_description.as_deref(),
                &format!("{who} recites {name}."),
                victim_char,
                victim_obj,
            );
            for slot in 1..=3 {
                let spell = values[slot];
                if spell <= 0 {
                    break;
                }
                host.magic_call_magic(ch_uid, victim_char, victim_obj, spell, values[0]);
            }
            host.unsupported(
                "magic_item_wait_state",
                "the pack keeps no WAIT_STATE for a magic item",
            );
            extract_obj(host, item_uid);
        }
        TbaItemKind::Staff => {
            tell(
                host.world,
                ch,
                &format!("You tap {name} three times on the ground."),
            );
            act_magic_item(
                host,
                ch_uid,
                item_uid,
                def.action_description.as_deref(),
                &format!("{who} taps {name} three times on the ground."),
                None,
                None,
            );
            if values[2] <= 0 {
                tell(host.world, ch, "It seems powerless.");
                tell_room(host.world, ch, "Nothing seems to happen.", &[]);
                return;
            }
            set_effective_value(host.world, item_entity, 2, values[2] - 1);
            let level = if values[0] != 0 {
                values[0]
            } else {
                DEFAULT_STAFF_LVL
            };
            let spell = values[3];
            let room_people = host
                .in_room(ch_uid)
                .map(|room| host.room_people(room))
                .unwrap_or_default();
            if area_or_mass(host, spell) {
                for _ in 0..room_people.len() {
                    host.magic_call_magic(ch_uid, None, None, spell, level);
                }
            } else {
                for other in room_people {
                    if other != ch_uid {
                        host.magic_call_magic(ch_uid, Some(other), None, spell, level);
                    }
                }
            }
            host.unsupported(
                "magic_item_wait_state",
                "the pack keeps no WAIT_STATE for a magic item",
            );
        }
        TbaItemKind::Wand => {
            let (target_arg, _) = super::common::one_argument(argument);
            let (victim_char, victim_obj) = magic_target(host, ch, &target_arg);
            if victim_char.is_none() && victim_obj.is_none() {
                if area_or_mass(host, values[3]) {
                    tell(host.world, ch, &format!("You point {name} outward."));
                    act_magic_item(
                        host,
                        ch_uid,
                        item_uid,
                        def.action_description.as_deref(),
                        &format!("{who} points {name} outward."),
                        None,
                        None,
                    );
                } else {
                    tell(
                        host.world,
                        ch,
                        &format!("At what should {name} be pointed?"),
                    );
                    return;
                }
            } else if let Some(victim) = victim_char {
                if victim == ch_uid {
                    tell(host.world, ch, &format!("You point {name} at yourself."));
                    act_magic_item(
                        host,
                        ch_uid,
                        item_uid,
                        def.action_description.as_deref(),
                        &format!("{who} points {name} at themselves."),
                        Some(victim),
                        None,
                    );
                } else {
                    let victim_name = host.name(victim);
                    tell(
                        host.world,
                        ch,
                        &format!("You point {name} at {victim_name}."),
                    );
                    act_magic_item(
                        host,
                        ch_uid,
                        item_uid,
                        def.action_description.as_deref(),
                        &format!("{who} points {name} at {victim_name}."),
                        Some(victim),
                        None,
                    );
                }
            } else if let Some(obj) = victim_obj {
                let obj_name = host.name(obj);
                tell(host.world, ch, &format!("You point {name} at {obj_name}."));
                act_magic_item(
                    host,
                    ch_uid,
                    item_uid,
                    def.action_description.as_deref(),
                    &format!("{who} points {name} at {obj_name}."),
                    None,
                    Some(obj),
                );
            }
            if values[2] <= 0 {
                tell(host.world, ch, "It seems powerless.");
                tell_room(host.world, ch, "Nothing seems to happen.", &[]);
                return;
            }
            set_effective_value(host.world, item_entity, 2, values[2] - 1);
            let level = if values[0] != 0 {
                values[0]
            } else {
                DEFAULT_WAND_LVL
            };
            host.magic_call_magic(ch_uid, victim_char, victim_obj, values[3], level);
            host.unsupported(
                "magic_item_wait_state",
                "the pack keeps no WAIT_STATE for a magic item",
            );
        }
        _ => {}
    }
}

/// `do_use` with `quaff`, and the potion case of `mag_objectmagic`.
pub fn do_quaff(host: &mut EcsHost<'_>, ch: Entity, args: &str) {
    let arg = args.split_whitespace().next().unwrap_or("").to_lowercase();
    if arg.is_empty() {
        tell(host.world, ch, "What do you want to quaff?");
        return;
    }
    // The held object comes first; otherwise the carried ones.
    let Some(potion) = magic_item(host, ch, &arg, true) else {
        tell(
            host.world,
            ch,
            &format!(
                "You don't seem to have {} {}.",
                article(bare(&arg)),
                bare(&arg)
            ),
        );
        return;
    };
    if def_of(host, potion).map(|def| def.kind) != Some(TbaItemKind::Potion) {
        tell(host.world, ch, "You can only quaff potions.");
        return;
    }
    let Some(ch_uid) = host.uid(ch) else {
        return;
    };
    if consume_otrigger(host, potion, ch_uid, OCMD_QUAFF) == 0 {
        return;
    }
    let Some(potion_entity) = entity_of(host, potion) else {
        return;
    };
    let name = host.name(potion);
    let who = host.name(ch_uid);
    tell(host.world, ch, &format!("You quaff {name}."));
    tell_room(host.world, ch, &format!("{who} quaffs {name}."), &[]);
    // `mag_objectmagic`: up to three spells at the potion's level, stopping at
    // the first slot with no spell. The host's `call_magic` stands for the C's
    // `CAST_POTION` call; a spell that fails does not stop the ones after it,
    // because the seam does not report whether it took effect.
    let values = effective_values(host.world, potion_entity).unwrap_or([0; 4]);
    for (spell, level) in potion_spells(values) {
        host.magic_call_magic(ch_uid, Some(ch_uid), None, spell, level);
    }
    host.unsupported(
        "quaff_wait_state",
        "the pack keeps no WAIT_STATE for the quaffer or action_description for the potion",
    );
    extract_obj(host, potion);
}

/// The spells a potion casts at its drinker, with the level: `values[0]` is
/// the level and up to three spell numbers follow, the list ending at the first
/// slot with no spell (`mag_objectmagic`).
pub fn potion_spells(values: [i32; 4]) -> Vec<(i32, i32)> {
    values
        .iter()
        .skip(1)
        .take(3)
        .copied()
        .take_while(|spell| *spell > 0)
        .map(|spell| (spell, values[0]))
        .collect()
}
