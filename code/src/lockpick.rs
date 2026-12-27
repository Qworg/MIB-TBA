//! Circle's lockpicking behind the engine's `pick` command.
//!
//! The engine owns the door, both of its sides and the wait after a failure;
//! with no [`PickRule`] installed it opens every pickable lock for anyone. This
//! rule is `ok_pick` (`tbamud/src/act.movement.c:589-608`): the character must
//! have the thief's `pick_lock`, and the lock yields when
//! `rand_number(1, 101) <= GET_SKILL`. As elsewhere in the pack the DEX bonus is
//! not modelled, and Circle needs no tool.

use mib_core::prelude::*;
use mib_stdlib::prelude::{LockSkill, PickContext, PickOutcome, PickPolicy, PickRule, Player};

use crate::combat::{TbaProgress, TbaRng};
use crate::module::TbaContent;
use crate::practice::TbaPractice;
use crate::skills::{SKILL_LEARNED, skill_gate, skill_succeeds};

/// `do_gen_door`'s refusal for a character without the skill.
const MSG_UNSKILLED: &str = "You have no idea how to do that.";

/// The [`PickRule`] this pack installs. It rolls from a stream of its own, so a
/// picked lock never changes what the next blow rolls.
#[derive(Debug, Clone)]
pub struct CirclePickRule(TbaRng);

impl Default for CirclePickRule {
    fn default() -> Self {
        Self(TbaRng::from_seed(0x7BA_10C4_91C4_5EED))
    }
}

impl PickRule for CirclePickRule {
    fn tool(&self, ctx: &PickContext<'_>) -> Result<Option<Entity>, String> {
        if ctx.skill == 0 {
            return Err(MSG_UNSKILLED.to_owned());
        }
        Ok(None)
    }

    fn attempt(&mut self, ctx: &PickContext<'_>, _tool: Option<Entity>) -> PickOutcome {
        let percent = i32::try_from(ctx.skill).unwrap_or(SKILL_LEARNED);
        if skill_succeeds(&mut self.0, percent) {
            PickOutcome::Opened
        } else {
            PickOutcome::Failed { tool_breaks: false }
        }
    }
}

/// Install the rule on the engine's lock policy.
pub fn register(app: &mut App) {
    app.init_resource::<PickPolicy>();
    app.world_mut()
        .resource_mut::<PickPolicy>()
        .set_rule(Box::new(CirclePickRule::default()));
}

/// `CommandSet::PreRoute`: mirror each character's `pick_lock` percentage into
/// the engine's [`LockSkill`], 0 while the class or level does not grant it.
#[allow(clippy::type_complexity)]
pub fn mirror_lock_skill(
    content: Option<Res<TbaContent>>,
    changed: Query<
        (
            Entity,
            &TbaProgress,
            Option<&TbaPractice>,
            Option<&LockSkill>,
        ),
        (
            With<Player>,
            Or<(Changed<TbaProgress>, Changed<TbaPractice>)>,
        ),
    >,
    mut commands: Commands,
) {
    let Some(content) = content else { return };
    for (player, progress, practice, mirrored) in &changed {
        let percent = match skill_gate(&content, progress, practice, "pick_lock", MSG_UNSKILLED) {
            Some(_) => 0,
            None => practice.map_or(SKILL_LEARNED, |practice| practice.percent("pick_lock")),
        };
        let skill = LockSkill(u32::try_from(percent).unwrap_or(0));
        if mirrored != Some(&skill) {
            commands.entity(player).insert(skill);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn context(skill: u32) -> PickContext<'static> {
        PickContext {
            actor: Entity::PLACEHOLDER,
            difficulty: 0,
            skill,
            carried: &[],
        }
    }

    #[test]
    fn a_character_without_the_skill_may_not_try() {
        assert!(CirclePickRule::default().tool(&context(0)).is_err());
        assert_eq!(CirclePickRule::default().tool(&context(1)), Ok(None));
    }

    #[test]
    fn the_practised_percentage_decides_how_often_a_lock_yields() {
        let opened = |skill| {
            let mut rule = CirclePickRule::default();
            (0..1000)
                .filter(|_| rule.attempt(&context(skill), None) == PickOutcome::Opened)
                .count()
        };
        assert!(opened(15) < opened(50));
        assert!(opened(50) < opened(100));
    }
}
