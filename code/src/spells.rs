//! TBA-E18 — the `cast` command, spell mana, and round-counted buffs.
//!
//! CircleMUD's `cast '<spell>' [target]` has no structured protocol variant:
//! [`Command`](mib_protocol::prelude::Command) stops at `Attack`/`Flee`. So
//! [`handle_cast_command`] parses [`PlayerInput::RawLine`] itself, running in
//! [`BridgeSet::Game`](mib_core::prelude::BridgeSet) after the stdlib router
//! (the pack declares `cast` in `content/stdlib.verbs.yaml` so the router does
//! not reject it as an unknown verb before this system sees it).
//!
//! The spell catalog is [`TbaContent::spells`](crate::module::TbaContent::spells)
//! (Circle's `spell_info[]`, authored in `content/tba.spells.yaml`). The
//! caster's class `granted_skills` gate who may cast what, exactly as tbaMUD's
//! `do_cast` checks `GET_SKILL`. Effects are data-driven from each
//! [`SpellDef`]: a `Damage` roll, a capped `Heal`, an applied `Buff` affect, or
//! a `Detect`/`Utility` message.
//!
//! ## Buffs
//!
//! [`TbaBuffs`] is a list of [`ActiveBuff`]s, each an [`AffectDef`] and a
//! countdown. The countdown's initial value comes from the spell's
//! [`SpellDef::duration`] (Circle's `af[].duration` in `mag_affects`).
//! [`tick_buffs`] runs on the existing [`TbaRound`](crate::combat::TbaRound)
//! schedule (one tick per 3-second combat round) and expires them; the affect
//! recompute in
//! [`recompute_equipment_affects`](crate::equipment::recompute_equipment_affects)
//! includes the live buff affects in the same no-stacking base + worn + buffs
//! rebuild, so a buff is never applied twice and expires cleanly.
//!
//! [`TbaBuffs`] is a [`Component`] and registered with the stdlib
//! [`SaveRegistry`](mib_stdlib::prelude::SaveRegistry) under
//! [`DocKind::Player`](mib_persist::prelude::DocKind::Player), so active buffs
//! and their remaining rounds survive a restart.

use mib_core::prelude::*;
use mib_stdlib::dialogue::write_prompt;
use mib_stdlib::prelude::{
    CarriedBy, ContainedBy, ContainerContents, CorpseOf, FollowerOwner, InParty, Item, ItemDef,
    ItemId, ItemIndex, ItemsSection, LoadedContent, Location, Npc, NpcId, NpcKey, Party, Player,
    PlayerDefeated, Room, SessionState, claim_follower, find_autonomy_def, find_npc_def,
    set_following, spawn_item_carried_by_entity, spawn_npc_with_autonomy,
};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::combat::commands::{
    StealthView, broadcast, deny, entity_name, find_target_in_room, text,
};
use crate::combat::rewards::{NpcDefeated, TbaDamage, alignment_for, npc_reward};
use crate::combat::{
    SaveType, TbaCombatant, TbaHidden, TbaProgress, TbaRng, TbaSaves, default_class,
    mag_savingthrow,
};
use crate::content::{
    AffectDef, ItemExtraFlag, NpcBehaviour, Position, SaveEffect, SpellDef, SpellKind, SpellTarget,
    TbaItemKind,
};
use crate::module::TbaContent;
use crate::skills::{MSG_NO_PK, MSG_PROTECTED, npc_behaviour_contains, room_is_peaceful};
use crate::views::{ActorView, NpcView};

/// Combat rounds a cast buff lasts when the spell carries no source pulse
/// count.
///
/// Circle's `mag_affects` sets an explicit `af[].duration` per spell, authored
/// onto [`SpellDef::duration`]; this is the documented fallback for a spell
/// without one. It is the same value as
/// [`DEFAULT_SPELL_DURATION`](crate::content::DEFAULT_SPELL_DURATION).
pub const DEFAULT_BUFF_ROUNDS: u32 = crate::content::DEFAULT_SPELL_DURATION;

/// One live buff: the affect it contributes and the rounds left before it
/// expires.
#[derive(Debug, Clone, PartialEq, Eq, Component, Serialize, Deserialize)]
pub struct ActiveBuff {
    pub affect: AffectDef,
    pub rounds_left: u32,
    /// The spell that granted this buff, when one did.
    ///
    /// Circle's `MAG_UNAFFECTS` removes a *named* affect (`AFF_BLIND`,
    /// `AFF_POISON`, `AFF_CURSE`). The pack's affects are numeric
    /// (location, modifier) pairs, so without this a cure could not tell
    /// blindness from any other hitroll debuff.
    pub source: Option<SmolStr>,
}

/// Bit of [`ActiveBuff::rounds_left`] that marks a pinned buff: one a script
/// owns (a `dg_affect`, or a permanent stat adjustment). A cast never replaces
/// a pinned buff, and the rounds it counts down are the low bits.
pub const PINNED_BUFF: u32 = 1 << 31;
/// Bit of [`ActiveBuff::rounds_left`] that marks a pinned buff as a permanent
/// stat adjustment (a character's base value moved), not an affect.
pub const ADJUSTMENT_BUFF: u32 = 1 << 30;
/// The rounds of a pinned buff that never runs out.
pub const PINNED_FOREVER: u32 = ADJUSTMENT_BUFF - 1;

impl ActiveBuff {
    /// A pinned buff of `rounds` rounds (clamped to [`PINNED_FOREVER`]);
    /// `adjustment` marks a permanent stat adjustment.
    pub fn pinned(affect: AffectDef, rounds: u32, adjustment: bool) -> Self {
        let flags = PINNED_BUFF | if adjustment { ADJUSTMENT_BUFF } else { 0 };
        Self {
            affect,
            rounds_left: flags | rounds.clamp(1, PINNED_FOREVER),
            source: None,
        }
    }

    /// Whether a script owns this buff.
    pub fn is_pinned(&self) -> bool {
        self.rounds_left & PINNED_BUFF != 0
    }

    /// Whether this is a pinned permanent stat adjustment.
    pub fn is_adjustment(&self) -> bool {
        self.is_pinned() && self.rounds_left & ADJUSTMENT_BUFF != 0
    }

    /// The rounds left, without the pinned flags.
    pub fn rounds(&self) -> u32 {
        if self.is_pinned() {
            self.rounds_left & PINNED_FOREVER
        } else {
            self.rounds_left
        }
    }
}

/// A combatant's active buff list, persisted with the player.
///
/// Each entry's `rounds_left` starts at the casting spell's
/// [`SpellDef::duration`] and is decremented by [`tick_buffs`] once per
/// [`TbaRound`](crate::combat::TbaRound). Registered with the stdlib
/// [`SaveRegistry`](mib_stdlib::prelude::SaveRegistry) under
/// [`DocKind::Player`](mib_persist::prelude::DocKind::Player), so a restart
/// restores both the affects and their remaining rounds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Component, Serialize, Deserialize)]
pub struct TbaBuffs {
    pub buffs: Vec<ActiveBuff>,
}

impl TbaBuffs {
    /// The affects currently contributed by live buffs.
    pub fn affects(&self) -> impl Iterator<Item = &AffectDef> {
        self.buffs.iter().map(|buff| &buff.affect)
    }
}

/// `TbaRound`: age every buff by one round, dropping the expired ones.
///
/// The next frame's affect recompute rebuilds the combatant without the
/// dropped affects, so a buff expires without any second "remove" path.
pub fn tick_buffs(mut buffs: Query<&mut TbaBuffs>) {
    for mut store in &mut buffs {
        store.buffs.retain_mut(|buff| {
            if buff.is_pinned() {
                // A pinned buff that lasts for ever keeps its rounds.
                let rounds = buff.rounds();
                if rounds >= PINNED_FOREVER {
                    return true;
                }
                buff.rounds_left = (buff.rounds_left & !PINNED_FOREVER) | rounds.saturating_sub(1);
                return rounds > 1;
            }
            buff.rounds_left = buff.rounds_left.saturating_sub(1);
            buff.rounds_left > 0
        });
    }
}

// -- line parsing -----------------------------------------------------------

/// A parsed `cast` line, before the spell name is resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CastLine {
    /// The spell phrase (quoted content, or the whole unquoted remainder).
    spell: String,
    /// The target, when it was unambiguous (quoted form) or split off later.
    target: Option<String>,
    /// Whether the spell name was quoted.
    quoted: bool,
}

/// Parse a raw line as `cast ...`, or `None` when it is not a cast command.
///
/// Both `cast 'magic missile' goblin` and `cast magic missile goblin` parse;
/// the unquoted form leaves the spell/target boundary to
/// [`split_unquoted`], which resolves the longest known spell phrase.
fn parse_cast_line(line: &str) -> Option<CastLine> {
    let line = line.trim();
    let (verb, rest) = match line.find(char::is_whitespace) {
        Some(index) => (&line[..index], &line[index + 1..]),
        None => (line, ""),
    };
    if !verb.eq_ignore_ascii_case("cast") {
        return None;
    }
    let rest = rest.trim();
    if rest.is_empty() {
        return Some(CastLine {
            spell: String::new(),
            target: None,
            quoted: false,
        });
    }
    for quote in ['\'', '"'] {
        if let Some(after) = rest.strip_prefix(quote) {
            let close = after.find(quote)?;
            let spell = after[..close].trim().to_owned();
            let target = after[close + quote.len_utf8()..].trim();
            return Some(CastLine {
                spell,
                target: (!target.is_empty()).then(|| target.to_owned()),
                quoted: true,
            });
        }
    }
    Some(CastLine {
        spell: rest.to_owned(),
        target: None,
        quoted: false,
    })
}

