//! `session.open.before` (extensions plan §7.2; deltas D7, D72): the merge
//! rule and field whitelist.
//!
//! Owner after wave 0: H.
//!
//! - `env`: merged in chain order, later wins (`codeg_extension::hooks::merge_env`);
//!   keys starting with `CODEG_` are Codeg's and are dropped, logged and
//!   traced (deltas D72). Not applied to a fork (the seam's concern).
//! - `mcp`: each directive may only enable, disable or parameterize (env
//!   only) **the extension's own** declared MCP servers; anything else is
//!   dropped. The result's `mcp` lists every server to inject: the declared
//!   ones of active extensions as directed (servers are injected by default
//!   unless a directive disables them; a server declared with `agents` not
//!   matching the launch's agent is not injected).
//! - `instructions`: each at most 8 KB, all extensions together at most
//!   32 KB; over-long entries are dropped and traced.
//! - `deny`: stops the chain.

use std::collections::BTreeMap;

use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::{
    merge_env, ExtensionText, HookAction, HookDenial, HookPayload, McpInjection,
    SessionOpenHookResult, SessionOpenInput, SessionOpenOutput, MAX_INSTRUCTIONS_TOTAL_BYTES,
    MAX_INSTRUCTION_BYTES,
};
use codeg_extension::protocol::HookOutput;
use codeg_extension::runtime::ActivationSet;

use super::chain::{record, strip_route_separator, ChainRun, Participant, Step};
use super::HookChain;

/// Whether an environment variable name belongs to Codeg (deltas D72).
///
/// Compared without regard to ASCII case: on Windows `codeg_acp_fs_policy`
/// and `CODEG_ACP_FS_POLICY` are the same variable.
pub(crate) fn is_codeg_env_key(key: &str) -> bool {
    key.get(..CODEG_ENV_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CODEG_ENV_PREFIX))
}

const CODEG_ENV_PREFIX: &str = "CODEG_";

/// Whether `key=value` can be set in a process environment at all.
fn is_valid_env(key: &str, value: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.contains('\0') && !value.contains('\0')
}

/// The entries of `env` an extension may set; the rest are named in
/// `dropped` as `<prefix><KEY>`.
fn allowed_env(
    env: BTreeMap<String, String>,
    prefix: &str,
    dropped: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let mut allowed = BTreeMap::new();
    for (key, value) in env {
        if is_codeg_env_key(&key) || !is_valid_env(&key, &value) {
            dropped.push(format!("{prefix}{key}"));
        } else {
            allowed.insert(key, value);
        }
    }
    allowed
}

/// Records `denial`: nothing else applies then.
fn deny_launch(result: &mut SessionOpenHookResult, denial: HookDenial) {
    result.env.clear();
    result.mcp.clear();
    result.instructions.clear();
    result.deny = Some(denial);
}

/// Runs `session.open.before` over the current participants and merges the
/// result (what `HookChain::session_open_before` returns), including the MCP
/// servers of active extensions that declare some but do not handle the
/// hook.
pub async fn run(chain: &HookChain, input: SessionOpenInput) -> SessionOpenHookResult {
    let run = ChainRun::start(chain, HookEvent::SessionOpenBefore);
    let mut result = declared_servers(&run.set, &input);
    let payload = HookPayload::SessionOpenBefore(input);
    for participant in &run.participants {
        let step = run
            .step(
                chain,
                participant,
                &payload,
                &mut result.deps,
                &mut result.trace,
            )
            .await;
        match step {
            Step::Answered(HookOutput::SessionOpenBefore(output)) => {
                let actions = merge_step(&mut result, participant, output);
                record(chain, participant, actions, &mut result.trace);
            }
            // `run_participant` only answers with this hook's output.
            Step::Answered(_) => {}
            Step::Failed { message, denies } => {
                if denies {
                    deny_launch(
                        &mut result,
                        HookDenial {
                            instance: participant.active.instance().clone(),
                            reason: message,
                        },
                    );
                }
            }
        }
        if result.deny.is_some() {
            break;
        }
    }
    result
}

