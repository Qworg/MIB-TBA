//! What a fight says and leaves behind: Circle's `dam_message`, the hurt and
//! death lines of `damage`, `death_cry` and `make_corpse`
//! (`tbamud/src/fight.c`).
//!
//! A creature's unarmed attack always "hits": the converter does not carry
//! `BareHandAttack`. Its gold is paid straight to the killer
//! ([`super::rewards`]) rather than put in the corpse.

use mib_core::prelude::*;
use mib_stdlib::death::spawn_corpse;
use mib_stdlib::prelude::{Exits, Inventory, Location, Npc, NpcKey, Occupants, Player};

use super::model::{TbaCombatant, WieldedWeapon};
use crate::content::TbaItemKind;
use crate::dg::host::EcsHost;
use crate::dg::mobcmd::act::{ActObj, ActVict, Flags, To, act, act_full, act_vict};
use crate::dg::out::send_to_char;
use crate::module::TbaContent;

/// `attack_hit_text[]`, by a weapon's `value[3]`.
const ATTACKS: [(&str, &str); 15] = [
    ("hit", "hits"),
    ("sting", "stings"),
    ("whip", "whips"),
    ("slash", "slashes"),
    ("bite", "bites"),
    ("bludgeon", "bludgeons"),
    ("crush", "crushes"),
    ("pound", "pounds"),
    ("claw", "claws"),
    ("maul", "mauls"),
    ("thrash", "thrashes"),
    ("pierce", "pierces"),
    ("blast", "blasts"),
    ("punch", "punches"),
    ("stab", "stabs"),
];

/// `dam_weapons[]`: to the room, to the attacker, to the victim. `$e` is always
/// "they" here, so the verb after it is the plural one.
const BLOWS: [[&str; 3]; 9] = [
    [
        "$n tries to #w $N, but misses.",
        "You try to #w $N, but miss.",
        "$n tries to #w you, but misses.",
    ],
    [
        "$n tickles $N as $e #w $M.",
        "You tickle $N as you #w $M.",
        "$n tickles you as $e #w you.",
    ],
    ["$n barely #W $N.", "You barely #w $N.", "$n barely #W you."],
    ["$n #W $N.", "You #w $N.", "$n #W you."],
    ["$n #W $N hard.", "You #w $N hard.", "$n #W you hard."],
    [
        "$n #W $N very hard.",
        "You #w $N very hard.",
        "$n #W you very hard.",
    ],
    [
        "$n #W $N extremely hard.",
        "You #w $N extremely hard.",
        "$n #W you extremely hard.",
    ],
    [
        "$n massacres $N to small fragments with $s #w.",
        "You massacre $N to small fragments with your #w.",
        "$n massacres you to small fragments with $s #w.",
    ],
    [
        "$n OBLITERATES $N with $s deadly #w!!",
        "You OBLITERATE $N with your deadly #w!!",
        "$n OBLITERATES you with $s deadly #w!!",
    ],
];

/// `dam_message`'s row for a blow of `dam`.
fn severity(dam: i32) -> usize {
    match dam {
        ..=0 => 0,
        1..=2 => 1,
        3..=4 => 2,
        5..=6 => 3,
        7..=10 => 4,
        11..=14 => 5,
        15..=19 => 6,
        20..=23 => 7,
        _ => 8,
    }
}

/// How the attacker strikes: the wielded weapon's attack type, else `hit`.
fn attack(world: &World, attacker: Entity) -> (&'static str, &'static str) {
    world
        .get::<WieldedWeapon>(attacker)
        .and_then(|weapon| world.get_resource::<TbaContent>()?.items.get(&weapon.0))
        .filter(|def| def.kind == TbaItemKind::Weapon)
        .and_then(|def| ATTACKS.get(usize::try_from(def.values[3]).ok()?))
        .copied()
        .unwrap_or(ATTACKS[0])
}