/// Fold a spell id or display name to a comparable form: lowercase, `_` to a
/// space, whitespace collapsed. `magic_missile` and `Magic Missile` both
/// become `magic missile`.
fn normalize(input: &str) -> String {
    input
        .to_lowercase()
        .replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolve a spell phrase against the catalog by id or display name.
fn resolve_spell<'a>(content: &'a TbaContent, phrase: &str) -> Option<(&'a SmolStr, &'a SpellDef)> {
    let needle = normalize(phrase);
    if needle.is_empty() {
        return None;
    }
    content
        .spells
        .iter()
        .find(|(id, def)| normalize(id) == needle || normalize(&def.name) == needle)
}

/// Split an unquoted `cast` remainder into the longest known spell phrase plus
/// an optional target (`cast magic missile goblin` -> `magic missile`,
/// `goblin`; `cast fireball` -> `fireball`, no target).
fn split_unquoted<'a>(
    content: &'a TbaContent,
    remainder: &str,
) -> Option<(&'a SmolStr, &'a SpellDef, Option<String>)> {
    let words: Vec<&str> = remainder.split_whitespace().collect();
    for take in (1..=words.len()).rev() {
        let phrase = words[..take].join(" ");
        if let Some((id, def)) = resolve_spell(content, &phrase) {
            let target = words[take..].join(" ");
            return Some((id, def, (!target.is_empty()).then_some(target)));
        }
    }
    None
}

/// The spell a `cast` line names, quoted or not; `None` for any other line.
pub(crate) fn cast_spell_id(content: &TbaContent, line: &str) -> Option<SmolStr> {
    let cast = parse_cast_line(line)?;
    if cast.quoted {
        resolve_spell(content, &cast.spell).map(|(id, _)| id.clone())
    } else {
        split_unquoted(content, &cast.spell).map(|(id, _, _)| id.clone())
    }
}

/// Whether a spell is aimed aggressively: a hostile spell needs an explicit
/// victim and cannot be aimed at the caster.
///
/// Circle decides this from the `violent` column plus `TAR_NOT_SELF`; the
/// engine folds both into the `Damage`/`Debuff` kinds (the spells whose Circle
/// routine only ever lands on someone else).
fn is_hostile(spell: &SpellDef) -> bool {
    matches!(
        spell.kind,
        SpellKind::Damage | SpellKind::Debuff | SpellKind::Sleep
    )
}

/// Whether a `detect` spell is true sight: it reveals concealed occupants
/// (Circle's `AFF_DETECT_INVIS`/`AFF_SENSE_LIFE`) rather than a narrower
/// divination such as `detect magic`/`detect alignment`.
fn grants_true_sight(spell_id: &str) -> bool {
    matches!(spell_id, "detect_invis" | "sense_life")
}

/// Circle's `mag_manacost` (`tbamud/src/spell_parser.c:58-62`):
///
/// ```text
/// MAX(mana_max - mana_change * (GET_LEVEL(ch) - min_level[class]), mana_min)
/// ```
///
/// `min_level` is the caster class's `spell_info[].min_level[]` value from
/// `init_spell_levels()` (`tbamud/src/class.c:1589-1665`); a class absent from
/// [`SpellDef::min_level`] pays the whole `mana_max` (treated as level 1).
///
/// The source only calls this once `do_cast` has confirmed
/// `GET_LEVEL(ch) >= min_level[class]`, so the subtraction never goes negative
/// there. This engine's class gate is a flat `granted_skills` list, so a
/// below-min-level caster is possible; the result is clamped to the
/// `[mana_min, mana_max]` band so such a caster pays `mana_max`, not more.
/// Either way the result is never below `mana_min` (the source's own floor).
pub fn mana_cost(spell: &SpellDef, class: &str, level: u32) -> u32 {
    let min_level = spell.min_level.get(class).copied().unwrap_or(1).max(1);
    let level = i64::from(level.max(1));
    let raw =
        i64::from(spell.mana_max) - i64::from(spell.mana_change) * (level - i64::from(min_level));
    raw.max(i64::from(spell.mana_min))
        .min(i64::from(spell.mana_max)) as u32
}

/// The `(class, level)` a saving throw is rolled against.
///
/// A player uses its [`TbaProgress`]; an NPC uses `warrior`, exactly as
/// `mag_savingthrow`'s `IS_NPC(ch)` branch does (`tbamud/src/magic.c:38-41`),
/// with the level from its `tba.npc_stats` record. An entity with neither falls
/// back to a level-1 warrior.
fn victim_class_level(
    target: Entity,
    content: &TbaContent,
    progress: &Query<&TbaProgress>,
    keys: &Query<&NpcKey>,
) -> (SmolStr, u32) {
    if let Ok(progress) = progress.get(target) {
        return (progress.class.clone(), progress.level.max(1));
    }
    if let Ok(key) = keys.get(target)
        && let Some(stats) = content.npc_stats.get(&key.0)
    {
        return (SmolStr::new("warrior"), stats.level.max(1));
    }
    (SmolStr::new("warrior"), 1)
}

/// The stdlib item prototype for `id`, if any pack defines it.
fn stdlib_item_def(loaded: Option<&LoadedContent>, id: &ItemId) -> Option<ItemDef> {
    let loaded = loaded?;
    for pack in loaded.0.iter().rev() {
        if let Some(section) = pack.section::<ItemsSection>()
            && let Some(def) = section.items.get(id)
        {
            return Some(def.clone());
        }
    }
    None
}

/// `isname_obj` (`spells.c:166-212`): a case-insensitive search word inside a
/// keyword list, matching at the start or after a space (not inside a word).
fn locate_keyword_matches(search: &str, list: &str) -> bool {
    let needle = search.to_lowercase();
    let haystack = list.to_lowercase();
    let Some(position) = haystack.find(&needle) else {
        return false;
    };
    position == 0 || haystack.as_bytes().get(position.wrapping_sub(1)) == Some(&b' ')
}

/// The display name used for a found item's holder.
fn locate_owner(world: &World, entity: Entity) -> String {
    if let Some(player) = world.get::<Player>(entity) {
        return player.name.clone();
    }
    if let Some(npc) = world.get::<Npc>(entity) {
        return npc.name.clone();
    }
    "someone".to_owned()
}

/// The carried items a script's cast resolves an object target against.
///
/// The script path's `SystemState` tuple is already at the engine's 16-element
/// limit, so this one query travels as a bundle.
#[derive(bevy::ecs::system::SystemParam)]
pub struct CarriedItems<'w, 's> {
    pub carried: Query<'w, 's, (Entity, &'static Item, &'static CarriedBy)>,
}

/// A target resolved by the plan, with everything the apply phase needs.
///
/// The plan decides *who* is affected and *what* is true about them; the
/// apply phase then needs no queries to decide anything, only plain values.
/// That is the whole point of the split: an effect is a function of the
/// plan, not of the world it happens to land in.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedTarget {
    /// The victim's entity.
    pub entity: Entity,
    /// The victim's display name, as the room sees it.
    pub name: String,
    /// Whether the victim is a player (the C tells a player "you resist").
    pub is_player: bool,
    /// Whether the victim is an NPC, which is what the kill reward pays.
    pub is_npc: bool,
    /// The victim's class, for the save's base throw.
    pub class: SmolStr,
    /// The victim's level, for the save's base throw.
    pub level: u32,
    /// The victim's `apply_saving_throw[]` modifiers, for the save.
    pub saves: TbaSaves,
    /// The prototype an NPC victim was instantiated from, for the kill reward.
    pub key: Option<NpcId>,
    /// The prototype of an item target, for the object spells.
    pub item_def_id: Option<ItemId>,
}

/// Resolve one target: its name, whether it is a player, and its save profile.
fn resolve_target(
    entity: Entity,
    content: &TbaContent,
    actors: &ActorView<'_, '_>,
    npcs: &NpcView<'_, '_>,
    combatants: &Query<&mut TbaCombatant>,
) -> ResolvedTarget {
    let (class, level) = victim_class_level(entity, content, &actors.progress, &npcs.keys);
    let item_from_carried = actors.carried.get(entity).ok().map(|(_, item, _)| item);
    let item_from_room = actors.room_items.get(entity).ok().map(|(_, item, _)| item);
    let item_def_id = item_from_carried
        .or(item_from_room)
        .map(|item| item.def_id.clone());
    let name = item_from_carried
        .or(item_from_room)
        .map(|item| item.name.clone())
        .unwrap_or_else(|| entity_name(entity, &actors.players, &npcs.npcs));
    ResolvedTarget {
        entity,
        name,
        is_player: actors.players.get(entity).is_ok(),
        is_npc: npcs.npcs.get(entity).is_ok(),
        class,
        level,
        saves: combatants
            .get(entity)
            .map(|combatant| combatant.saves)
            .unwrap_or_default(),
        key: npcs.keys.get(entity).ok().map(|key| key.0.clone()),
        item_def_id,
    }
}

