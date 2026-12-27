//! The bank/ATM object procedures (`SPECIAL(bank)`, `tbamud/src/spec_procs.c`).
//!
//! `Wallet` is the carried purse and `BankAccount` is the deposit ledger, both
//! the stdlib's (D-02) persisted player components. Circle keeps **one**
//! `GET_BANK_GOLD` per player, so every Circle bank item shares one
//! [`BankId`]; the bank/ATM is an item in the room or inventory whose vnum is
//! in [`BANK_ITEMS`] (`spec_assign.c:140-148`).
//!
//! The item gate is the pack's: `stdlib.banks` binds a counter to a room, while
//! Circle's ATM/cashcard is an item a player can carry. Keeping the handler here
//! is the pack-side answer for that Circle-only shape; the ledger and the
//! arithmetic are stdlib.

use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;
use mib_core::prelude::{CommandReceived, HandledCommands, PlayerInput};
use mib_stdlib::prelude::{BankAccount, BankId, CarriedBy, Item, Location, Player, Wallet};

use crate::dg::intake::commands::{claim_id, is_claimed};
use crate::dg::out::{is_playing, send_to_char};

/// The object vnums Circle assigns `bank` to (`spec_assign.c:140-148`):
/// bank, ATM, cashcard and their copies.
pub const BANK_ITEMS: [&str; 9] = [
    "tba_item_115",
    "tba_item_334",
    "tba_item_336",
    "tba_item_3034",
    "tba_item_3036",
    "tba_item_3907",
    "tba_item_10640",
    "tba_item_10751",
    "tba_item_25758",
];

/// The one Circle bank account (Circle keeps a single `GET_BANK_GOLD`).
const TBA_BANK: &str = "tba_bank";