/// Folds one participant's answer into `result`: env (dropping `CODEG_*`),
/// its own MCP directives, instructions within the limits, deny. Returns the
/// trace actions it produced (changed launch, dropped fields, denied).
pub fn merge_step(
    result: &mut SessionOpenHookResult,
    participant: &Participant,
    output: SessionOpenOutput,
) -> Vec<HookAction> {
    let instance = participant.active.instance();
    if let Some(deny) = output.deny {
        deny_launch(
            result,
            HookDenial {
                instance: instance.clone(),
                reason: deny.reason.clone(),
            },
        );
        return vec![HookAction::Denied {
            reason: deny.reason,
        }];
    }

    let mut changed = false;
    let mut dropped = Vec::new();

    let env = allowed_env(output.env, "env.", &mut dropped);
    if !env.is_empty() {
        merge_env(&mut result.env, &env);
        changed = true;
    }

    for directive in output.mcp {
        let declared = participant
            .active
            .manifest
            .contributes
            .mcp
            .iter()
            .any(|server| server.id.as_str() == directive.id);
        if !declared {
            // Another extension's server, or none at all.
            dropped.push(format!("mcp.{}", directive.id));
            continue;
        }
        let injected = result.mcp.iter().position(|injection| {
            injection.activation == participant.active.activation
                && injection.server_id == directive.id
        });
        match (injected, directive.enabled) {
            (Some(at), Some(false)) => {
                result.mcp.remove(at);
                changed = true;
            }
            // Already left out.
            (None, Some(false)) => {}
            // Declared, but not for this launch's agent: a directive cannot
            // widen the manifest's `agents`.
            (None, _) => dropped.push(format!("mcp.{}", directive.id)),
            (Some(at), _) => {
                let env = allowed_env(
                    directive.env,
                    &format!("mcp.{}.env.", directive.id),
                    &mut dropped,
                );
                if !env.is_empty() {
                    merge_env(&mut result.mcp[at].env, &env);
                    changed = true;
                }
            }
        }
    }

    let mut used: usize = result
        .instructions
        .iter()
        .map(|instruction| instruction.text.len())
        .sum();
    for (index, mut text) in output.instructions.into_iter().enumerate() {
        strip_route_separator(&mut text);
        if text.is_empty() {
            continue;
        }
        if text.len() > MAX_INSTRUCTION_BYTES || used + text.len() > MAX_INSTRUCTIONS_TOTAL_BYTES {
            dropped.push(format!("instructions[{index}]"));
            continue;
        }
        used += text.len();
        result.instructions.push(ExtensionText {
            instance: instance.clone(),
            text,
        });
        changed = true;
    }

    let mut actions = Vec::new();
    if changed {
        actions.push(HookAction::ChangedLaunch);
    }
    if !dropped.is_empty() {
        actions.push(HookAction::Dropped { fields: dropped });
    }
    actions
}