/// Tell the room about one melee blow, a miss included, and the victim how much
/// it hurt. The damage has already been taken.
pub fn blow_landed(host: &mut EcsHost<'_>, attacker: Entity, victim: Entity, dam: i32) {
    let (one, many) = attack(host.world, attacker);
    let (Some(ch), Some(vict)) = (host.uid(attacker), host.uid(victim)) else {
        return;
    };
    let [room, own, theirs] =
        BLOWS[severity(dam)].map(|line| line.replace("#w", one).replace("#W", many));
    act_vict(host, &room, false, ch, vict, To::NotVict);
    act_vict(host, &own, false, ch, vict, To::Char);
    // `TO_SLEEP`: the blow that kills is felt too.
    act_full(
        host,
        &theirs,
        false,
        Some(ch),
        ActObj::None,
        ActVict::Char(vict),
        To::Vict,
        Flags {
            sleep: true,
            ..Flags::default()
        },
    );
    if host.world.get::<Player>(victim).is_none() {
        return;
    }
    let Some((hp, max)) = host
        .world
        .get::<TbaCombatant>(victim)
        .filter(|body| body.is_alive())
        .map(|body| (body.hp, body.max_hp))
    else {
        return;
    };
    if dam > max / 4 {
        send_to_char(host.world, victim, "That really did HURT!\r\n");
    }
    if dam > 0 && hp < max / 4 {
        send_to_char(
            host.world,
            victim,
            "You wish that your wounds would stop BLEEDING so much!\r\n",
        );
    }
}

/// The lines of a death: `$n is dead!` and, unless a `death` script silenced it,
/// the death cry here and in the rooms next door.
pub fn died(host: &mut EcsHost<'_>, victim: Entity, cry: bool) {
    let Some(uid) = host.uid(victim) else { return };
    act(host, "$n is dead!  R.I.P.", false, uid, To::Room);
    if host.world.get::<Player>(victim).is_some() {
        send_to_char(host.world, victim, "You are dead!  Sorry...\r\n");
    }
    if !cry {
        return;
    }
    act(
        host,
        "Your blood freezes as you hear $n's death cry.",
        false,
        uid,
        To::Room,
    );
    let world = &mut *host.world;
    let neighbours: Vec<Entity> = world
        .get::<Location>(victim)
        .and_then(|location| world.get::<Exits>(location.room))
        .map(|exits| exits.map.values().copied().collect())
        .unwrap_or_default();
    let listeners: Vec<Entity> = neighbours
        .iter()
        .filter_map(|room| world.get::<Occupants>(*room))
        .flat_map(|occupants| occupants.entities().iter().copied())
        .filter(|occupant| world.get::<Player>(*occupant).is_some())
        .collect();
    for listener in listeners {
        send_to_char(
            world,
            listener,
            "Your blood freezes as you hear someone's death cry.\r\n",
        );
    }
}

/// `make_corpse` for an NPC about to be removed: a corpse in its room holding
/// all it carried and wore. A player's corpse is the engine's.
pub fn leave_corpse(world: &mut World, victim: Entity) {
    let Some(name) = world.get::<Npc>(victim).map(|npc| npc.name.clone()) else {
        return;
    };
    let Some(room) = world.get::<Location>(victim).map(|location| location.room) else {
        return;
    };
    let level = world
        .get::<NpcKey>(victim)
        .and_then(|key| world.get_resource::<TbaContent>()?.npc_stats.get(&key.0))
        .map_or(1, |stats| stats.level);
    let items = world
        .get::<Inventory>(victim)
        .map(|inventory| inventory.entities().to_vec())
        .unwrap_or_default();
    spawn_corpse(world, room, &name, level, "", items);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blow_reads_by_its_damage() {
        let rows: Vec<usize> = [0, 1, 3, 5, 10, 11, 19, 20, 24].map(severity).to_vec();
        assert_eq!(rows, [0, 1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
