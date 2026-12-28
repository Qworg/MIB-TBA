//! TBA-E09 — death penalties: the XP loss and the gold-on-the-corpse rule.
//!
//! [`apply_death_penalty`] runs in
//! [`BridgeSet::Game`](mib_core::prelude::BridgeSet) **before** the stdlib
//! [`handle_player_death`](mib_stdlib::prelude::handle_player_death), so the
//! standard corpse pass sees the consequences already applied:
//!
//! 1. subtract 25% of the XP earned within the current level, floored at the
//!    level threshold so a character never de-levels;
//! 2. convert the player's [`Wallet`] into a carried `tba_gold` item whose
//!    [`Item::value`] is the amount, then zero the purse. The stdlib sweep then
//!    moves that carried item into the corpse it creates.
//!
//! The system is ordered with `.before(handle_player_death)` rather than by
//! reimplementing the corpse pass: the engine's stdlib owns corpse creation and
//! sanctuary respawn, and this module only owns the genre rules that must be in
//! place before that pass runs.

use bevy::ecs::message::MessageCursor;
use mib_core::prelude::*;
use mib_stdlib::prelude::{
    AwaitingRespawn, CarriedBy, Dead, Item, ItemId, Player, PlayerDefeated, Wallet,
};

use crate::content::{Position, TbaClassDef};
use crate::equipment::{TbaEquipment, store_worn};
use crate::module::TbaContent;

use super::init::default_class;
use super::model::{TbaCombatant, TbaProgress};
use super::progression::xp_threshold;

/// Prototype id of the synthetic gold item (see `content/stdlib.items.yaml`).
pub const GOLD_ITEM_ID: &str = "tba_gold";
/// Display name copied onto the dropped pile.
pub const GOLD_ITEM_NAME: &str = "a pile of gold coins";
/// Description copied onto the dropped pile.
pub const GOLD_ITEM_DESCRIPTION: &str =
    "A glittering pile of gold coins, stamped with the seal of the realm.";
/// Death costs a quarter of the XP earned since the current level began.
const XP_PENALTY_DIVISOR: u64 = 4;

/// `BridgeSet::Game`, after every pack handler that can kill and before the
/// death penalty: give each defeated player the engine's [`AwaitingRespawn`],
/// without which `handle_player_death` ignores the defeat.
///
/// A player lying dead whom nobody reported (a save from before the marker
/// existed) is reported here, so no one stays dead for good.
pub fn mark_defeated(world: &mut World, mut cursor: Local<MessageCursor<PlayerDefeated>>) {
    let reported: Vec<Entity> = match world.get_resource::<Messages<PlayerDefeated>>() {
        Some(messages) => cursor.read(messages).map(|event| event.player).collect(),
        None => return,
    };
    let lying: Vec<Entity> = world
        .query_filtered::<(Entity, &TbaCombatant), (
            With<Player>,
            Without<Dead>,
            Without<AwaitingRespawn>,
        )>()
        .iter(world)
        .filter(|(_, body)| !body.is_alive())
        .map(|(player, _)| player)
        .collect();
    for player in &lying {
        if !reported.contains(player) {
            world.write_message(PlayerDefeated { player: *player });
        }
    }
    for player in reported.into_iter().chain(lying) {
        if world.get::<Dead>(player).is_none()
            && let Ok(mut entity) = world.get_entity_mut(player)
        {
            entity.insert(AwaitingRespawn);
        }
    }
    // Our own reports are not news next frame.
    if let Some(messages) = world.get_resource::<Messages<PlayerDefeated>>() {
        cursor.clear(messages);
    }
}

/// `BridgeSet::Game`, after `handle_player_death`: end every affect on the dead,
/// take off what went into the corpse, and once the engine has returned a player to life (its [`Dead`] is
/// gone), put the body on its feet with full hit points.
pub fn restore_the_risen(world: &mut World) {
    let waiting: Vec<(Entity, bool)> = world
        .query_filtered::<(Entity, Has<Dead>), Or<(With<AwaitingRespawn>, With<Dead>)>>()
        .iter(world)
        .collect();
    for (player, dead) in waiting {
        crate::affects::strip_affects(world, player);
        if let Some(worn) = world.get::<TbaEquipment>(player) {
            let mut kept = worn.slots.clone();
            kept.retain(|_, item| {
                world
                    .get::<CarriedBy>(*item)
                    .is_some_and(|holder| holder.0 == player)
            });
            if kept.len() != worn.slots.len() {
                store_worn(world, player, kept);
            }
        }
        if dead {
            // Also for a player who logged in dead: the marker is what tells a
            // return to life from a body nobody has reported.
            world.entity_mut(player).insert(AwaitingRespawn);
            continue;
        }
        world.entity_mut(player).remove::<AwaitingRespawn>();
        if let Some(mut body) = world.get_mut::<TbaCombatant>(player) {
            body.hp = body.max_hp;
            body.position = Position::Standing;
            body.target = None;
        }
    }
}