/// The declared MCP servers of every active extension that apply to this
/// launch before any directive (agent filter applied), in chain order.
pub fn declared_servers(set: &ActivationSet, input: &SessionOpenInput) -> SessionOpenHookResult {
    let mut result = SessionOpenHookResult::default();
    for active in set.in_chain_order() {
        for server in &active.manifest.contributes.mcp {
            if !server.agents.includes(&input.agent) {
                continue;
            }
            result.mcp.push(McpInjection {
                activation: active.activation.clone(),
                server_id: server.id.as_str().to_owned(),
                env: BTreeMap::new(),
            });
            result.deps.insert(active.activation.clone());
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use codeg_extension::hooks::{Deny, ExtensionHooks, McpDirective};
    use codeg_extension::manifest::McpAgents;
    use codeg_extension::protocol::HOOK_RUN;
    use serde_json::json;

    use super::super::tests::{
        actions, extension, hook, mcp_server, participant, session_input, Fixture,
    };
    use super::*;

    fn session_participant(id: &str) -> Participant {
        participant(
            extension(id, vec![hook(HookEvent::SessionOpenBefore)], Vec::new()),
            HookEvent::SessionOpenBefore,
        )
    }

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn set_of(extensions: Vec<codeg_extension::runtime::ActiveExtension>) -> ActivationSet {
        ActivationSet {
            version: 1,
            active: extensions
                .into_iter()
                .map(|active| {
                    (
                        active.activation.instance.clone(),
                        std::sync::Arc::new(active),
                    )
                })
                .collect(),
        }
    }

    fn server_ids(result: &SessionOpenHookResult) -> Vec<String> {
        result
            .mcp
            .iter()
            .map(|injection| format!("{}/{}", injection.activation.instance, injection.server_id))
            .collect()
    }

    #[test]
    fn hooks_session_env_later_wins_and_codeg_keys_are_dropped() {
        let a = session_participant("acme.a");
        let b = session_participant("acme.b");
        let mut result = SessionOpenHookResult::default();

        let from_a = merge_step(
            &mut result,
            &a,
            SessionOpenOutput {
                env: env(&[
                    ("FOO", "1"),
                    ("CODEG_ACP_HOST_TOOLS", "x"),
                    ("codeg_acp_fs_policy", "y"),
                ]),
                ..SessionOpenOutput::default()
            },
        );
        let from_b = merge_step(
            &mut result,
            &b,
            SessionOpenOutput {
                env: env(&[("FOO", "2")]),
                ..SessionOpenOutput::default()
            },
        );

        assert_eq!(result.env, env(&[("FOO", "2")]));
        assert_eq!(
            from_a,
            [
                HookAction::ChangedLaunch,
                HookAction::Dropped {
                    fields: vec![
                        "env.CODEG_ACP_HOST_TOOLS".to_owned(),
                        "env.codeg_acp_fs_policy".to_owned(),
                    ],
                },
            ]
        );
        assert_eq!(from_b, [HookAction::ChangedLaunch]);
        assert!(is_codeg_env_key("CODEG_CLI_CALLER"));
        assert!(!is_codeg_env_key("CODEGEN"));
        assert!(!is_codeg_env_key("SENTRY_PROJECT"));
    }

    #[test]
    fn hooks_session_mcp_directives_only_touch_own_servers() {
        let a = extension(
            "acme.a",
            vec![hook(HookEvent::SessionOpenBefore)],
            vec![mcp_server("sentry", McpAgents::All)],
        );
        let b = extension(
            "acme.b",
            Vec::new(),
            vec![mcp_server("linear", McpAgents::All)],
        );
        let set = set_of(vec![a.clone(), b]);
        let mut result = declared_servers(&set, &session_input("codex"));
        assert_eq!(server_ids(&result), ["acme.a/sentry", "acme.b/linear"]);

        let a = participant(a, HookEvent::SessionOpenBefore);
        let trace = merge_step(
            &mut result,
            &a,
            SessionOpenOutput {
                mcp: vec![
                    McpDirective {
                        id: "linear".to_owned(),
                        enabled: Some(false),
                        env: BTreeMap::new(),
                    },
                    McpDirective {
                        id: "sentry".to_owned(),
                        enabled: Some(true),
                        env: env(&[("REGION", "eu"), ("CODEG_MCP_TOKEN", "x")]),
                    },
                ],
                ..SessionOpenOutput::default()
            },
        );

        assert_eq!(server_ids(&result), ["acme.a/sentry", "acme.b/linear"]);
        assert_eq!(result.mcp[0].env, env(&[("REGION", "eu")]));
        assert!(result.mcp[1].env.is_empty());
        assert_eq!(
            trace,
            [
                HookAction::ChangedLaunch,
                HookAction::Dropped {
                    fields: vec![
                        "mcp.linear".to_owned(),
                        "mcp.sentry.env.CODEG_MCP_TOKEN".to_owned(),
                    ],
                },
            ]
        );
    }

    #[test]
    fn hooks_session_declared_servers_injected_unless_disabled() {
        let owner = extension(
            "acme.c",
            Vec::new(),
            vec![
                mcp_server("one", McpAgents::All),
                mcp_server("two", McpAgents::All),
            ],
        );
        let other = extension(
            "acme.d",
            Vec::new(),
            vec![mcp_server(
                "codex-only",
                McpAgents::Only(vec!["codex".to_owned()]),
            )],
        );
        let set = set_of(vec![owner.clone(), other]);

        let for_claude = declared_servers(&set, &session_input("claude_code"));
        assert_eq!(server_ids(&for_claude), ["acme.c/one", "acme.c/two"]);
        let mut result = declared_servers(&set, &session_input("codex"));
        assert_eq!(
            server_ids(&result),
            ["acme.c/one", "acme.c/two", "acme.d/codex-only"]
        );

        let owner = participant(owner, HookEvent::SessionOpenBefore);
        let trace = merge_step(
            &mut result,
            &owner,
            SessionOpenOutput {
                mcp: vec![McpDirective {
                    id: "one".to_owned(),
                    enabled: Some(false),
                    env: BTreeMap::new(),
                }],
                ..SessionOpenOutput::default()
            },
        );
        assert_eq!(server_ids(&result), ["acme.c/two", "acme.d/codex-only"]);
        assert_eq!(trace, [HookAction::ChangedLaunch]);

        // A server not declared for this agent cannot be switched on.
        let mut result = for_claude;
        let other = participant(
            extension(
                "acme.d",
                vec![hook(HookEvent::SessionOpenBefore)],
                vec![mcp_server(
                    "codex-only",
                    McpAgents::Only(vec!["codex".to_owned()]),
                )],
            ),
            HookEvent::SessionOpenBefore,
        );
        let trace = merge_step(
            &mut result,
            &other,
            SessionOpenOutput {
                mcp: vec![McpDirective {
                    id: "codex-only".to_owned(),
                    enabled: Some(true),
                    env: BTreeMap::new(),
                }],
                ..SessionOpenOutput::default()
            },
        );
        assert_eq!(server_ids(&result), ["acme.c/one", "acme.c/two"]);
        assert_eq!(
            trace,
            [HookAction::Dropped {
                fields: vec!["mcp.codex-only".to_owned()],
            }]
        );
    }

    #[test]
    fn hooks_session_instruction_limits() {
        let a = session_participant("acme.a");
        let b = session_participant("acme.b");
        let c = session_participant("acme.c");
        let d = session_participant("acme.d");
        let mut result = SessionOpenHookResult::default();
        let output = |instructions: Vec<String>| SessionOpenOutput {
            instructions,
            ..SessionOpenOutput::default()
        };
        let full = "b".repeat(MAX_INSTRUCTION_BYTES);

        // Over 8 KB: dropped; the next one still fits.
        let trace = merge_step(
            &mut result,
            &a,
            output(vec![
                "a".repeat(MAX_INSTRUCTION_BYTES + 1),
                "hello".to_owned(),
            ]),
        );
        assert_eq!(
            trace,
            [
                HookAction::ChangedLaunch,
                HookAction::Dropped {
                    fields: vec!["instructions[0]".to_owned()],
                },
            ]
        );
        // Exactly 8 KB is allowed.
        merge_step(
            &mut result,
            &b,
            output(vec![full.clone(), full.clone(), full.clone()]),
        );
        // 5 + 3 × 8 KB used: another 8 KB would pass 32 KB.
        let trace = merge_step(&mut result, &c, output(vec![full.clone(), full]));
        assert_eq!(
            trace,
            [HookAction::Dropped {
                fields: vec!["instructions[0]".to_owned(), "instructions[1]".to_owned()],
            }]
        );
        // Something small still fits.
        merge_step(&mut result, &d, output(vec!["tiny".to_owned()]));

        let by: Vec<String> = result
            .instructions
            .iter()
            .map(|instruction| instruction.instance.to_string())
            .collect();
        assert_eq!(by, ["acme.a", "acme.b", "acme.b", "acme.b", "acme.d"]);
        let total: usize = result
            .instructions
            .iter()
            .map(|instruction| instruction.text.len())
            .sum();
        assert!(total <= MAX_INSTRUCTIONS_TOTAL_BYTES);
    }

    #[tokio::test]
    async fn hooks_session_deny_stops_and_wins() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::SessionOpenBefore)],
            vec![mcp_server("sentry", McpAgents::All)],
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::SessionOpenBefore)],
            Vec::new(),
        ));
        fx.runtime(&a)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "no project" } }));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "env": { "FOO": "1" } }));

        let result = fx.chain.session_open_before(session_input("codex")).await;

        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: a.instance.clone(),
                reason: "no project".to_owned(),
            })
        );
        assert!(result.env.is_empty());
        assert!(result.mcp.is_empty());
        assert!(result.instructions.is_empty());
        assert!(b_runtime.requests().is_empty());
        assert_eq!(
            actions(&result.trace),
            [HookAction::Denied {
                reason: "no project".to_owned()
            }]
        );

        // The merge rule alone: a deny drops what earlier extensions added.
        let mut merged = SessionOpenHookResult::default();
        merge_step(
            &mut merged,
            &session_participant("acme.a"),
            SessionOpenOutput {
                env: env(&[("FOO", "1")]),
                instructions: vec!["x".to_owned()],
                ..SessionOpenOutput::default()
            },
        );
        merge_step(
            &mut merged,
            &session_participant("acme.b"),
            SessionOpenOutput {
                env: env(&[("BAR", "1")]),
                deny: Some(Deny {
                    reason: "stop".to_owned(),
                }),
                ..SessionOpenOutput::default()
            },
        );
        assert!(merged.is_denied());
        assert!(merged.env.is_empty());
        assert!(merged.instructions.is_empty());
    }

    #[tokio::test]
    async fn hooks_session_deps_include_mcp_owners() {
        let fx = Fixture::new();
        let mcp_only = fx.add(extension(
            "acme.m",
            Vec::new(),
            vec![mcp_server("sentry", McpAgents::All)],
        ));
        let hooked = fx.add(extension(
            "acme.h",
            vec![hook(HookEvent::SessionOpenBefore)],
            Vec::new(),
        ));
        let mcp_only_runtime = fx.runtime(&mcp_only);

        let result = fx.chain.session_open_before(session_input("codex")).await;

        assert_eq!(
            result.deps.iter().cloned().collect::<Vec<_>>(),
            vec![hooked, mcp_only.clone()]
        );
        assert_eq!(server_ids(&result), ["acme.m/sentry"]);
        assert!(result.mcp[0].activation == mcp_only);
        // An extension without the hook is never asked.
        assert!(mcp_only_runtime.requests().is_empty());
        assert!(result.trace.is_empty());
    }
}
