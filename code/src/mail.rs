//! The mailbox plumbing the stdlib does not install itself.
//!
//! `mib_stdlib::mail` (D-06) owns the durable mailbox and the whole `mail`
//! command surface — `mail`, `mail read <n>`, `mail delete <n>`,
//! `mail send <to> <subject> <body>` and `mail compose <to> <subject>` — with
//! the offline `PlayerBundles` fallback. This module keeps only the two pieces
//! that are the pack's:
//!
//! - [`ensure_mailboxes`] gives every live player a [`Mailbox`] component, so
//!   the stdlib router can read and mutate it;
//! - [`seed_player_mail`] applies the `stdlib.mail` seed messages once, at
//!   character creation.
//!
//! Circle's postmaster-presence gate and the 150-coin stamp are deliberately
//! not reproduced: mail is the stdlib surface, available anywhere. The world's
//! postmaster NPCs remain flavour. This is recorded in `docs/runbook.md` §8.

use std::time::{SystemTime, UNIX_EPOCH};

use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;
use mib_stdlib::prelude::{
    CharacterCreated, DirtySet, MailConfig, MailDef, Mailbox, PendingBundleRestore, Player,
    PlayerBundles, seed_mail,
};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

/// Give every player a mailbox so the online stdlib path can deliver to it.
pub fn ensure_mailboxes(world: &mut World) {
    let players: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, (With<Player>, Without<Mailbox>)>();
        query.iter(world).collect()
    };
    for player in players {
        world.entity_mut(player).insert(Mailbox::default());
    }
}

/// `CharacterCreated`: apply the `stdlib.mail` seed messages once.
pub fn seed_player_mail(world: &mut World, mut cursor: Local<MessageCursor<CharacterCreated>>) {
    use bevy::ecs::system::SystemState;

    type MailQuery<'w, 's> = Query<
        'w,
        's,
        (
            Entity,
            &'static Player,
            &'static mut Mailbox,
            Option<&'static PendingBundleRestore>,
        ),
    >;
    type Params<'w, 's> = (
        MailQuery<'w, 's>,
        ResMut<'w, PlayerBundles>,
        ResMut<'w, DirtySet>,
        Option<Res<'w, MailConfig>>,
    );

    let created: Vec<Entity> = {
        let Some(messages) = world.get_resource::<Messages<CharacterCreated>>() else {
            return;
        };
        cursor.read(messages).map(|event| event.session).collect()
    };
    if created.is_empty() {
        return;
    }
    world.init_resource::<PlayerBundles>();
    world.init_resource::<DirtySet>();
    let mut state: SystemState<Params<'_, '_>> = SystemState::new(world);
    for session in created {
        let Some(name) = world
            .get::<Player>(session)
            .map(|player| player.name.clone())
        else {
            continue;
        };
        let Ok((mut online, mut bundles, mut dirty, config)) = state.get_mut(world) else {
            return;
        };
        let config = config
            .as_deref()
            .map(|config| config.0.clone())
            .unwrap_or_else(MailDef::default);
        if let Err(error) = seed_mail(
            &config,
            &mut online,
            &mut bundles,
            &mut dirty,
            &name,
            now_secs(),
        ) {
            tracing::warn!(%name, %error, "could not seed the character's mailbox");
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn every_player_without_a_mailbox_gets_one() {
        let mut world = World::new();
        let player = world
            .spawn(Player {
                account_id: 1,
                name: "Alice".to_owned(),
            })
            .id();
        ensure_mailboxes(&mut world);
        assert!(world.get::<Mailbox>(player).is_some());
        // Idempotent: an existing mailbox (and its messages) is left alone.
        let existing = world
            .spawn((
                Player {
                    account_id: 2,
                    name: "Bob".to_owned(),
                },
                Mailbox {
                    messages: Vec::new(),
                    next_id: 7,
                },
            ))
            .id();
        ensure_mailboxes(&mut world);
        assert_eq!(world.get::<Mailbox>(existing).map(|m| m.next_id), Some(7));
    }
}
