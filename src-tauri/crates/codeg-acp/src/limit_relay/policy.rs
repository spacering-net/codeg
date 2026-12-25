//! Which account a conversation goes on with after a usage limit, or why it
//! stays: pure functions of what the relay gathered (§5C "Candidate
//! selection", "Caps").

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentInstanceId, ConfigChoice};

use crate::usage_limits::Exhaustion;

/// How many times one episode (from the first usage limit until a turn
/// succeeds) may change accounts.
pub const MAX_HOPS: u32 = 3;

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
}

/// Whether an account could start a session now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountState {
    /// It could; an account whose sign-in can't be told counts too.
    Ready,
    /// It only needs signing in.
    NeedsSignIn,
    /// Anything else stops it (not installed, too old, broken).
    Blocked,
}

/// A backup account, as the choice sees it. Only instances of the same kind
/// that are enabled and marked "use as a backup account" become one, in the
/// order of the Accounts list; the conversation's own instance never does.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub instance: AgentInstanceId,
    /// The same underlying account as the source: one credential, or two
    /// homes signed into one account (§16.8).
    pub same_account: bool,
    /// Used in this episode already.
    pub tried: bool,
    pub state: AccountState,
    /// It has the session's provider (Pi; the other kinds don't ask).
    pub provider_matches: bool,
    /// Its own raw value of the choice that is the session's model
    /// ([`matching_choice`]).
    pub model: Option<String>,
    pub exhaustion: Exhaustion,
    /// The room left for the model in percent, when known.
    pub headroom: Option<f64>,
}

/// The account to go on with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub to: AgentInstanceId,
    /// The value to open its session with, so the model stays the same.
    pub model: String,
}

/// Why the conversation stays where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotSwitched {
    /// "Switch accounts automatically" is off.
    Off,
    /// "Stay on this account".
    Pinned,
    Archived,
    /// No other account may stand in.
    NoBackup,
    /// Every account that could stand in is at its limit.
    AllExhausted {
        earliest_reset: Option<DateTime<Utc>>,
    },
    SignInNeeded,
    /// No account offers the model (or it can't be told: an alias, an
    /// unknown context capacity). Never downgraded silently.
    NoModel { model: Option<String> },
    MaxTries { tries: u32 },
    MoveFailed { error: String },
    /// Whether the agent got the message can't be told, so nothing may be
    /// sent on its behalf.
    Unconfirmed,
    /// Throttling after all, not a usage limit.
    NotALimit,
    /// The turn went on or ended meanwhile (stopped, the agent exited).
    TurnOver,
}

/// The `account_not_switched` notice of a [`NotSwitched`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    /// The English fallback.
    pub text: String,
    /// `NoticeCode::AccountNotSwitched`'s params.
    pub params: BTreeMap<String, String>,
}

impl NotSwitched {
    /// The stable name of the reason (the notice's `reason`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Pinned => "pinned",
            Self::Archived => "archived",
            Self::NoBackup => "no_backup",
            Self::AllExhausted { .. } => "all_exhausted",
            Self::SignInNeeded => "sign_in_needed",
            Self::NoModel { .. } => "no_model",
            Self::MaxTries { .. } => "max_tries",
            Self::MoveFailed { .. } => "move_failed",
            Self::Unconfirmed => "unconfirmed",
            Self::NotALimit => "not_a_limit",
            Self::TurnOver => "turn_over",
        }
    }

    /// What the conversation shows. `None` when there is nothing to explain:
    /// nobody asked for switching, or there was nothing left to switch.
    pub fn explanation(&self) -> Option<Explanation> {
        let mut params = BTreeMap::from([("reason".to_owned(), self.code().to_owned())]);
        let text = match self {
            Self::Off | Self::NotALimit | Self::TurnOver => return None,
            Self::Pinned => "The account wasn't switched: this conversation stays on its account."
                .to_owned(),
            Self::Archived => {
                "The account wasn't switched: this conversation is archived.".to_owned()
            }
            Self::NoBackup => {
                "The account wasn't switched: there is no backup account.".to_owned()
            }
            Self::AllExhausted { earliest_reset } => match earliest_reset {
                Some(reset) => {
                    let reset = reset.to_rfc3339();
                    let text = format!(
                        "The account wasn't switched: every backup account has reached its \
                         limit. The earliest resets at {reset}."
                    );
                    params.insert("earliest_reset".to_owned(), reset);
                    text
                }
                None => "The account wasn't switched: every backup account has reached its limit."
                    .to_owned(),
            },
            Self::SignInNeeded => {
                "The account wasn't switched: the backup account needs you to sign in.".to_owned()
            }
            Self::NoModel { model } => match model {
                Some(model) => {
                    params.insert("model".to_owned(), model.clone());
                    format!("The account wasn't switched: no backup account offers {model}.")
                }
                None => "The account wasn't switched: the model in use couldn't be matched on a \
                         backup account."
                    .to_owned(),
            },
            Self::MaxTries { tries } => {
                params.insert("tries".to_owned(), tries.to_string());
                format!("The account wasn't switched again after {tries} switches.")
            }
            Self::MoveFailed { error } => {
                params.insert("error".to_owned(), error.clone());
                format!("The account couldn't be switched: {error}")
            }
            Self::Unconfirmed => "The account wasn't switched: it isn't certain that the agent \
                                  received the message."
                .to_owned(),
        };
        Some(Explanation { text, params })
    }
}