/// Remove the buff a named spell granted, if it is present.
///
/// Circle's `MAG_UNAFFECTS` (`magic.c:828-873`) removes a named affect. The
/// pack's affects are numeric, so the buff records the spell that granted it
/// and the cure matches on that.
fn remove_affect(target: Entity, source: &str, buffs: &mut Query<&mut TbaBuffs>) -> bool {
    let Ok(mut store) = buffs.get_mut(target) else {
        return false;
    };
    let before = store.buffs.len();
    store.buffs.retain(|buff| {
        !buff
            .source
            .as_ref()
            .is_some_and(|granted| granted.eq_ignore_ascii_case(source))
    });
    before != store.buffs.len()
}

/// How long an affect is installed for: the spell's static
/// [`SpellDef::duration`] plus its per-level [`SpellDef::duration_bonus`], at
/// least one so a level-1 caster never installs an inert affect. The unit is
/// the consumer's: combat rounds for a stat buff, MUD hours for the
/// categorical affects ([`crate::affects`]).
fn affect_duration(spell: &SpellDef, level: u32) -> u32 {
    let duration = i64::from(spell.duration) + i64::from(spell.duration_bonus.bonus(level));
    duration.max(1) as u32
}

/// Install (or refresh) a buff affect on `target`, lasting `rounds`.
///
/// A re-cast of the same apply location replaces the old entry rather than
/// stacking it, which is what keeps the recompute's additive affects bounded.
fn add_buff(
    target: Entity,
    affect: AffectDef,
    rounds: u32,
    source: Option<SmolStr>,
    buffs: &mut Query<&mut TbaBuffs>,
    commands: &mut Commands,
) {
    let entry = ActiveBuff {
        affect,
        rounds_left: rounds,
        source,
    };
    match buffs.get_mut(target) {
        Ok(mut store) => {
            let location = entry.affect.location;
            store
                .buffs
                .retain(|buff| buff.is_pinned() || buff.affect.location != location);
            store.buffs.push(entry);
        }
        Err(_) => {
            commands
                .entity(target)
                .insert(TbaBuffs { buffs: vec![entry] });
        }
    }
}

/// A `cast` line resolved up to the point where mana is spent: the spell, the
/// caster and the entities the spell will affect.
pub(crate) struct CastPlan<'a> {
    pub spell_id: SmolStr,
    pub spell: &'a SpellDef,
    pub caster_level: u32,
    /// The mana the cast costs.
    pub cost: u32,
    pub room: Option<Entity>,
    /// The argument after the spell name, when the spell needs one without
    /// resolving an entity (locate object).
    pub argument: Option<String>,
    /// The targets, in the order the effects apply, already resolved.
    pub targets: Vec<ResolvedTarget>,
}

/// What [`plan_cast`] made of a line.
pub(crate) enum CastOutcome<'a> {
    /// The line is not a `cast` command.
    NotCast,
    /// The cast is refused before anything happens, with the message to show.
    Denied(String),
    Plan(CastPlan<'a>),
}

/// Resolve a `cast` line the way `do_cast` does before `cast_spell`: the spell,
/// whether the caster may cast it now, its cost and its targets. Nothing is
/// spent or changed. [`handle_cast_command`] applies the plan; the DG `cast`
/// trigger gate resolves the same plan to learn the spell and target the
/// handler will use.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_cast<'a>(
    session: Entity,
    line: &str,
    content: &'a TbaContent,
    combatants: &Query<&mut TbaCombatant>,
    actors: &ActorView<'_, '_>,
    npcs: &NpcView<'_, '_>,
    hidden: &StealthView<'_, '_>,
    party_members: Option<&[Entity]>,
) -> CastOutcome<'a> {
    let ActorView {
        sessions: _,
        players,
        progress,
        ..
    } = actors;
    // The view keeps its own name (the plan hands it on); the inner query is
    // unpacked under another one.
    let NpcView {
        npcs: npc_query,
        keys: _,
        rooms: _,
    } = npcs;
    let Some(parsed) = parse_cast_line(line) else {
        return CastOutcome::NotCast;
    };

    // Resolve the spell id. Quoted form resolves the phrase directly; the
    // unquoted form greedily peels the longest known spell off the front.
    let resolved = if parsed.quoted {
        resolve_spell(content, &parsed.spell).map(|(id, def)| (id.clone(), def, parsed.target))
    } else {
        split_unquoted(content, &parsed.spell).map(|(id, def, target)| (id.clone(), def, target))
    };
    let Some((spell_id, spell, target_arg)) = resolved else {
        return CastOutcome::Denied("Cast what?!".to_owned());
    };
    let spell_name = spell.name.clone();

    let Ok(caster_progress) = progress.get(session) else {
        return CastOutcome::Denied("You have no spellcasting knowledge.".to_owned());
    };
    let caster_class = caster_progress.class.clone();
    let caster_level = caster_progress.level.max(1);
    let Ok(caster) = combatants.get(session) else {
        return CastOutcome::Denied("You have no combat state.".to_owned());
    };
    if !caster.is_alive() {
        return CastOutcome::Denied("You can't cast spells while dead.".to_owned());
    }
    if caster.position < spell.min_position {
        return CastOutcome::Denied("You can't concentrate enough to cast that.".to_owned());
    }
    let mana = caster.mana;

    // The class gate. `granted_skills` is the same vocabulary as the spell
    // ids, so a mismatch is denied by name.
    let class = content
        .classes
        .get(&caster_class)
        .cloned()
        .unwrap_or_else(default_class);
    let known = class
        .granted_skills
        .iter()
        .any(|skill| normalize(skill) == normalize(&spell_id));
    if !known {
        return CastOutcome::Denied(format!("You do not know the spell '{spell_name}'."));
    }

    // `do_cast` refuses a spell above the caster's level with the same words as
    // one the class never learns (`spell_parser.c:541-544`).
    if spell
        .min_level
        .get(caster_class.as_str())
        .is_some_and(|level| caster_level < *level)
    {
        return CastOutcome::Denied("You do not know that spell!".to_owned());
    }

    // Level-scaled cost (`mag_manacost`, spell_parser.c:58-62).
    let cost = mana_cost(spell, &caster_class, caster_level);
    if mana < cost as i32 {
        return CastOutcome::Denied("You haven't the energy to cast that spell.".to_owned());
    }

    let room = players
        .get(session)
        .map(|(_, _, location)| location.room)
        .ok();

    // Resolve the target list. A hostile spell needs a real victim; a
    // non-violent character spell with no argument defaults to the caster,
    // as tbaMUD's `do_cast` does.
    let targets: Vec<Entity> = match spell.target {
        SpellTarget::Caster => vec![session],
        SpellTarget::None => Vec::new(),
        SpellTarget::Room => {
            let mut in_room: Vec<Entity> = players
                .iter()
                .filter(|(entity, _, location)| *entity != session && Some(location.room) == room)
                .map(|(entity, _, _)| entity)
                .collect();
            in_room.extend(
                npc_query
                    .iter()
                    .filter(|(_, _, location)| Some(location.room) == room)
                    .map(|(entity, _, _)| entity),
            );
            if is_hostile(spell) {
                // An area attack spares the other players (`pk_setting = 0`).
                in_room.retain(|entity| !players.contains(*entity));
            } else {
                in_room.push(session);
            }
            in_room
        }
        // `MAG_GROUPS`: the caster plus its party members standing here. A
        // caster in no party is a party of one.
        SpellTarget::Party => {
            let mut members = vec![session];
            if let (Some(list), Some(here)) = (party_members, room) {
                for &member in list {
                    if member != session
                        && players
                            .get(member)
                            .is_ok_and(|(_, _, location)| location.room == here)
                    {
                        members.push(member);
                    }
                }
            }
            members
        }
        // `TAR_OBJ_INV` / `TAR_OBJ_ROOM`: a carried item first, then an item
        // lying in the caster's room.
        SpellTarget::Object => {
            let Some(name) = target_arg.as_deref() else {
                return CastOutcome::Denied("On what should the spell be cast?".to_owned());
            };
            let needle = name.to_lowercase();
            let carried = actors
                .carried
                .iter()
                .find(|(_, item, carried)| {
                    carried.0 == session && item.name.to_lowercase().contains(&needle)
                })
                .map(|(entity, _, _)| entity);
            let found = carried.or_else(|| {
                actors
                    .room_items
                    .iter()
                    .find(|(_, item, location)| {
                        Some(location.room) == room && item.name.to_lowercase().contains(&needle)
                    })
                    .map(|(entity, _, _)| entity)
            });
            match found {
                Some(target) => vec![target],
                None => {
                    return CastOutcome::Denied(format!("You don't have {name}."));
                }
            }
        }
        // `TAR_CHAR_WORLD`: a character anywhere, found by name.
        SpellTarget::World => {
            let Some(name) = target_arg.as_deref() else {
                return CastOutcome::Denied("Upon whom should the spell be cast?".to_owned());
            };
            let needle = name.to_lowercase();
            let found = players
                .iter()
                .find(|(_, player, _)| player.name.to_lowercase().contains(&needle))
                .map(|(entity, _, _)| entity)
                .or_else(|| {
                    npc_query
                        .iter()
                        .find(|(_, npc, _)| npc.name.to_lowercase().contains(&needle))
                        .map(|(entity, _, _)| entity)
                });
            match found {
                Some(target) => vec![target],
                None => {
                    return CastOutcome::Denied(format!("You don't see {name} anywhere."));
                }
            }
        }
        SpellTarget::Victim => match target_arg.as_deref() {
            Some(name) => {
                if let Some(target) = find_target_in_room(session, name, players, npc_query, hidden)
                {
                    vec![target]
                } else {
                    let own_name = players
                        .get(session)
                        .map(|(_, player, _)| player.name.to_lowercase())
                        .unwrap_or_default();
                    let needle = name.to_lowercase();
                    return CastOutcome::Denied(
                        if !needle.is_empty() && own_name.contains(&needle) {
                            "You shouldn't cast that on yourself.".to_owned()
                        } else {
                            format!("You don't see {name} here.")
                        },
                    );
                }
            }
            // `TAR_FIGHT_VICT`: mid-fight, a hostile spell goes at the opponent.
            None if is_hostile(spell) => match caster.target {
                Some(foe) => vec![foe],
                None => {
                    return CastOutcome::Denied("Upon whom should the spell be cast?".to_owned());
                }
            },
            None => vec![session],
        },
    };

    if is_hostile(spell) {
        if targets.iter().any(|target| players.contains(*target)) {
            return CastOutcome::Denied(MSG_NO_PK.to_owned());
        }
        if targets.iter().any(|target| {
            npc_behaviour_contains(*target, NpcBehaviour::NoKill, content, &npcs.keys)
        }) && spell.target == SpellTarget::Victim
        {
            return CastOutcome::Denied(MSG_PROTECTED.to_owned());
        }
        // `call_magic`, `spell_parser.c:199-204`.
        if room.is_some_and(|room| room_is_peaceful(room, &npcs.rooms)) {
            return CastOutcome::Denied(
                "A flash of white light fills the room, dispelling your violent magic!".to_owned(),
            );
        }
    }

    // Resolve the targets here, so the apply phase decides nothing: it reads
    // the plan's plain values.
    let targets: Vec<ResolvedTarget> = targets
        .into_iter()
        .map(|entity| resolve_target(entity, content, actors, npcs, combatants))
        .collect();

    CastOutcome::Plan(CastPlan {
        spell_id,
        spell,
        caster_level,
        cost,
        room,
        argument: target_arg.clone(),
        targets,
    })
}