fn bank_id() -> BankId {
    BankId::from(TBA_BANK)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BankCommand {
    Balance,
    Deposit(u32),
    Withdraw(u32),
}

/// C `atoi` on the amount, so `deposit 12coins` reads `12` like the C.
fn atoi(text: &str) -> u32 {
    let text = text.trim_start();
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or(0)
}

fn parse_bank_line(line: &str) -> Option<BankCommand> {
    let line = line.trim();
    let (verb, rest) = match line.find(char::is_whitespace) {
        Some(index) => (&line[..index], line[index + 1..].trim()),
        None => (line, ""),
    };
    if verb.eq_ignore_ascii_case("balance") {
        Some(BankCommand::Balance)
    } else if verb.eq_ignore_ascii_case("deposit") {
        Some(BankCommand::Deposit(atoi(rest)))
    } else if verb.eq_ignore_ascii_case("withdraw") {
        Some(BankCommand::Withdraw(atoi(rest)))
    } else {
        None
    }
}

fn bank_here(world: &mut World, player: Entity) -> bool {
    let Some(room) = world.get::<Location>(player).map(|location| location.room) else {
        return false;
    };
    let mut query = world.query::<(&Item, Option<&Location>, Option<&CarriedBy>)>();
    query.iter(world).any(|(item, location, carried)| {
        BANK_ITEMS.contains(&item.def_id.as_ref())
            && (location.is_some_and(|location| location.room == room)
                || carried.is_some_and(|carried| carried.0 == player))
    })
}

/// `Update`, after the router: `balance`, `deposit`, `withdraw` at a bank.
pub fn handle_bank_commands(world: &mut World, mut cursor: Local<MessageCursor<CommandReceived>>) {
    let messages: Vec<CommandReceived> = {
        let Some(messages) = world.get_resource::<Messages<CommandReceived>>() else {
            return;
        };
        cursor.read(messages).cloned().collect()
    };
    for msg in messages {
        if !is_playing(world, msg.session)
            || is_claimed(world.get_resource::<HandledCommands>(), msg.id)
        {
            continue;
        }
        let Some(line) = (match &msg.input {
            PlayerInput::RawLine(line) => Some(line.as_str()),
            _ => None,
        }) else {
            continue;
        };
        let Some(command) = parse_bank_line(line) else {
            continue;
        };
        if !bank_here(world, msg.session) {
            // `do_not_here`.
            send_to_char(
                world,
                msg.session,
                "Sorry, but you cannot do that here!\r\n",
            );
            claim_id(world, msg.id, msg.session);
            continue;
        }
        if world.get::<BankAccount>(msg.session).is_none() {
            world.entity_mut(msg.session).insert(BankAccount::default());
        }
        match command {
            BankCommand::Balance => {
                let bank = world
                    .get::<BankAccount>(msg.session)
                    .map_or(0, |account| account.balance_at(&bank_id()));
                let text = if bank > 0 {
                    format!("Your current balance is {bank} coins.\r\n")
                } else {
                    "You currently have no money deposited.\r\n".to_owned()
                };
                send_to_char(world, msg.session, &text);
            }
            BankCommand::Deposit(amount) => {
                if amount == 0 {
                    send_to_char(world, msg.session, "How much do you want to deposit?\r\n");
                } else if world.get::<Wallet>(msg.session).map_or(0, |gold| gold.gold)
                    < u64::from(amount)
                {
                    send_to_char(world, msg.session, "You don't have that many coins!\r\n");
                } else {
                    let bank = world
                        .get::<BankAccount>(msg.session)
                        .map_or(0, |account| account.balance_at(&bank_id()));
                    let Some(new_balance) = bank.checked_add(u64::from(amount)) else {
                        send_to_char(world, msg.session, "The bank cannot hold that much.\r\n");
                        continue;
                    };
                    if let Some(mut gold) = world.get_mut::<Wallet>(msg.session) {
                        gold.gold -= u64::from(amount);
                    }
                    if let Some(mut account) = world.get_mut::<BankAccount>(msg.session) {
                        account.balances.insert(bank_id(), new_balance);
                    }
                    send_to_char(
                        world,
                        msg.session,
                        &format!("You deposit {amount} coins.\r\n"),
                    );
                }
            }
            BankCommand::Withdraw(amount) => {
                if amount == 0 {
                    send_to_char(world, msg.session, "How much do you want to withdraw?\r\n");
                } else if world
                    .get::<BankAccount>(msg.session)
                    .map_or(0, |account| account.balance_at(&bank_id()))
                    < u64::from(amount)
                {
                    send_to_char(
                        world,
                        msg.session,
                        "You don't have that many coins deposited!\r\n",
                    );
                } else {
                    if let Some(mut account) = world.get_mut::<BankAccount>(msg.session) {
                        let _ = account.try_take(&bank_id(), u64::from(amount));
                    }
                    if world.get::<Wallet>(msg.session).is_none() {
                        world.entity_mut(msg.session).insert(Wallet::new(0));
                    }
                    if let Some(mut gold) = world.get_mut::<Wallet>(msg.session) {
                        gold.gold = gold.gold.saturating_add(u64::from(amount));
                    }
                    send_to_char(
                        world,
                        msg.session,
                        &format!("You withdraw {amount} coins.\r\n"),
                    );
                }
            }
        }
        claim_id(world, msg.id, msg.session);
    }
}

/// `CharacterCreated`: a bank balance starts at zero like Circle's
/// `GET_BANK_GOLD`. The component is persisted, so this is the only seed.
pub fn ensure_bank_account(
    mut created: MessageReader<mib_stdlib::prelude::CharacterCreated>,
    players: Query<Entity, (With<Player>, Without<BankAccount>)>,
    mut commands: Commands,
) {
    for event in created.read() {
        if players.contains(event.session) {
            commands
                .entity(event.session)
                .insert(BankAccount::default());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn bank_parser_uses_atoi_and_circle_verbs() {
        assert_eq!(parse_bank_line("balance"), Some(BankCommand::Balance));
        assert_eq!(
            parse_bank_line("deposit 120"),
            Some(BankCommand::Deposit(120))
        );
        assert_eq!(
            parse_bank_line("withdraw 12coins"),
            Some(BankCommand::Withdraw(12))
        );
        assert_eq!(parse_bank_line("deposit"), Some(BankCommand::Deposit(0)));
        assert_eq!(parse_bank_line("look"), None);
    }
}