/// The value of `choices` that is `model`: the same resolved id (an effort
/// suffix aside) with at least its context capacity, give or take 1%. An
/// unresolved alias or an unknown capacity, on either side, matches nothing
/// (§5C, §16.3).
pub fn matching_choice(model: &ModelInUse, choices: &[ConfigChoice]) -> Option<String> {
    let wanted = model.model_id.as_deref()?;
    let capacity = model.context_window?;
    // What a session reported and what a catalog says of the same model differ
    // by a rounding.
    let enough = capacity - capacity / 100;
    let fits = |choice: &&ConfigChoice| {
        choice
            .context_window
            .is_some_and(|window| window >= enough)
    };
    let find = |same: &dyn Fn(&str) -> bool| {
        choices
            .iter()
            .filter(fits)
            .find(|choice| choice.model_id.as_deref().is_some_and(same))
            .map(|choice| choice.value.clone())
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

/// How far a candidate got; the reason of the one that came closest is the
/// one told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Unfit,
    SignIn,
    Model,
    Exhausted,
    Fits,
}

fn stage(candidate: &Candidate) -> Stage {
    if candidate.same_account
        || candidate.state == AccountState::Blocked
        || !candidate.provider_matches
    {
        Stage::Unfit
    } else if candidate.tried {
        Stage::Exhausted
    } else if candidate.state == AccountState::NeedsSignIn {
        Stage::SignIn
    } else if candidate.model.is_none() {
        Stage::Model
    } else if candidate.exhaustion.is_exhausted() {
        Stage::Exhausted
    } else {
        Stage::Fits
    }
}

/// The account to go on with after `hops` switches in this episode:
/// candidates known to have room first, each group in the user's order.
pub fn choose(
    candidates: &[Candidate],
    model: &ModelInUse,
    hops: u32,
) -> Result<Choice, NotSwitched> {
    if hops >= MAX_HOPS {
        return Err(NotSwitched::MaxTries { tries: hops });
    }
    let fits = || {
        candidates
            .iter()
            .filter(|candidate| stage(candidate) == Stage::Fits)
    };
    let chosen = fits()
        .find(|candidate| candidate.headroom.is_some())
        .or_else(|| fits().next());
    if let Some((candidate, model)) =
        chosen.and_then(|candidate| candidate.model.clone().map(|model| (candidate, model)))
    {
        return Ok(Choice {
            to: candidate.instance.clone(),
            model,
        });
    }
    Err(match candidates.iter().map(stage).max() {
        Some(Stage::Exhausted | Stage::Fits) => NotSwitched::AllExhausted {
            earliest_reset: candidates
                .iter()
                .filter(|candidate| stage(candidate) == Stage::Exhausted)
                .filter_map(|candidate| match candidate.exhaustion {
                    Exhaustion::Exhausted { until } => until,
                    _ => None,
                })
                .min(),
        },
        Some(Stage::Model) => NotSwitched::NoModel {
            model: model.model_id.clone(),
        },
        Some(Stage::SignIn) => NotSwitched::SignInNeeded,
        Some(Stage::Unfit) | None => NotSwitched::NoBackup,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn id(slug: &str) -> AgentInstanceId {
        format!("claude_code@{slug}").parse().unwrap()
    }

    fn candidate(slug: &str) -> Candidate {
        Candidate {
            instance: id(slug),
            same_account: false,
            tried: false,
            state: AccountState::Ready,
            provider_matches: true,
            model: Some(format!("{slug}-opus")),
            exhaustion: Exhaustion::Unknown,
            headroom: None,
        }
    }

    fn opus() -> ModelInUse {
        ModelInUse {
            model_id: Some("claude-opus-5-5-20261101".to_owned()),
            context_window: Some(200_000),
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

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 24, hour, 0, 0).unwrap()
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
    fn an_effort_suffix_is_not_part_of_the_model() {
        let model = ModelInUse {
            model_id: Some("gpt-6.1-sol/high".to_owned()),
            context_window: Some(100),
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

    #[test]
    fn known_room_goes_first_then_the_users_order() {
        let mut roomy = candidate("c");
        roomy.headroom = Some(5.0);
        let mut roomier = candidate("d");
        roomier.headroom = Some(90.0);
        let list = [candidate("a"), candidate("b"), roomy, roomier];
        let chosen = choose(&list, &opus(), 0).unwrap();
        assert_eq!(chosen.to, id("c"));
        assert_eq!(chosen.model, "c-opus");
        assert_eq!(choose(&list[..2], &opus(), 2).unwrap().to, id("a"));
    }

    #[test]
    fn every_filter_has_its_reason() {
        let none = |candidates: &[Candidate]| choose(candidates, &opus(), 0).unwrap_err();
        assert_eq!(none(&[]), NotSwitched::NoBackup);

        let mut same = candidate("a");
        same.same_account = true;
        assert_eq!(none(std::slice::from_ref(&same)), NotSwitched::NoBackup);
        let mut blocked = candidate("a");
        blocked.state = AccountState::Blocked;
        assert_eq!(none(&[blocked]), NotSwitched::NoBackup);
        let mut elsewhere = candidate("a");
        elsewhere.provider_matches = false;
        assert_eq!(none(&[elsewhere]), NotSwitched::NoBackup);

        let mut signed_out = candidate("b");
        signed_out.state = AccountState::NeedsSignIn;
        assert_eq!(
            none(&[same, signed_out.clone()]),
            NotSwitched::SignInNeeded
        );

        let mut no_model = candidate("c");
        no_model.model = None;
        assert_eq!(
            none(&[signed_out.clone(), no_model.clone()]),
            NotSwitched::NoModel {
                model: opus().model_id
            }
        );

        let spent = |slug: &str, until| {
            let mut spent = candidate(slug);
            spent.exhaustion = Exhaustion::Exhausted { until };
            spent
        };
        let mut tried = spent("f", Some(at(9)));
        tried.tried = true;
        assert_eq!(
            none(&[
                signed_out,
                no_model,
                spent("d", Some(at(12))),
                spent("e", None),
                tried,
            ]),
            NotSwitched::AllExhausted {
                earliest_reset: Some(at(9))
            }
        );
    }

    #[test]
    fn an_episode_ends_after_its_hops() {
        assert!(choose(&[candidate("a")], &opus(), MAX_HOPS - 1).is_ok());
        assert_eq!(
            choose(&[candidate("a")], &opus(), MAX_HOPS),
            Err(NotSwitched::MaxTries { tries: MAX_HOPS })
        );
    }

    #[test]
    fn reasons_explain_themselves_in_the_notices_params() {
        let explained = NotSwitched::AllExhausted {
            earliest_reset: Some(at(9)),
        }
        .explanation()
        .unwrap();
        assert_eq!(explained.params["reason"], "all_exhausted");
        assert_eq!(explained.params["earliest_reset"], at(9).to_rfc3339());

        let failed = NotSwitched::MoveFailed {
            error: "disk full".to_owned(),
        }
        .explanation()
        .unwrap();
        assert_eq!(failed.params["reason"], "move_failed");
        assert_eq!(failed.params["error"], "disk full");
        assert!(failed.text.contains("disk full"));

        for quiet in [
            NotSwitched::Off,
            NotSwitched::NotALimit,
            NotSwitched::TurnOver,
        ] {
            assert_eq!(quiet.explanation(), None);
        }
    }
}