/// The auxiliary reads `handle_cast_command` consults, bundled so the system
/// stays inside the engine's system-parameter limit (16).
#[derive(bevy::ecs::system::SystemParam)]
pub struct CastContext<'w, 's> {
    pub claimed: Option<Res<'w, HandledCommands>>,
    pub purses: Query<'w, 's, &'static crate::dg::chardata::TbaNpcPurse>,
    pub in_party: Query<'w, 's, &'static InParty>,
    pub party_entities: Query<'w, 's, &'static Party>,
}

/// `BridgeSet::Game`: translate `cast '<spell>' [target]` into a spell effect.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_cast_command(
    mut reader: MessageReader<CommandReceived>,
    actors: ActorView<'_, '_>,
    npcs: NpcView<'_, '_>,
    hidden: StealthView<'_, '_>,
    content: Option<Res<TbaContent>>,
    loaded: Option<Res<LoadedContent>>,
    mut combatants: Query<&mut TbaCombatant>,
    mut buffs: Query<&mut TbaBuffs>,
    mut rng: ResMut<TbaRng>,
    (mut defeated, mut npc_defeated, mut damage_events): (
        MessageWriter<PlayerDefeated>,
        MessageWriter<NpcDefeated>,
        MessageWriter<TbaDamage>,
    ),
    mut commands: Commands,
    mut output: MessageWriter<OutputEvent>,
    poisoned: Query<&'static crate::poison::TbaPoison>,
    affects: Query<&'static crate::affects::TbaSpellAffects>,
    context: CastContext<'_, '_>,
) {
    // The views are this system's own access. The free functions below keep
    // taking the individual queries they need, so the view is unpacked into the
    // same names the body already used.
    let ActorView {
        sessions,
        players,
        progress: _,
        carried: _,
        room_items: _,
    } = &actors;
    // The view keeps its own name; the inner query is unpacked under another
    // one so `plan_cast` can still be handed the view.
    let NpcView {
        npcs: npc_query,
        keys: _,
        rooms: _,
    } = &npcs;
    let empty = TbaContent::default();
    let content = content.as_deref().unwrap_or(&empty);

    for msg in reader.read() {
        // A trigger that claimed or refused the command has already taken it.
        if crate::dg::intake::commands::is_claimed(context.claimed.as_deref(), msg.id) {
            continue;
        }
        let session = msg.session;
        let playing = sessions
            .get(session)
            .map(|session| session.state == SessionState::Playing)
            .unwrap_or(false);
        if !playing {
            continue;
        }
        let PlayerInput::RawLine(line) = &msg.input else {
            continue;
        };
        let party_members: Vec<Entity> = context
            .in_party
            .get(session)
            .ok()
            .and_then(|link| context.party_entities.get(link.0).ok())
            .map(|party| party.members.clone())
            .unwrap_or_default();
        let plan = match plan_cast(
            session,
            line,
            content,
            &combatants,
            &actors,
            &npcs,
            &hidden,
            Some(&party_members),
        ) {
            CastOutcome::NotCast => continue,
            CastOutcome::Denied(message) => {
                deny(&mut output, session, message);
                continue;
            }
            CastOutcome::Plan(plan) => plan,
        };
        let CastPlan {
            spell_id,
            spell,
            caster_level,
            cost,
            room,
            argument,
            targets,
        } = plan;
        let spell_name = spell.name.clone();

        // Every check passed: spend the mana once and announce the casting.
        if cost > 0
            && let Ok(mut caster) = combatants.get_mut(session)
        {
            caster.mana = (caster.mana - cost as i32).max(0);
        }
        // A hostile cast is an attack: it breaks stealth, as Circle's
        // `damage()` -> `appear()` does (`tbamud/src/fight.c:70-84`).
        if is_hostile(spell) {
            commands.entity(session).remove::<TbaHidden>();
        }
        let actor_name = entity_name(session, players, npc_query);
        output.write(text(session, format!("You cast {spell_name}.")));
        if let Some(room) = room {
            broadcast(
                players,
                room,
                session,
                &mut output,
                &format!("{actor_name} casts {spell_name}."),
            );
        }

        let cast = Cast {
            content,
            loaded: loaded.as_deref(),
            caster: session,
            caster_level,
            spell_id: &spell_id,
            spell,
            room,
            argument: argument.as_deref(),
            actor_name: &actor_name,
            caster_hears: true,
            defer_despawn: false,
        };
        // A `TAR_IGNORE` spell has no target and acts on the caster
        // (`create food` makes the item in the caster's hands).
        let caster_target = ResolvedTarget {
            entity: session,
            name: actor_name.clone(),
            is_player: true,
            is_npc: false,
            class: SmolStr::new("warrior"),
            level: 1,
            saves: TbaSaves::default(),
            key: None,
            item_def_id: None,
        };
        let targets: Vec<&ResolvedTarget> = if targets.is_empty() {
            vec![&caster_target]
        } else {
            targets.iter().collect()
        };
        for target in &targets {
            apply_spell_to_target(
                &cast,
                target,
                players,
                &context.purses,
                &mut combatants,
                &mut buffs,
                &mut rng,
                &mut commands,
                &mut output,
                &mut defeated,
                &mut npc_defeated,
                &mut damage_events,
                &poisoned,
                &affects,
            );
        }

        write_prompt(&mut output, session);
    }
}

/// The cast being resolved: what is cast, by whom and from where.
struct Cast<'a> {
    content: &'a TbaContent,
    /// The stdlib content, for the item a creation spell makes.
    loaded: Option<&'a LoadedContent>,
    caster: Entity,
    caster_level: u32,
    spell_id: &'a SmolStr,
    spell: &'a SpellDef,
    room: Option<Entity>,
    /// The pre-resolution argument (locate object's search string).
    argument: Option<&'a str>,
    actor_name: &'a str,
    /// Whether the caster is told what happens: false for a script's cast by
    /// a mob or the room and object proxies, which have no connection.
    caster_hears: bool,
    /// Whether a victim that dies is left in the world for the caller to
    /// extract at the end of the pulse (a script's cast) rather than
    /// despawned here.
    defer_despawn: bool,
}

/// Tell the caster a line, unless it has no connection to hear it.
fn tell_caster(
    output: &mut MessageWriter<OutputEvent>,
    hears: bool,
    session: Entity,
    line: String,
) {
    if hears {
        output.write(text(session, line));
    }
}

