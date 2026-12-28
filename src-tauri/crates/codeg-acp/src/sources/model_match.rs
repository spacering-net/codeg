//! Which model of another source is the one a conversation runs on: the same
//! model has another name, or another spelling of it, on each.

use codeg_protocol::agent::ConfigChoice;

/// The effort levels a resolved model id may end with. Effort is an option of
/// its own, so it never makes two ids different models.
const EFFORTS: [&str; 9] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "auto",
];

/// The model a session runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelInUse {
    /// The resolved concrete id (`ConfigChoice.model_id` of the current
    /// choice), snapshot date and context variant kept. `None`: an alias that
    /// couldn't be resolved.
    pub model_id: Option<String>,
    /// Its context capacity in tokens, when known.
    pub context_window: Option<u64>,
    /// Its agent says no model's capacity (an ACP agent): the id alone names
    /// the model.
    pub by_id_only: bool,
}

/// The value of `choices` that is `model`: the same resolved id (an effort
/// suffix aside) with at least its context capacity, give or take 1%. An
/// unresolved alias or an unknown capacity, on either side, matches nothing;
/// of an agent that never says a capacity, the id decides, unless several have
/// it: they are the same model from several services, each with its own bill.
pub fn matching_choice(model: &ModelInUse, choices: &[ConfigChoice]) -> Option<String> {
    let wanted = model.model_id.as_deref()?;
    // What a session reported and what a catalog says of the same model differ
    // by a rounding.
    let enough = model.context_window.map(|capacity| capacity - capacity / 100);
    if enough.is_none() && !model.by_id_only {
        return None;
    }
    let fits = |choice: &&ConfigChoice| {
        enough.is_none_or(|enough| choice.context_window.is_some_and(|window| window >= enough))
    };
    let find = |same: &dyn Fn(&str) -> bool| {
        let mut found = choices
            .iter()
            .filter(fits)
            .filter(|choice| choice.model_id.as_deref().is_some_and(same));
        let first = found.next()?;
        let several = model.by_id_only && found.next().is_some();
        (!several).then(|| first.value.clone())
    };
    // The very id first: a catalog that lists each effort keeps the effort.
    find(&|id| id == wanted).or_else(|| find(&|id| without_effort(id) == without_effort(wanted)))
}

/// `gpt-6.1-sol/high` and `gpt-6.1-sol[high]` are `gpt-6.1-sol`; a context
/// variant (`claude-opus-5-5[1m]`) stays.
fn without_effort(id: &str) -> &str {
    let split = match id.strip_suffix(']') {
        Some(open) => open.rsplit_once('['),
        None => id.rsplit_once('/'),
    };
    match split {
        Some((base, level)) if EFFORTS.contains(&level) && !base.is_empty() => base,
        _ => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opus() -> ModelInUse {
        ModelInUse {
            model_id: Some("claude-opus-5-5-20261101".to_owned()),
            context_window: Some(200_000),
            by_id_only: false,
        }
    }

    fn choice(value: &str, model_id: Option<&str>, context_window: Option<u64>) -> ConfigChoice {
        ConfigChoice {
            value: value.to_owned(),
            name: value.to_owned(),
            description: None,
            model_id: model_id.map(str::to_owned),
            context_window,
        }
    }

    #[test]
    fn a_model_matches_by_its_resolved_id_and_capacity_only() {
        let model = opus();
        let window = Some(200_000);
        let same = "claude-opus-5-5-20261101";
        assert_eq!(
            matching_choice(&model, &[choice("opus", Some(same), window)]),
            Some("opus".to_owned())
        );
        assert_eq!(
            matching_choice(&model, &[choice("opus", Some(same), Some(198_500))]),
            Some("opus".to_owned())
        );
        for choices in [
            // An alias nobody resolved.
            vec![choice("opus", None, window)],
            // Another snapshot is another model.
            vec![choice("opus", Some("claude-opus-5-5-20260901"), window)],
            vec![choice("opus", Some("claude-opus-5-5"), window)],
            // So is a context variant.
            vec![choice("opus", Some("claude-opus-5-5-20261101[1m]"), window)],
            // Too small, or nobody knows.
            vec![choice("opus", Some(same), Some(190_000))],
            vec![choice("opus", Some(same), None)],
            vec![],
        ] {
            assert_eq!(matching_choice(&model, &choices), None, "{choices:?}");
        }
        let choices = [choice("opus", Some(same), window)];
        for unresolved in [
            ModelInUse {
                model_id: None,
                ..opus()
            },
            ModelInUse {
                context_window: None,
                ..opus()
            },
        ] {
            assert_eq!(matching_choice(&unresolved, &choices), None);
        }
    }

    #[test]
    fn the_id_is_enough_for_an_agent_that_says_no_capacity() {
        let model = ModelInUse {
            model_id: Some("grok-5".to_owned()),
            context_window: None,
            by_id_only: true,
        };
        let choices = [
            choice("grok-5-mini", Some("grok-5-mini"), None),
            choice("grok-5", Some("grok-5"), None),
        ];
        assert_eq!(matching_choice(&model, &choices), Some("grok-5".to_owned()));
        assert_eq!(matching_choice(&model, &choices[..1]), None);
    }

    #[test]
    fn an_effort_suffix_is_not_part_of_the_model() {
        let model = ModelInUse {
            model_id: Some("gpt-6.1-sol/high".to_owned()),
            context_window: Some(100),
            by_id_only: false,
        };
        let choices = [
            choice("low", Some("gpt-6.1-sol/low"), Some(100)),
            choice("high", Some("gpt-6.1-sol/high"), Some(100)),
        ];
        assert_eq!(matching_choice(&model, &choices), Some("high".to_owned()));
        assert_eq!(
            matching_choice(&model, &choices[..1]),
            Some("low".to_owned())
        );
        assert_eq!(without_effort("gpt-6.1-sol[xhigh]"), "gpt-6.1-sol");
        assert_eq!(without_effort("claude-opus-5-5[1m]"), "claude-opus-5-5[1m]");
        assert_eq!(without_effort("openrouter/kimi-k3"), "openrouter/kimi-k3");
    }
}