/// Apply Circle's death penalty to every defeated player this frame.
///
/// A player without a [`TbaProgress`]/[`Wallet`] pair is skipped, and an
/// unknown class falls back to [`default_class`] (the real Warrior table) so a
/// content gap cannot swallow the penalty.
pub fn apply_death_penalty(
    mut defeated: MessageReader<PlayerDefeated>,
    content: Option<Res<TbaContent>>,
    mut players: Query<(&mut TbaProgress, &mut Wallet)>,
    mut commands: Commands,
    mut output: MessageWriter<OutputEvent>,
) {
    // Built once: the fallback for every class key the content does not know.
    let fallback = default_class();
    for event in defeated.read() {
        let Ok((mut progress, mut gold)) = players.get_mut(event.player) else {
            continue;
        };
        let class = content
            .as_deref()
            .and_then(|content| content.classes.get(&progress.class))
            .unwrap_or(&fallback);

        let lost = apply_xp_penalty(class, &mut progress);
        if lost > 0 {
            output.write(OutputEvent {
                session: event.player,
                payload: OutboundPayload::text(
                    TextChannel::System,
                    format!("You have lost {lost} experience points."),
                ),
            });
        }

        let amount = gold.gold;
        if amount > 0 {
            // Zero the purse first, then spawn the pile carried by the player.
            // `handle_player_death`, which runs after this system, sweeps every
            // carried item into the corpse it creates.
            gold.gold = 0;
            commands.spawn((
                Item {
                    def_id: ItemId::from(GOLD_ITEM_ID),
                    name: GOLD_ITEM_NAME.to_owned(),
                    description: GOLD_ITEM_DESCRIPTION.to_owned(),
                    value: Some(u32::try_from(amount).unwrap_or(u32::MAX)),
                    tags: Vec::new(),
                    quantity: 1,
                },
                CarriedBy(event.player),
            ));
            output.write(OutputEvent {
                session: event.player,
                payload: OutboundPayload::text(
                    TextChannel::System,
                    format!("You have dropped {amount} gold coins."),
                ),
            });
        }
    }
}

/// `BridgeSet::Game`: fold every `tba_gold` pile a player carries into
/// [`Wallet`] and despawn the pile.
///
/// A gold pile is a real item (the death penalty spawns one, and content can
/// hand one out); picking it up with `get` puts it in the player's inventory.
/// This system turns that carried pile back into purse gold. It runs after the
/// stdlib `route_commands` (so a `get` issued this frame is visible) and after
/// `handle_player_death` (so the death penalty's own carried pile has already
/// been swept into the corpse — crediting it back would undo the penalty).
///
/// Only a pile directly `CarriedBy` a player is credited. A pile nested inside
/// a container the player carries is deliberately deferred: the player must
/// `get gold from <container>` first, which makes it directly carried. That is
/// the same surface the stdlib `get` command exposes and avoids a recursive
/// container walk on every frame. An NPC-carried pile is left untouched.
pub fn credit_gold_pickups(
    items: Query<(Entity, &Item, &CarriedBy)>,
    mut players: Query<&mut Wallet, With<Player>>,
    mut commands: Commands,
) {
    for (entity, item, carried) in &items {
        if item.def_id != ItemId::from(GOLD_ITEM_ID) {
            continue;
        }
        let Ok(mut gold) = players.get_mut(carried.0) else {
            // An NPC (or a container) holds it — no purse to credit.
            continue;
        };
        gold.gold = gold.gold.saturating_add(u64::from(item.value.unwrap_or(0)));
        commands.entity(entity).despawn();
    }
}