/// Resolve the cast's effect on one target: the saving throw, the damage,
/// heal, buff or message the spell's kind calls for, the affect a damage
/// spell carries, and the death it may cause.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn apply_spell_to_target(
    cast: &Cast<'_>,
    resolved: &ResolvedTarget,
    players: &Query<(Entity, &Player, &Location)>,
    purses: &Query<&crate::dg::chardata::TbaNpcPurse>,
    combatants: &mut Query<&mut TbaCombatant>,
    buffs: &mut Query<&mut TbaBuffs>,
    rng: &mut TbaRng,
    commands: &mut Commands,
    output: &mut MessageWriter<OutputEvent>,
    defeated: &mut MessageWriter<PlayerDefeated>,
    npc_defeated: &mut MessageWriter<NpcDefeated>,
    damage_events: &mut MessageWriter<TbaDamage>,
    poisoned_query: &Query<&'static crate::poison::TbaPoison>,
    affects_query: &Query<&'static crate::affects::TbaSpellAffects>,
) {
    let Cast {
        content,
        loaded,
        caster: session,
        caster_level,
        spell_id,
        spell,
        room,
        argument,
        actor_name,
        caster_hears,
        defer_despawn,
    } = *cast;
    let spell_name = spell.name.clone();
    // The plan decided everything about the victim; the apply phase reads it.
    let target = resolved.entity;
    let target_name = resolved.name.as_str();
    let mut lethal = false;

    // Circle rolls the saving throw, then halves or negates. A `cast`
    // always resolves `SAVING_SPELL` (`call_magic`,
    // spell_parser.c:205-222) against the victim's class/level base
    // plus the `TbaSaves` affect modifiers.
    let saved = if spell.save == SaveEffect::None {
        false
    } else {
        mag_savingthrow(
            rng,
            &resolved.class,
            resolved.level,
            &resolved.saves,
            SaveType::Spell,
        )
    };
    if saved && spell.save == SaveEffect::Negate {
        if spell.kind == SpellKind::Sleep {
            // Circle's sleep saving throw returns silently (`magic.c:479-481`).
            return;
        }
        if resolved.is_player {
            output.write(text(target, format!("You resist the {spell_name}.")));
        }
        if target != session {
            tell_caster(
                output,
                caster_hears,
                session,
                format!("{target_name} resists your {spell_name}."),
            );
        }
        if let Some(room) = room {
            broadcast(
                players,
                room,
                session,
                output,
                &format!("{target_name} resists {actor_name}'s {spell_name}."),
            );
        }
        return;
    }

    match spell.kind {
        SpellKind::Damage => {
            let Some(dice) = spell.dice else {
                return;
            };
            let rolled = rng.roll(&dice).max(0) + spell.level_bonus.bonus(caster_level);
            // A successful save halves the damage (`dam /= 2`,
            // magic.c:291).
            let damage = if saved && spell.save == SaveEffect::Half {
                rolled / 2
            } else {
                rolled
            };
            let damage =
                crate::affects::sanctuary_reduction(affects_query.get(target).ok(), damage);
            if let Ok(mut victim) = combatants.get_mut(target) {
                if !victim.is_alive() {
                    return;
                }
                victim.hp = (victim.hp - damage).max(0);
                damage_events.write(TbaDamage {
                    attacker: session,
                    victim: target,
                    damage,
                    lethal: victim.hp == 0,
                });
                if victim.hp == 0 {
                    victim.position = Position::Dead;
                    victim.target = None;
                    lethal = true;
                }
            }
            if saved && spell.save == SaveEffect::Half {
                if resolved.is_player {
                    output.write(text(target, format!("You resist the {spell_name}.")));
                }
                tell_caster(
                    output,
                    caster_hears,
                    session,
                    format!("{target_name} partially resists your {spell_name}."),
                );
                if let Some(room) = room {
                    broadcast(
                        players,
                        room,
                        session,
                        output,
                        &format!("{target_name} partially resists {actor_name}'s {spell_name}."),
                    );
                }
            }
            tell_caster(
                output,
                caster_hears,
                session,
                format!("You hit {target_name} for {damage} damage."),
            );
            if let Some(room) = room {
                broadcast(
                    players,
                    room,
                    session,
                    output,
                    &format!("{actor_name} hits {target_name} for {damage} damage."),
                );
            }
        }
        SpellKind::Heal => {
            let Some(dice) = spell.dice else {
                return;
            };
            let amount = (rng.roll(&dice).max(0) + spell.level_bonus.bonus(caster_level)).max(0);
            if let Ok(mut combatant) = combatants.get_mut(target) {
                if !combatant.is_alive() {
                    return;
                }
                combatant.hp = (combatant.hp + amount).min(combatant.max_hp);
            }
            if target == session {
                tell_caster(
                    output,
                    caster_hears,
                    session,
                    format!("You heal yourself for {amount}."),
                );
            } else {
                tell_caster(
                    output,
                    caster_hears,
                    session,
                    format!("You heal {target_name} for {amount}."),
                );
                if players.get(target).is_ok() {
                    output.write(text(
                        target,
                        format!("{actor_name} heals you for {amount}."),
                    ));
                }
            }
        }
        SpellKind::Buff | SpellKind::Debuff => {
            let Some(affect) = &spell.affect else {
                return;
            };
            let poison_spell = spell_id.as_str() == "poison";
            // Circle's combat rounds are 3 s and its MUD hour is 75 s: an
            // affect whose source duration is in hours (`poison` = level) lasts
            // 25 rounds per hour in the round-ticked buff list.
            let rounds = if poison_spell {
                affect_duration(spell, caster_level).saturating_mul(25)
            } else {
                affect_duration(spell, caster_level)
            };
            add_buff(
                target,
                affect.clone(),
                rounds,
                Some(spell_id.clone()),
                buffs,
                commands,
            );
            if poison_spell {
                let hours = spell.duration.saturating_add(
                    u32::try_from(spell.duration_bonus.bonus(caster_level)).unwrap_or(0),
                );
                let target_entity = target;
                commands.queue(move |world: &mut World| {
                    crate::poison::apply(world, target_entity, hours);
                });
                if target != session {
                    tell_caster(
                        output,
                        caster_hears,
                        session,
                        format!("{target_name} gets violently ill!"),
                    );
                }
                if resolved.is_player {
                    output.write(text(target, "You feel very sick."));
                }
            } else if spell.kind == SpellKind::Debuff {
                if target != session {
                    tell_caster(
                        output,
                        caster_hears,
                        session,
                        format!("{target_name} is afflicted by {spell_name}."),
                    );
                }
                if resolved.is_player {
                    output.write(text(target, format!("You are afflicted by {spell_name}.")));
                }
            } else if target == session {
                tell_caster(
                    output,
                    caster_hears,
                    session,
                    format!("You feel the {spell_name} settle."),
                );
            } else if resolved.is_player {
                output.write(text(
                    target,
                    format!("{actor_name} blesses you with {spell_name}."),
                ));
            }
        }
        SpellKind::Detect => {
            if spell_id.as_str() == "detect_poison" {
                let target_is_poisoned = poisoned_query.get(target).is_ok();
                if target == session {
                    if target_is_poisoned {
                        output.write(text(target, "You can sense poison in your blood."));
                    } else {
                        output.write(text(target, "You feel healthy."));
                    }
                } else if target_is_poisoned {
                    tell_caster(
                        output,
                        caster_hears,
                        session,
                        format!("You sense that {target_name} is poisoned."),
                    );
                } else {
                    tell_caster(
                        output,
                        caster_hears,
                        session,
                        format!("You sense that {target_name} is healthy."),
                    );
                }
                return;
            }
            tell_caster(
                output,
                caster_hears,
                session,
                format!("Your senses sharpen with {spell_name}."),
            );
            // True sight (`detect invisibility`, `sense life`) grants the
            // engine `Perception` carrier for the spell's duration so a
            // concealed occupant is perceived through the projection and
            // by the pack's own targeting. The grant rides the pack's
            // round-ticked `TbaTrueSight`, mirrored into `Perception` by
            // `mib_tba::stealth::sync_perception`.
            if grants_true_sight(spell_id) {
                crate::stealth::grant_true_sight(
                    target,
                    affect_duration(spell, caster_level),
                    commands,
                );
            }
        }
        SpellKind::Cure => {
            // `MAG_UNAFFECTS` (`magic.c:828-873`): remove the affect the named
            // spell granted.
            let Some(cured) = spell.cures.clone() else {
                return;
            };
            let mut removed = remove_affect(target, &cured, buffs);
            if cured.as_str() == "poison" {
                if poisoned_query.get(target).is_ok() {
                    let target_entity = target;
                    commands.queue(move |world: &mut World| {
                        crate::poison::cure(world, target_entity);
                    });
                    removed = true;
                }
                if removed {
                    output.write(text(target, "A warm feeling runs through your body!"));
                    if let Some(room) = room {
                        broadcast(
                            players,
                            room,
                            target,
                            output,
                            &format!("{target_name} looks better."),
                        );
                    }
                } else if resolved.is_player {
                    output.write(text(target, "Nothing seems to happen."));
                }
            } else if removed {
                output.write(text(target, format!("You feel the {cured} leave you.")));
            }
        }
        SpellKind::Invisibility => {
            // `AFF_INVISIBLE` (`magic.c:432-443`): a veil, not a stat, so it
            // is its own transient component rather than an `AffectLocation`.
            crate::stealth::grant_invisible(target, affect_duration(spell, caster_level), commands);
            output.write(text(target, "You feel a veil settle over you."));
        }
        SpellKind::Create => {
            // `MAG_CREATIONS` (`magic.c:942-968`): make the item and give it
            // to the caster.
            let Some(item_id) = spell.creates.clone() else {
                return;
            };
            let item_id = ItemId::from(item_id.as_str().to_owned());
            let Some(def) = stdlib_item_def(loaded, &item_id) else {
                return;
            };
            let holder = session;
            let spawn_id = item_id.clone();
            let spawn_def = def.clone();
            commands.queue(move |world: &mut World| {
                spawn_item_carried_by_entity(world, holder, &spawn_id, &spawn_def);
            });
            output.write(text(session, format!("You create {}.", def.name)));
        }
        SpellKind::Identify => {
            // `spell_identify` (`spells.c:299-385`): report the item's
            // hidden values.
            let Some(def_id) = resolved.item_def_id.clone() else {
                return;
            };
            let Some(def) = content.items.get(&def_id) else {
                return;
            };
            let name = def
                .keywords
                .first()
                .map(|keyword| keyword.as_str())
                .unwrap_or("it");
            tell_caster(
                output,
                caster_hears,
                session,
                format!(
                    "{name}: {} coins, a {:?} weighing {}.",
                    def.cost, def.kind, def.weight
                ),
            );
        }
        SpellKind::Charm => {
            commands.queue(move |world: &mut World| {
                if crate::transport::refuses_charm(world, target) {
                    if caster_hears {
                        crate::dg::out::send_to_char(
                            world,
                            session,
                            "The victim resists your charm.",
                        );
                    }
                    return;
                }
                let Some((account, name)) = world
                    .get::<Player>(session)
                    .map(|player| (player.account_id, player.name.clone()))
                else {
                    return;
                };
                if mib_stdlib::prelude::claim_follower(world, target, account, &name) {
                    mib_stdlib::prelude::set_following(world, target, true);
                    if caster_hears {
                        crate::dg::out::send_to_char(world, session, "The victim now follows you.");
                    }
                }
            });
        }
        // Circle's transports move a character and then show the room. They run
        // as an exclusive pass because moving a character touches `Location`,
        // the follower anchors and the engine's online registry together.
        SpellKind::Recall => {
            commands.queue(move |world: &mut World| {
                let Some(destination) = crate::transport::recall_room(world) else {
                    if caster_hears {
                        crate::dg::out::send_to_char(
                            world,
                            session,
                            "The recall point is not set in this world.",
                        );
                    }
                    return;
                };
                if crate::transport::warp(world, target, destination) {
                    if target == session && caster_hears {
                        crate::dg::out::send_to_char(
                            world,
                            session,
                            "You feel a wrenching sensation in your gut, and you are home.",
                        );
                    } else {
                        crate::dg::out::send_to_char(
                            world,
                            target,
                            "You feel a wrenching sensation in your gut, and you are home.",
                        );
                    }
                }
            });
        }
        SpellKind::Teleport => {
            // Circle picks a random room; the roll is taken here so the effect
            // stays reproducible from the seeded `TbaRng`.
            let roll = rng.next_u64();
            commands.queue(move |world: &mut World| {
                let rooms = crate::transport::all_rooms(world);
                if rooms.is_empty() {
                    return;
                }
                let pick = (roll % rooms.len() as u64) as usize;
                let destination = rooms[pick];
                if crate::transport::warp(world, target, destination) {
                    crate::dg::out::send_to_char(
                        world,
                        target,
                        "Your body begins to tingle, and the world dissolves around you.",
                    );
                }
            });
        }
        SpellKind::Summon => {
            let destination = room;
            commands.queue(move |world: &mut World| {
                if crate::transport::refuses_summon(world, target) {
                    if caster_hears {
                        crate::dg::out::send_to_char(
                            world,
                            session,
                            "The victim resists your summons.",
                        );
                    }
                    return;
                }
                let Some(destination) = destination else {
                    return;
                };
                if crate::transport::warp(world, target, destination) {
                    crate::dg::out::send_to_char(
                        world,
                        target,
                        "You are summoned by a magical force.",
                    );
                    crate::dg::out::send_to_char(world, session, "The victim appears before you.");
                }
            });
        }
        SpellKind::Fly => {
            let hours = affect_duration(spell, caster_level);
            let target_entity = target;
            commands.queue(move |world: &mut World| {
                crate::affects::grant_flying(world, target_entity, hours);
            });
            if resolved.is_player {
                output.write(text(target, "You float above the ground."));
            }
        }
        SpellKind::WaterWalk => {
            let hours = affect_duration(spell, caster_level);
            let target_entity = target;
            commands.queue(move |world: &mut World| {
                crate::affects::grant_water_walk(world, target_entity, hours);
            });
            if resolved.is_player {
                output.write(text(target, "You feel webbing between your toes."));
            }
        }
        SpellKind::Sanctuary => {
            let hours = affect_duration(spell, caster_level);
            let target_entity = target;
            commands.queue(move |world: &mut World| {
                crate::affects::grant_sanctuary(world, target_entity, hours);
            });
            if resolved.is_player {
                output.write(text(target, "A white aura momentarily surrounds you."));
            }
            if let Some(room) = room {
                broadcast(
                    players,
                    room,
                    target,
                    output,
                    &format!("{target_name} is surrounded by a white aura."),
                );
            }
        }
        SpellKind::ProtectEvil => {
            let hours = affect_duration(spell, caster_level);
            let target_entity = target;
            commands.queue(move |world: &mut World| {
                crate::affects::grant_protect_evil(world, target_entity, hours);
            });
            if resolved.is_player {
                output.write(text(target, "You feel invulnerable!"));
            }
        }
        SpellKind::Sleep => {
            if resolved.key.as_ref().is_some_and(|key| {
                content
                    .npc_stats
                    .get(key)
                    .is_some_and(|stats| stats.behaviour.contains(&NpcBehaviour::NoSleep))
            }) {
                return;
            }
            if affects_query
                .get(target)
                .is_ok_and(|affects| affects.sleep > 0)
            {
                return;
            }
            let was_awake = combatants
                .get(target)
                .is_ok_and(|combatant| combatant.position > Position::Sleeping);
            let hours = affect_duration(spell, caster_level);
            let target_entity = target;
            commands.queue(move |world: &mut World| {
                crate::affects::grant_sleep(world, target_entity, hours);
                if let Some(mut combatant) = world.get_mut::<TbaCombatant>(target_entity)
                    && combatant.position > Position::Sleeping
                {
                    combatant.position = Position::Sleeping;
                }
            });
            if was_awake {
                if resolved.is_player {
                    output.write(text(target, "You feel very sleepy...  Zzzz......"));
                }
                if let Some(room) = room {
                    broadcast(
                        players,
                        room,
                        target,
                        output,
                        &format!("{target_name} goes to sleep."),
                    );
                }
            }
        }
        SpellKind::Darkness => {
            let Some(room) = room else {
                tell_caster(output, caster_hears, session, "You failed!".to_owned());
                return;
            };
            let caster = session;
            let caster_name = actor_name.to_owned();
            commands.queue(move |world: &mut World| {
                if crate::affects::cast_darkness(world, room) {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        "You cast a shroud of darkness upon the area.",
                    );
                    crate::dg::out::send_to_room(
                        world,
                        room,
                        &format!("{caster_name} casts a shroud of darkness upon this area."),
                        &[caster],
                    );
                } else {
                    crate::dg::out::send_to_char(world, caster, "You failed!");
                }
            });
        }
        SpellKind::CreateWater => {
            let target_item = target;
            let caster = session;
            commands.queue(move |world: &mut World| {
                if crate::dg::intake::items::consume::spell_create_water(world, target_item)
                    && let Some(name) = world.get::<Item>(target_item).map(|item| item.name.clone())
                {
                    crate::dg::out::send_to_char(world, caster, &format!("{name} is filled."));
                }
            });
        }
        SpellKind::EnchantWeapon => {
            let target_item = target;
            let caster = session;
            let level = caster_level;
            commands.queue(move |world: &mut World| {
                let Some(def_id) = world
                    .get::<Item>(target_item)
                    .map(|item| item.def_id.clone())
                else {
                    return;
                };
                let Some(def) = world
                    .get_resource::<TbaContent>()
                    .and_then(|content| content.items.get(&def_id).cloned())
                else {
                    return;
                };
                if def.kind != TbaItemKind::Weapon
                    || crate::items::has_extra_flag(world, target_item, ItemExtraFlag::Magic)
                    || crate::items::item_has_any_apply(world, target_item)
                {
                    return;
                }
                let alignment = world
                    .get::<crate::combat::TbaAlignment>(caster)
                    .map_or(0, |alignment| alignment.0);
                let mut flags = crate::items::effective_extra_flags(world, target_item);
                flags.push(ItemExtraFlag::Magic);
                let glow = if alignment >= crate::combat::GOOD_ALIGNMENT {
                    flags.push(ItemExtraFlag::AntiEvil);
                    "blue"
                } else if alignment <= crate::combat::EVIL_ALIGNMENT {
                    flags.push(ItemExtraFlag::AntiGood);
                    "red"
                } else {
                    "yellow"
                };
                crate::items::set_effective_extra_flags(world, target_item, flags);
                let hit_bonus = i8::try_from(1 + i32::from(level >= 18)).unwrap_or(1);
                let dam_bonus = i8::try_from(1 + i32::from(level >= 20)).unwrap_or(1);
                crate::items::set_effective_apply(world, target_item, 0, Some((18, hit_bonus)));
                crate::items::set_effective_apply(world, target_item, 1, Some((19, dam_bonus)));
                if let Some(name) = world.get::<Item>(target_item).map(|item| item.name.clone()) {
                    let name = {
                        let mut chars = name.chars();
                        match chars.next() {
                            Some(first) => {
                                first.to_uppercase().collect::<String>() + chars.as_str()
                            }
                            None => String::new(),
                        }
                    };
                    crate::dg::out::send_to_char(world, caster, &format!("{name} glows {glow}."));
                }
            });
        }
        SpellKind::LocateObject => {
            let needle = argument.unwrap_or("").trim().to_lowercase();
            let caster = session;
            let hears = caster_hears;
            let level = caster_level;
            commands.queue(move |world: &mut World| {
                if !hears {
                    return;
                }
                if needle.is_empty() {
                    crate::dg::out::send_to_char(world, caster, "You sense nothing.");
                    return;
                }
                let limit = usize::try_from(level / 2).unwrap_or(0);
                let mut entities: Vec<Entity> = match world.get_resource::<ItemIndex>() {
                    Some(index) => index.map.values().flatten().copied().collect(),
                    None => {
                        let mut query = world.query_filtered::<Entity, With<Item>>();
                        query.iter(world).collect()
                    }
                };
                entities.sort_by_key(|entity| entity.to_bits());
                let mut lines: Vec<String> = Vec::new();
                for entity in entities {
                    if lines.len() >= limit {
                        break;
                    }
                    let Some(name) = world.get::<Item>(entity).map(|item| item.name.clone()) else {
                        continue;
                    };
                    let keywords = crate::items::effective_keywords(world, entity);
                    if !locate_keyword_matches(&needle, &keywords) {
                        continue;
                    }
                    let mut line = {
                        let mut chars = name.chars();
                        match chars.next() {
                            Some(first) => {
                                first.to_uppercase().collect::<String>() + chars.as_str()
                            }
                            None => String::new(),
                        }
                    };
                    let worn_by = world
                        .query::<(Entity, &crate::equipment::TbaEquipment)>()
                        .iter(world)
                        .find(|(_, equipment)| equipment.slots.values().any(|item| *item == entity))
                        .map(|(holder, _)| holder);
                    let location = if let Some(holder) = worn_by {
                        format!(" is being worn by {}.", locate_owner(world, holder))
                    } else if let Some(holder) = world.get::<CarriedBy>(entity).map(|c| c.0) {
                        format!(" is being carried by {}.", locate_owner(world, holder))
                    } else if let Some(container) = world.get::<ContainedBy>(entity).map(|c| c.0) {
                        let container_name = world
                            .get::<Item>(container)
                            .map(|item| item.name.clone())
                            .unwrap_or_else(|| "something".to_owned());
                        format!(" is in {container_name}.")
                    } else if let Some(room) = world.get::<Location>(entity).map(|l| l.room) {
                        let room_name = world
                            .get::<Room>(room)
                            .map(|room| room.name.clone())
                            .unwrap_or_else(|| "an unknown room".to_owned());
                        format!(" is in {room_name}.")
                    } else {
                        "'s location is uncertain.".to_owned()
                    };
                    line.push_str(&location);
                    lines.push(line);
                }
                if lines.is_empty() {
                    crate::dg::out::send_to_char(world, caster, "You sense nothing.");
                } else {
                    for line in lines {
                        crate::dg::out::send_to_char(world, caster, &line);
                    }
                }
            });
        }
        SpellKind::AnimateDead => {
            let target_item = target;
            let caster = session;
            let room_entity = room;
            let fail_roll = rng.range(0, 101);
            let fail_index = rng.range(2, 6);
            commands.queue(move |world: &mut World| {
                let is_corpse = world.get::<CorpseOf>(target_item).is_some()
                    || world
                        .get::<Item>(target_item)
                        .is_some_and(|item| item.def_id.as_ref() == "corpse");
                if !is_corpse {
                    crate::dg::out::send_to_char(world, caster, "There is no corpse!");
                    return;
                }
                if world.get::<FollowerOwner>(caster).is_some() {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        "You are too giddy to have any followers!",
                    );
                    return;
                }
                const FAILS: [&str; 8] = [
                    "",
                    "There are no such creatures.",
                    "Uh oh...",
                    "Oh dear.",
                    "Gosh durnit!",
                    "The elements resist!",
                    "You failed.",
                    "There is no corpse!",
                ];
                if fail_roll < 10 {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        FAILS
                            .get(usize::try_from(fail_index).unwrap_or(0))
                            .copied()
                            .unwrap_or("You failed."),
                    );
                    return;
                }
                let Some(room) = room_entity else {
                    return;
                };
                let zombie_id = NpcId::from("tba_npc_11");
                let Some(def) = find_npc_def(world, &zombie_id) else {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        "You don't quite remember how to make that creature.",
                    );
                    return;
                };
                let autonomy = find_autonomy_def(world, &zombie_id);
                let zombie =
                    spawn_npc_with_autonomy(world, Some(room), &zombie_id, &def, autonomy.as_ref());
                if let Some(account) = world.get::<Player>(caster).map(|player| player.account_id) {
                    let owner = world
                        .get::<Player>(caster)
                        .map(|player| player.name.clone())
                        .unwrap_or_default();
                    if claim_follower(world, zombie, account, &owner) {
                        set_following(world, zombie, true);
                    }
                }
                let contents: Vec<Entity> = world
                    .get::<ContainerContents>(target_item)
                    .map(|contents| contents.entities().to_vec())
                    .unwrap_or_default();
                for item in contents {
                    if let Ok(mut entity) = world.get_entity_mut(item) {
                        entity.remove::<ContainedBy>();
                        entity.insert(CarriedBy(zombie));
                    }
                }
                world.despawn(target_item);
                let caster_name = world
                    .get::<Player>(caster)
                    .map(|player| player.name.clone())
                    .unwrap_or_else(|| "someone".to_owned());
                crate::dg::out::send_to_room(
                    world,
                    room,
                    &format!("{caster_name} animates a corpse!"),
                    &[caster],
                );
            });
        }
        SpellKind::Clone => {
            let caster = session;
            let room_entity = room;
            let fail_index = rng.range(2, 6);
            let material_fail = rng.range(0, 2);
            commands.queue(move |world: &mut World| {
                let material = {
                    let mut query = world.query::<(Entity, &Item, &CarriedBy)>();
                    query
                        .iter(world)
                        .find(|(_, item, carried)| {
                            carried.0 == caster && item.def_id.as_ref() == "tba_item_161"
                        })
                        .map(|(entity, _, _)| entity)
                };
                const MATERIAL_FAILS: [&str; 3] = [
                    "A wart sprouts on your nose.",
                    "Your hair falls out in clumps.",
                    "A huge corn develops on your big toe.",
                ];
                const FAILS: [&str; 8] = [
                    "",
                    "There are no such creatures.",
                    "Uh oh...",
                    "Oh dear.",
                    "Gosh durnit!",
                    "The elements resist!",
                    "You failed.",
                    "There is no corpse!",
                ];
                let Some(material) = material else {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        MATERIAL_FAILS
                            .get(usize::try_from(material_fail).unwrap_or(0))
                            .copied()
                            .unwrap_or("A wart sprouts on your nose."),
                    );
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        FAILS
                            .get(usize::try_from(fail_index).unwrap_or(0))
                            .copied()
                            .unwrap_or("You failed."),
                    );
                    return;
                };
                if world.get_entity(material).is_err() {
                    return;
                }
                {
                    world.despawn(material);
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        "A puff of smoke rises from your pack.",
                    );
                }
                if world.get::<FollowerOwner>(caster).is_some() {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        "You are too giddy to have any followers!",
                    );
                    return;
                }
                let Some(room) = room_entity else {
                    return;
                };
                let clone_id = NpcId::from("tba_npc_10");
                let Some(def) = find_npc_def(world, &clone_id) else {
                    crate::dg::out::send_to_char(
                        world,
                        caster,
                        "You don't quite remember how to make that creature.",
                    );
                    return;
                };
                let autonomy = find_autonomy_def(world, &clone_id);
                let clone =
                    spawn_npc_with_autonomy(world, Some(room), &clone_id, &def, autonomy.as_ref());
                let caster_name = world
                    .get::<Player>(caster)
                    .map(|player| player.name.clone())
                    .unwrap_or_else(|| "someone".to_owned());
                if let Some(mut npc) = world.get_mut::<Npc>(clone) {
                    npc.name = caster_name.clone();
                }
                if let Some(account) = world.get::<Player>(caster).map(|player| player.account_id)
                    && claim_follower(world, clone, account, &caster_name)
                {
                    set_following(world, clone, true);
                }
                crate::dg::out::send_to_room(
                    world,
                    room,
                    &format!("{caster_name} magically divides!"),
                    &[caster],
                );
            });
        }
        SpellKind::Utility => {
            // Issue #7: an unmodelled Circle routine is explicit, never
            // a silent no-op. The mana was already spent above.
            let reason = spell
                .unsupported
                .as_deref()
                .unwrap_or("the Circle routine is not modelled");
            tell_caster(
                output,
                caster_hears,
                session,
                format!("You cast {spell_name}, but {reason}."),
            );
        }
    }

    // A damage spell may also carry an affect (`chill touch`); a save
    // shortens the source's duration (`af[0].duration = 1` on a save,
    // magic.c:322-331). `Buff`/`Debuff` already ran above.
    if let Some(affect) = &spell.affect
        && matches!(spell.kind, SpellKind::Damage)
        && !lethal
    {
        let rounds = if saved && spell.save == SaveEffect::Half {
            affect_duration(spell, caster_level).min(1)
        } else {
            affect_duration(spell, caster_level)
        };
        add_buff(
            target,
            affect.clone(),
            rounds,
            Some(spell_id.clone()),
            buffs,
            commands,
        );
    }

    if lethal {
        if resolved.is_player {
            defeated.write(PlayerDefeated { player: target });
        } else if resolved.is_npc {
            let key = resolved.key.as_ref().map(|id| NpcKey(id.clone()));
            let purse = purses.get(target).ok();
            let (experience, gold) = npc_reward(content, key.as_ref(), purse);
            let alignment = key
                .as_ref()
                .map(|key| alignment_for(content, key))
                .unwrap_or(0);
            npc_defeated.write(NpcDefeated {
                victim: target,
                killer: session,
                npc: key
                    .map(|key| key.0.clone())
                    .unwrap_or_else(|| NpcId::from("")),
                experience,
                gold,
                alignment,
            });
            if !defer_despawn {
                commands.queue(move |world: &mut World| {
                    crate::dg::intake::combat::finish_kill(world, target, session);
                });
            }
        }
    }
}

