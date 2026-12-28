//! `mib-tba` — the Builder Academy (CircleMUD / tbaMUD) game pack.
//!
//! This is the code half of `packs/tba/`, beside the `pack.toml` and
//! `content/` it belongs to, so the directory is one movable unit (D12/D13 —
//! the same shape as `packs/classic-rpg/` and `packs/stdlib/`).
//!
//! ## Layering
//!
//! TBA is an **independent genre**, not a layer on `classic-rpg`:
//!
//! ```text
//! mib-core ── mib-stdlib ─┬─ mib-classic-rpg   (3x3 tactical grid)
//!                         └─ mib-tba           (native Circle round combat)
//! ```
//!
//! `packs/tba/pack.toml` therefore declares `depends_on = ["stdlib"]` and
//! `game = "tba"`, and ships no `rpg.*` sections. World content (rooms, NPC
//! prototypes, item prototypes) lives in the `stdlib.*` sections; the Diku
//! domain rules live in the `tba.*` sections owned by [`content`].
//!
//! ## What it installs
//!
//! [`TbaModule`] turns the `tba.*` sections ([`content`]) into the
//! [`TbaContent`] resource; [`TbaPlugin`] adds the systems that read it: zone
//! resets, aggro, Circle combat, the genre commands and the DG script runtime.

pub mod affects;
pub mod bank;
pub mod body;
pub mod carry;
pub mod clock;
pub mod combat;
pub mod conditions;
pub mod content;
pub mod dg;
pub mod equipment;
pub mod items;
pub mod lockpick;
pub mod mail;
pub mod map;
pub mod module;
pub mod petshop;
pub mod player_cmds;
pub mod poison;
pub mod practice;
pub mod rent;
pub mod shops;
pub mod skills;
pub mod socials;
pub mod spec;
pub mod spells;
pub mod stealth;
pub mod transport;
pub mod triggers;
pub mod verbs;
pub mod views;
pub mod visibility;
pub mod zones;

pub mod prelude {
    pub use crate::affects::{
        TbaDarkness, TbaSpellAffects, cast_darkness, clear_sleep, grant_flying, grant_protect_evil,
        grant_sanctuary, grant_sleep, grant_water_walk, has_movement_affect, has_sanctuary,
        is_magically_asleep, reduce_damage, sanctuary_reduction, strip_affects, sync_movement_mode,
        tick_room_darkness, tick_spell_affects,
    };
    pub use crate::clock::{
        MONTH_NAMES, WEEKDAYS, apply_night_darkness, handle_time_command, ordinal_suffix,
        time_report,
    };
    pub use crate::combat::{
        BASE_ATTRIBUTE, BASE_MOVE, EVIL_ALIGNMENT, GOLD_ITEM_DESCRIPTION, GOLD_ITEM_ID,
        GOLD_ITEM_NAME, GOOD_ALIGNMENT, KillReward, MOVE_PER_LEVEL, NAKED_ARMOR_CLASS, NpcDefeated,
        ROUND_SECONDS, SaveType, TbaAlignment, TbaAttackDice, TbaAttackerMemory, TbaAttributes,
        TbaCombatant, TbaDamage, TbaHidden, TbaNpcBase, TbaProgress, TbaRng, TbaRound,
        TbaRoundClock, TbaSaves, TbaSneaking, TbaSpawnHome, WieldedWeapon, alignment_after_kill,
        alignment_for, apply_damage_to, apply_death_penalty, auto_engage_system,
        award_kill_rewards, combat_dice, credit_gold_pickups, default_class, derive_vitals,
        engages, fallback_combatant, grant_kill, handle_combat_commands, helper_system,
        level_for_xp, mag_savingthrow, npc_combatant_from_stats, npc_combatant_system,
        player_combatant_system, pursuit_system, resolve_class_key, resolve_rounds, reward_for,
        run_due_round, saving_throws, weapon_dice, xp_threshold, xp_to_advance,
    };
    pub use crate::conditions::{
        DRUNK, HUNGER, THIRST, condition, gain_condition, hourly_conditions,
    };
    pub use crate::content::{
        AffectDef, AffectLocation, Attribute, DoorReset, ItemAffectFlag, ItemExtraFlag, LevelBonus,
        NpcBehaviour, Position, ResetMode, SaveEffect, ShopFlag, SpecProc, SpellDef, SpellKind,
        SpellTarget, SpellsFile, SpellsSection, TbaClassDef, TbaClassesFile, TbaClassesSection,
        TbaExtraDesc, TbaItemDef, TbaItemKind, TbaItemsFile, TbaItemsSection, TbaNpcStats,
        TbaNpcStatsFile, TbaNpcStatsSection, TbaSex, WearSlot, ZoneCommand, ZoneCommandKind,
        ZoneDef, ZoneFlag, ZonesFile, ZonesSection, register,
    };
    pub use crate::content::{ShopDef, ShopHours, ShopTrade, ShopsFile, ShopsSection};
    pub use crate::content::{SocialsFile, SocialsSection, TbaSocialDef};
    pub use crate::dg::vars::TbaTriggerVars;
    pub use crate::equipment::{
        TbaEquipment, TbaEquipmentSave, choose_slot, handle_equipment_commands,
        recompute_combatant, recompute_combatant_full, recompute_equipment_affects,
        recompute_npc_equipment_affects, relink_slots, restore_equipment_from_save,
        sync_wielded_weapon,
    };
    pub use crate::items::{
        MUD_HOUR_SECONDS, TbaHourTicker, TbaItemTimer, WORLD_SECONDS_PER_HOUR, attach_item_timers,
        tick_item_timers,
    };
    pub use crate::module::{MODULE_NAME, TbaContent, TbaModule, TbaPlugin};
    pub use crate::poison::{TbaPoison, apply as apply_poison, cure as cure_poison, poisoned};
    pub use crate::shops::{ShopCommand, handle_shop_commands, parse_shop_line};
    pub use crate::skills::{
        SkillCommand, backstab_mult, consider_message, handle_skill_commands, parse_skill_line,
        skill_min_level, skill_succeeds,
    };
    pub use crate::socials::{
        SocialCommand, SocialNames, gate_reason, handle_social_commands, parse_social_line,
        substitute,
    };
    pub use crate::spec::{TbaSpecProc, TbaSpecState};
    pub use crate::spells::{
        ActiveBuff, DEFAULT_BUFF_ROUNDS, TbaBuffs, handle_cast_command, mana_cost, tick_buffs,
    };
    pub use crate::stealth::{
        TRUE_SIGHT_DETECT, TbaInvisible, TbaTrueSight, grant_invisible, grant_true_sight,
        stealth_for, sync_concealment, sync_perception, tick_invisible, tick_true_sight,
    };
    pub use crate::triggers::content::{
        AttachTarget, TriggerDef, TriggerId, TriggersFile, TriggersSection,
    };
    pub use crate::visibility::intercept_who;
    pub use crate::zones::{ZoneState, ZoneTracker, zone_reset_system};
}