/// Subtract 25% of the XP earned within the current level, returning how much
/// was lost.
///
/// The result is floored at the current level's threshold, so the character
/// never de-levels. A character already below its threshold (a corrupt save,
/// say) is left untouched rather than being raised to it.
fn apply_xp_penalty(class: &TbaClassDef, progress: &mut TbaProgress) -> u64 {
    let threshold = xp_threshold(class, progress.level);
    let earned = progress.xp.saturating_sub(threshold);
    let penalty = earned / XP_PENALTY_DIVISOR;
    let floor = threshold.min(progress.xp);
    let new_xp = progress.xp.saturating_sub(penalty).max(floor);
    let lost = progress.xp - new_xp;
    progress.xp = new_xp;
    lost
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use smol_str::SmolStr;

    use super::*;

    fn content() -> TbaContent {
        TbaContent {
            classes: BTreeMap::from([(SmolStr::new("warrior"), default_class())]),
            ..TbaContent::default()
        }
    }

    fn app(content: TbaContent) -> App {
        let mut app = App::new();
        app.insert_resource(content);
        app.add_message::<PlayerDefeated>();
        app.add_message::<OutputEvent>();
        app.add_systems(Update, apply_death_penalty);
        app
    }

    fn run(app: &mut App) {
        app.world_mut().run_schedule(Update);
        app.world_mut().flush();
    }

    fn defeated(app: &mut App, player: Entity) {
        app.world_mut()
            .resource_mut::<Messages<PlayerDefeated>>()
            .write(PlayerDefeated { player });
    }

    fn progress(app: &App, player: Entity) -> TbaProgress {
        app.world()
            .get::<TbaProgress>(player)
            .cloned()
            .expect("progress")
    }

    #[test]
    fn xp_penalty_floors_at_the_level_threshold() {
        let class = default_class();
        // Warrior level 2 begins at 2000 XP.
        assert_eq!(xp_threshold(&class, 2), 2000);

        // 8 XP earned this level costs 2, leaving 2006.
        let mut progress = TbaProgress {
            class: SmolStr::new("warrior"),
            level: 2,
            xp: 2008,
        };
        assert_eq!(apply_xp_penalty(&class, &mut progress), 2);
        assert_eq!(progress.xp, 2006);

        // A character exactly at the threshold keeps every point; the floor
        // guarantees the loss can never cross it.
        let mut at_threshold = TbaProgress {
            class: SmolStr::new("warrior"),
            level: 2,
            xp: 2000,
        };
        assert_eq!(apply_xp_penalty(&class, &mut at_threshold), 0);
        assert_eq!(at_threshold.xp, 2000);

        // Sweeping the first level's worth of XP never de-levels.
        for offset in 0..1000u64 {
            let mut p = TbaProgress {
                class: SmolStr::new("warrior"),
                level: 2,
                xp: 2000 + offset,
            };
            apply_xp_penalty(&class, &mut p);
            assert!(
                p.xp >= 2000,
                "XP {offset} above the threshold must stay at or above it, got {}",
                p.xp
            );
        }
    }

    #[test]
    fn xp_penalty_leaves_a_below_threshold_total_alone() {
        let class = default_class();
        let mut progress = TbaProgress {
            class: SmolStr::new("warrior"),
            level: 2,
            xp: 1200,
        };
        assert_eq!(apply_xp_penalty(&class, &mut progress), 0);
        assert_eq!(progress.xp, 1200, "the floor must not invent XP");
    }

    #[test]
    fn gold_becomes_a_carried_item_with_the_amount() {
        let mut app = app(content());
        let player = app
            .world_mut()
            .spawn((
                TbaProgress {
                    class: SmolStr::new("warrior"),
                    level: 1,
                    xp: 0,
                },
                Wallet::new(37),
            ))
            .id();

        defeated(&mut app, player);
        run(&mut app);

        assert_eq!(
            app.world().get::<Wallet>(player).unwrap().gold,
            0,
            "purse emptied"
        );

        let gold: Vec<(Item, Option<CarriedBy>)> = app
            .world_mut()
            .query::<(Entity, &Item, Option<&CarriedBy>)>()
            .iter(app.world())
            .filter(|(_, item, _)| item.def_id == ItemId::from(GOLD_ITEM_ID))
            .map(|(_, item, carried)| (item.clone(), carried.copied()))
            .collect();
        assert_eq!(gold.len(), 1, "exactly one pile created");
        assert_eq!(gold[0].0.value, Some(37), "value carries the amount");
        assert_eq!(
            gold[0].1.map(|carried| carried.0),
            Some(player),
            "the pile is carried, so the stdlib corpse sweep collects it"
        );
    }

    #[test]
    fn zero_gold_creates_no_item() {
        let mut app = app(content());
        let player = app
            .world_mut()
            .spawn((
                TbaProgress {
                    class: SmolStr::new("warrior"),
                    level: 1,
                    xp: 0,
                },
                Wallet::new(0),
            ))
            .id();

        defeated(&mut app, player);
        run(&mut app);

        let count = app
            .world_mut()
            .query::<&Item>()
            .iter(app.world())
            .filter(|item| item.def_id == ItemId::from(GOLD_ITEM_ID))
            .count();
        assert_eq!(count, 0, "an empty purse drops nothing");
        assert_eq!(progress(&app, player).xp, 0);
    }

    /// A bare app with just the gold-pickup pass.
    fn credit_app() -> App {
        let mut app = App::new();
        app.add_systems(Update, credit_gold_pickups);
        app
    }

    fn spawn_purse_holder(app: &mut App, name: &str, gold: u32) -> Entity {
        app.world_mut()
            .spawn((
                Player {
                    account_id: 1,
                    name: name.to_owned(),
                },
                Wallet::new(u64::from(gold)),
            ))
            .id()
    }

    fn spawn_pile(app: &mut App, holder: Entity, amount: u32) -> Entity {
        app.world_mut()
            .spawn((
                Item {
                    def_id: ItemId::from(GOLD_ITEM_ID),
                    name: GOLD_ITEM_NAME.to_owned(),
                    description: GOLD_ITEM_DESCRIPTION.to_owned(),
                    value: Some(amount),
                    tags: Vec::new(),
                    quantity: 1,
                },
                CarriedBy(holder),
            ))
            .id()
    }

    #[test]
    fn carried_gold_is_credited_and_the_pile_despawns() {
        let mut app = credit_app();
        let player = spawn_purse_holder(&mut app, "Hero", 5);
        let pile = spawn_pile(&mut app, player, 37);

        app.update();

        assert_eq!(app.world().get::<Wallet>(player).unwrap().gold, 42);
        assert!(
            app.world().get_entity(pile).is_err(),
            "the pile is consumed"
        );
    }

    #[test]
    fn two_piles_credit_together() {
        let mut app = credit_app();
        let player = spawn_purse_holder(&mut app, "Hero", 0);
        spawn_pile(&mut app, player, 10);
        spawn_pile(&mut app, player, 32);

        app.update();

        assert_eq!(app.world().get::<Wallet>(player).unwrap().gold, 42);
        assert_eq!(
            app.world_mut()
                .query::<&Item>()
                .iter(app.world())
                .filter(|item| item.def_id == ItemId::from(GOLD_ITEM_ID))
                .count(),
            0,
            "both piles are consumed"
        );
    }

    #[test]
    fn npc_carried_gold_is_not_credited() {
        let mut app = credit_app();
        let player = spawn_purse_holder(&mut app, "Hero", 0);
        // An NPC is just a non-`Player` holder here.
        let npc = app.world_mut().spawn_empty().id();
        let pile = spawn_pile(&mut app, npc, 99);

        app.update();

        assert_eq!(app.world().get::<Wallet>(player).unwrap().gold, 0);
        assert!(
            app.world().get_entity(pile).is_ok(),
            "an NPC-carried pile is left for the NPC"
        );
    }

    #[test]
    fn non_gold_carried_items_are_untouched() {
        let mut app = credit_app();
        let player = spawn_purse_holder(&mut app, "Hero", 0);
        let sword = app
            .world_mut()
            .spawn((
                Item {
                    def_id: ItemId::from("a_sword"),
                    name: "a sword".to_owned(),
                    description: String::new(),
                    value: Some(50),
                    tags: Vec::new(),
                    quantity: 1,
                },
                CarriedBy(player),
            ))
            .id();

        app.update();

        assert_eq!(app.world().get::<Wallet>(player).unwrap().gold, 0);
        assert!(app.world().get_entity(sword).is_ok());
    }
}