/// Cast the catalog spell `spell_id` from `caster` at `level`, on behalf of a
/// script (`call_magic`'s effect half): the caster's class, position and mana
/// are not consulted, and no mana is spent. A `Victim` or `Caster` spell lands
/// on `victim` (a `Caster` spell on the caster when none is named); a `Room`
/// spell lands on everyone in the caster's room, the caster too unless the
/// spell is hostile; a `None` spell lands on no one. Returns whether the spell
/// exists. A caster with no connection (a mob, or the room and object proxies)
/// is told nothing, and an NPC the spell kills is left in the world (position
/// dead, `NpcDefeated` written) for the caller to extract at the end of its
/// pulse; `handle_cast_command` despawns it at once.
pub fn cast_spell_at_level(
    world: &mut World,
    caster: Entity,
    victim: Option<Entity>,
    spell_id: &str,
    level: u32,
) -> bool {
    use bevy::ecs::system::SystemState;

    type Params<'w, 's> = (
        ActorView<'w, 's>,
        NpcView<'w, 's>,
        Query<'w, 's, &'static mut TbaCombatant>,
        Query<'w, 's, &'static mut TbaBuffs>,
        Query<'w, 's, &'static Location>,
        Option<Res<'w, TbaContent>>,
        Option<Res<'w, LoadedContent>>,
        ResMut<'w, TbaRng>,
        Commands<'w, 's>,
        MessageWriter<'w, OutputEvent>,
        MessageWriter<'w, PlayerDefeated>,
        MessageWriter<'w, NpcDefeated>,
        MessageWriter<'w, TbaDamage>,
        Query<'w, 's, &'static crate::dg::chardata::TbaNpcPurse>,
        Query<'w, 's, &'static crate::poison::TbaPoison>,
        Query<'w, 's, &'static crate::affects::TbaSpellAffects>,
    );

    world.init_resource::<TbaRng>();
    world.init_resource::<Messages<OutputEvent>>();
    world.init_resource::<Messages<PlayerDefeated>>();
    world.init_resource::<Messages<NpcDefeated>>();
    world.init_resource::<Messages<TbaDamage>>();
    let mut state: SystemState<Params<'_, '_>> = SystemState::new(world);
    let found = {
        let Ok((
            actors,
            npc_view,
            mut combatants,
            mut buffs,
            locations,
            content,
            loaded,
            mut rng,
            mut commands,
            mut output,
            mut defeated,
            mut npc_defeated,
            mut damage_events,
            purses,
            poisoned,
            affects,
        )) = state.get_mut(world)
        else {
            return false;
        };
        let empty = TbaContent::default();
        let content = content.as_deref().unwrap_or(&empty);
        // The views are unpacked into the names the body already used.
        let ActorView {
            sessions,
            players,
            progress: _,
            carried: _,
            room_items: _,
        } = &actors;
        let NpcView { npcs, .. } = &npc_view;
        let wanted = normalize(spell_id);
        let Some((spell_id, spell)) = content
            .spells
            .iter()
            .find(|(id, _)| normalize(id) == wanted)
        else {
            return false;
        };
        let room = locations.get(caster).ok().map(|location| location.room);
        let hostile = is_hostile(spell);
        let targets: Vec<Entity> = match spell.target {
            SpellTarget::Caster => vec![victim.unwrap_or(caster)],
            SpellTarget::Victim => victim.into_iter().collect(),
            // A script's cast has no party context, so a party spell resolves
            // to the explicit victim, or the caster.
            SpellTarget::Party => vec![victim.unwrap_or(caster)],
            SpellTarget::World => victim.into_iter().collect(),
            // A script's cast names the object explicitly.
            SpellTarget::Object => victim.into_iter().collect(),
            SpellTarget::None => Vec::new(),
            SpellTarget::Room => {
                let mut in_room: Vec<Entity> = players
                    .iter()
                    .map(|(entity, _, location)| (entity, location.room))
                    .chain(
                        npcs.iter()
                            .map(|(entity, _, location)| (entity, location.room)),
                    )
                    .filter(|(entity, here)| Some(*here) == room && (*entity != caster || !hostile))
                    .map(|(entity, _)| entity)
                    .collect();
                in_room.sort_unstable();
                in_room
            }
        };
        let actor_name = entity_name(caster, players, npcs);
        // Resolve the targets the same way the player's plan does, so the
        // apply phase reads plain values either way.
        let mut targets: Vec<ResolvedTarget> = targets
            .into_iter()
            .map(|entity| resolve_target(entity, content, &actors, &npc_view, &combatants))
            .collect();
        if targets.is_empty() {
            targets.push(ResolvedTarget {
                entity: caster,
                name: actor_name.clone(),
                is_player: players.get(caster).is_ok(),
                is_npc: npcs.get(caster).is_ok(),
                class: SmolStr::new("warrior"),
                level: 1,
                saves: TbaSaves::default(),
                key: None,
                item_def_id: None,
            });
        }
        let cast = Cast {
            content,
            loaded: loaded.as_deref(),
            caster,
            caster_level: level.max(1),
            spell_id,
            spell,
            room,
            argument: None,
            actor_name: &actor_name,
            caster_hears: sessions.get(caster).is_ok(),
            defer_despawn: true,
        };
        for target in &targets {
            // A hostile cast is an attack: it breaks stealth, as Circle's
            // `damage()` -> `appear()` does (`tbamud/src/fight.c:70-84`).
            if hostile {
                commands.entity(caster).remove::<TbaHidden>();
            }
            apply_spell_to_target(
                &cast,
                target,
                players,
                &purses,
                &mut combatants,
                &mut buffs,
                &mut rng,
                &mut commands,
                &mut output,
                &mut defeated,
                &mut npc_defeated,
                &mut damage_events,
                &poisoned,
                &affects,
            );
        }
        true
    };
    state.apply(world);
    found
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_quoted_and_unquoted_cast_lines() {
        let quoted = parse_cast_line("cast 'magic missile' goblin").expect("quoted");
        assert_eq!(quoted.spell, "magic missile");
        assert_eq!(quoted.target.as_deref(), Some("goblin"));
        assert!(quoted.quoted);

        let bare = parse_cast_line("cast fireball").expect("bare");
        assert_eq!(bare.spell, "fireball");
        assert_eq!(bare.target, None);
        assert!(!bare.quoted);

        let unquoted = parse_cast_line("cast magic missile goblin").expect("unquoted");
        assert_eq!(unquoted.spell, "magic missile goblin");
        assert_eq!(unquoted.target, None);
        assert!(!unquoted.quoted);

        assert!(parse_cast_line("attack goblin").is_none());
        assert!(parse_cast_line("castx").is_none());
    }

    #[test]
    fn normalizes_ids_and_names() {
        assert_eq!(normalize("Magic_Missile"), "magic missile");
        assert_eq!(normalize("  magic   missile  "), "magic missile");
        assert_eq!(normalize("detect_invis"), "detect invis");
    }
}
