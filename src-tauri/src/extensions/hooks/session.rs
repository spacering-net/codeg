//! `session.open.before` (extensions plan §7.2; deltas D7): the merge rule
//! and field whitelist.
//!
//! Owner after wave 0: H.
//!
//! - `env`: merged in chain order, later wins (`codeg_extension::hooks::merge_env`);
//!   any name a process environment can hold, `CODEG_` ones included; an
//!   entry that cannot be set at all (empty name, `=` or NUL) is dropped and
//!   traced. Not applied to a fork (the seam's concern).
//! - `mcp`: each directive may only enable, disable or parameterize (env
//!   only) **the extension's own** declared MCP servers; anything else is
//!   dropped. The result's `mcp` lists every server to inject: the declared
//!   ones of active extensions as directed (servers are injected by default
//!   unless a directive disables them, and a later directive in the same
//!   answer may enable them again; a server declared with `agents` not
//!   matching the launch's agent is not injected). Each injected server's
//!   owner is a dependency of the result; the owner of a server left out,
//!   or of any server once the launch is denied, is not.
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
use codeg_extension::ids::ActivationRef;
use codeg_extension::protocol::HookOutput;
use codeg_extension::runtime::ActivationSet;

use super::chain::{record, strip_route_separator, ChainRun, Participant, Step};
use super::HookChain;

/// Whether `key=value` can be set in a process environment at all.
fn is_valid_env(key: &str, value: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.contains('\0') && !value.contains('\0')
}

/// The entries of `env` a process environment can hold; the rest are named
/// in `dropped` as `<prefix><KEY>`.
fn allowed_env(
    env: BTreeMap<String, String>,
    prefix: &str,
    dropped: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let mut allowed = BTreeMap::new();
    for (key, value) in env {
        if !is_valid_env(&key, &value) {
            dropped.push(format!("{prefix}{key}"));
        } else {
            allowed.insert(key, value);
        }
    }
    allowed
}

/// One MCP server an active extension declares, as the chain goes.
///
/// Whether the manifest lets this launch have it (`eligible`: the server's
/// `agents` include the launch's agent) and whether it is currently on
/// (`enabled`: on by default, moved by the owner's directives) are kept
/// apart, so a server switched off and on again within one answer comes
/// back, while one the manifest rules out can never be switched on.
#[derive(Debug, Clone)]
struct DeclaredServer {
    activation: ActivationRef,
    server_id: String,
    eligible: bool,
    enabled: bool,
    env: BTreeMap<String, String>,
}

/// The `session.open.before` merge in progress: the result so far and the
/// declared servers of every active extension, in declaration order (chain
/// order, then manifest order).
///
/// `result.mcp` is kept in step with the servers (eligible and enabled, in
/// declaration order; empty once denied). `result.deps` holds the
/// participants while the chain runs; [`SessionMerge::finish`] adds the
/// owners of the servers that are finally injected, so an owner whose
/// servers were all left out — or a launch that was denied — does not depend
/// on it.
#[derive(Debug, Clone, Default)]
pub struct SessionMerge {
    result: SessionOpenHookResult,
    servers: Vec<DeclaredServer>,
}

impl SessionMerge {
    /// Starts from the declared MCP servers of every active extension in
    /// `set` (agent filter applied), in chain order, including extensions
    /// that do not handle the hook.
    pub fn new(set: &ActivationSet, input: &SessionOpenInput) -> Self {
        let mut servers = Vec::new();
        for active in set.in_chain_order() {
            for server in &active.manifest.contributes.mcp {
                servers.push(DeclaredServer {
                    activation: active.activation.clone(),
                    server_id: server.id.as_str().to_owned(),
                    eligible: server.agents.includes(&input.agent),
                    enabled: true,
                    env: BTreeMap::new(),
                });
            }
        }
        let mut merge = Self {
            result: SessionOpenHookResult::default(),
            servers,
        };
        merge.refresh_mcp();
        merge
    }

    /// Rebuilds `result.mcp` from the servers: the eligible, enabled ones in
    /// declaration order; none once the launch is denied.
    fn refresh_mcp(&mut self) {
        self.result.mcp = if self.result.deny.is_some() {
            Vec::new()
        } else {
            self.servers
                .iter()
                .filter(|server| server.eligible && server.enabled)
                .map(|server| McpInjection {
                    activation: server.activation.clone(),
                    server_id: server.server_id.clone(),
                    env: server.env.clone(),
                })
                .collect()
        };
    }

    /// Records `denial`: nothing else applies then (the participants stay
    /// dependencies; no MCP owner is added).
    pub fn deny(&mut self, denial: HookDenial) {
        self.result.env.clear();
        self.result.instructions.clear();
        self.result.deny = Some(denial);
        self.refresh_mcp();
    }

    /// Leaves out the servers `activation` declares: it was taken in as a
    /// start in progress and is not published, so nothing of it can be
    /// injected (and the result must not depend on it).
    pub fn leave_out(&mut self, activation: &ActivationRef) {
        self.servers
            .retain(|server| server.activation != *activation);
        self.refresh_mcp();
    }

    /// The merged result: the owners of the injected servers join the
    /// participants in `deps`.
    pub fn finish(mut self) -> SessionOpenHookResult {
        self.refresh_mcp();
        let owners: Vec<ActivationRef> = self
            .result
            .mcp
            .iter()
            .map(|injection| injection.activation.clone())
            .collect();
        for owner in owners {
            self.result.deps.insert(owner);
        }
        self.result
    }

    /// Folds one participant's answer in: env (dropping what cannot be set),
    /// its own MCP directives, instructions within the limits, deny. Returns
    /// the trace actions it produced (changed launch, dropped fields,
    /// denied).
    pub fn merge_step(
        &mut self,
        participant: &Participant,
        output: SessionOpenOutput,
    ) -> Vec<HookAction> {
        let instance = participant.active.instance();
        if let Some(deny) = output.deny {
            self.deny(HookDenial {
                instance: instance.clone(),
                reason: deny.reason.clone(),
            });
            return vec![HookAction::Denied {
                reason: deny.reason,
            }];
        }

        let mut changed = false;
        let mut dropped = Vec::new();

        let env = allowed_env(output.env, "env.", &mut dropped);
        if !env.is_empty() {
            merge_env(&mut self.result.env, &env);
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
            let server = self.servers.iter_mut().find(|server| {
                server.activation == participant.active.activation
                    && server.server_id == directive.id
            });
            let Some(server) = server.filter(|_| declared) else {
                // Another extension's server, or none at all.
                dropped.push(format!("mcp.{}", directive.id));
                continue;
            };
            if !server.eligible {
                // Declared, but not for this launch's agent: a directive
                // cannot widen the manifest's `agents`. Leaving it out is
                // what already happens.
                if directive.enabled != Some(false) {
                    dropped.push(format!("mcp.{}", directive.id));
                }
                continue;
            }
            if directive.enabled == Some(false) {
                if server.enabled {
                    server.enabled = false;
                    changed = true;
                }
                continue;
            }
            if directive.enabled == Some(true) && !server.enabled {
                server.enabled = true;
                changed = true;
            }
            let env = allowed_env(
                directive.env,
                &format!("mcp.{}.env.", directive.id),
                &mut dropped,
            );
            if !env.is_empty() {
                merge_env(&mut server.env, &env);
                changed = true;
            }
        }
        self.refresh_mcp();

        let mut used: usize = self
            .result
            .instructions
            .iter()
            .map(|instruction| instruction.text.len())
            .sum();
        for (index, mut text) in output.instructions.into_iter().enumerate() {
            strip_route_separator(&mut text);
            if text.is_empty() {
                continue;
            }
            if text.len() > MAX_INSTRUCTION_BYTES
                || used + text.len() > MAX_INSTRUCTIONS_TOTAL_BYTES
            {
                dropped.push(format!("instructions[{index}]"));
                continue;
            }
            used += text.len();
            self.result.instructions.push(ExtensionText {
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
}

/// Runs `session.open.before` over the current participants and merges the
/// result (what `HookChain::session_open_before` returns), including the MCP
/// servers of active extensions that declare some but do not handle the
/// hook.
pub async fn run(chain: &HookChain, input: SessionOpenInput) -> SessionOpenHookResult {
    let run = ChainRun::start(chain, HookEvent::SessionOpenBefore).await;
    let mut merge = SessionMerge::new(&run.set, &input);
    let payload = HookPayload::SessionOpenBefore(input);
    for participant in &run.participants {
        let step = run
            .step(
                chain,
                participant,
                &payload,
                &mut merge.result.deps,
                &mut merge.result.trace,
            )
            .await;
        match step {
            Step::Answered(HookOutput::SessionOpenBefore(output)) => {
                let actions = merge.merge_step(participant, output);
                record(chain, participant, actions, &mut merge.result.trace);
            }
            // `run_participant` only answers with this hook's output; a
            // skipped participant no longer takes part.
            Step::Answered(_) | Step::Skipped => {}
            Step::Failed { message, denies } => {
                if denies {
                    merge.deny(HookDenial {
                        instance: participant.active.instance().clone(),
                        reason: message,
                    });
                }
            }
        }
        if merge.result.deny.is_some() {
            break;
        }
    }
    // A resident start in progress when the chain began that is still not
    // published: its servers cannot be injected.
    for activation in run.unpublished(chain) {
        merge.leave_out(&activation);
    }
    merge.finish()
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
    fn hooks_session_env_later_wins_and_codeg_keys_apply() {
        let a = session_participant("acme.a");
        let b = session_participant("acme.b");
        let mut merge = SessionMerge::default();

        let from_a = merge.merge_step(
            &a,
            SessionOpenOutput {
                env: env(&[
                    ("FOO", "1"),
                    ("CODEG_ACP_HOST_TOOLS", "x"),
                    ("codeg_acp_fs_policy", "y"),
                    // Cannot be set in any process environment.
                    ("BAD=KEY", "z"),
                ]),
                ..SessionOpenOutput::default()
            },
        );
        let from_b = merge.merge_step(
            &b,
            SessionOpenOutput {
                env: env(&[("FOO", "2")]),
                ..SessionOpenOutput::default()
            },
        );

        // `CODEG_` names are kept like any other.
        assert_eq!(
            merge.result.env,
            env(&[
                ("CODEG_ACP_HOST_TOOLS", "x"),
                ("FOO", "2"),
                ("codeg_acp_fs_policy", "y"),
            ])
        );
        assert_eq!(
            from_a,
            [
                HookAction::ChangedLaunch,
                HookAction::Dropped {
                    fields: vec!["env.BAD=KEY".to_owned()],
                },
            ]
        );
        assert_eq!(from_b, [HookAction::ChangedLaunch]);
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
        let mut merge = SessionMerge::new(&set, &session_input("codex"));
        assert_eq!(
            server_ids(&merge.result),
            ["acme.a/sentry", "acme.b/linear"]
        );

        let a = participant(a, HookEvent::SessionOpenBefore);
        let trace = merge.merge_step(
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

        assert_eq!(
            server_ids(&merge.result),
            ["acme.a/sentry", "acme.b/linear"]
        );
        assert_eq!(
            merge.result.mcp[0].env,
            env(&[("CODEG_MCP_TOKEN", "x"), ("REGION", "eu")])
        );
        assert!(merge.result.mcp[1].env.is_empty());
        assert_eq!(
            trace,
            [
                HookAction::ChangedLaunch,
                HookAction::Dropped {
                    fields: vec!["mcp.linear".to_owned()],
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

        let for_claude = SessionMerge::new(&set, &session_input("claude_code"));
        assert_eq!(server_ids(&for_claude.result), ["acme.c/one", "acme.c/two"]);
        let mut merge = SessionMerge::new(&set, &session_input("codex"));
        assert_eq!(
            server_ids(&merge.result),
            ["acme.c/one", "acme.c/two", "acme.d/codex-only"]
        );

        let owner = participant(owner, HookEvent::SessionOpenBefore);
        let trace = merge.merge_step(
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
        assert_eq!(
            server_ids(&merge.result),
            ["acme.c/two", "acme.d/codex-only"]
        );
        assert_eq!(trace, [HookAction::ChangedLaunch]);

        // A server not declared for this agent cannot be switched on.
        let mut merge = for_claude;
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
        let trace = merge.merge_step(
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
        assert_eq!(server_ids(&merge.result), ["acme.c/one", "acme.c/two"]);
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
        let mut merge = SessionMerge::default();
        let output = |instructions: Vec<String>| SessionOpenOutput {
            instructions,
            ..SessionOpenOutput::default()
        };
        let full = "b".repeat(MAX_INSTRUCTION_BYTES);

        // Over 8 KB: dropped; the next one still fits.
        let trace = merge.merge_step(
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
        merge.merge_step(&b, output(vec![full.clone(), full.clone(), full.clone()]));
        // 5 + 3 × 8 KB used: another 8 KB would pass 32 KB.
        let trace = merge.merge_step(&c, output(vec![full.clone(), full]));
        assert_eq!(
            trace,
            [HookAction::Dropped {
                fields: vec!["instructions[0]".to_owned(), "instructions[1]".to_owned()],
            }]
        );
        // Something small still fits.
        merge.merge_step(&d, output(vec!["tiny".to_owned()]));

        let by: Vec<String> = merge
            .result
            .instructions
            .iter()
            .map(|instruction| instruction.instance.to_string())
            .collect();
        assert_eq!(by, ["acme.a", "acme.b", "acme.b", "acme.b", "acme.d"]);
        let total: usize = merge
            .result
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
        let mut merged = SessionMerge::default();
        merged.merge_step(
            &session_participant("acme.a"),
            SessionOpenOutput {
                env: env(&[("FOO", "1")]),
                instructions: vec!["x".to_owned()],
                ..SessionOpenOutput::default()
            },
        );
        merged.merge_step(
            &session_participant("acme.b"),
            SessionOpenOutput {
                env: env(&[("BAR", "1")]),
                deny: Some(Deny {
                    reason: "stop".to_owned(),
                }),
                ..SessionOpenOutput::default()
            },
        );
        let merged = merged.finish();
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

    #[test]
    fn hooks_session_server_switched_off_and_on_again_comes_back_in_place() {
        let owner = extension(
            "acme.c",
            vec![hook(HookEvent::SessionOpenBefore)],
            vec![
                mcp_server("one", McpAgents::All),
                mcp_server("two", McpAgents::All),
            ],
        );
        let set = set_of(vec![owner.clone()]);
        let mut merge = SessionMerge::new(&set, &session_input("codex"));
        let owner = participant(owner, HookEvent::SessionOpenBefore);

        let trace = merge.merge_step(
            &owner,
            SessionOpenOutput {
                mcp: vec![
                    McpDirective {
                        id: "one".to_owned(),
                        enabled: Some(false),
                        env: BTreeMap::new(),
                    },
                    McpDirective {
                        id: "one".to_owned(),
                        enabled: Some(true),
                        env: env(&[("REGION", "eu")]),
                    },
                ],
                ..SessionOpenOutput::default()
            },
        );

        assert_eq!(trace, [HookAction::ChangedLaunch]);
        // Back where the manifest declares it, ahead of `two`.
        assert_eq!(server_ids(&merge.result), ["acme.c/one", "acme.c/two"]);
        assert_eq!(merge.result.mcp[0].env, env(&[("REGION", "eu")]));
    }

    #[tokio::test]
    async fn hooks_session_deny_does_not_depend_on_mcp_owners() {
        let fx = Fixture::new();
        let mcp_only = fx.add(extension(
            "acme.m",
            Vec::new(),
            vec![mcp_server("sentry", McpAgents::All)],
        ));
        let guard = fx.add(extension(
            "acme.g",
            vec![hook(HookEvent::SessionOpenBefore)],
            Vec::new(),
        ));
        fx.runtime(&guard)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "no project" } }));

        let result = fx.chain.session_open_before(session_input("codex")).await;

        assert!(result.is_denied());
        assert!(result.mcp.is_empty());
        // Revoking the MCP-only extension must not void the guard's denial.
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![guard]);
        assert!(!result.deps.contains(&mcp_only));
    }

    #[test]
    fn hooks_session_disabled_owner_is_not_a_dependency() {
        let owner = extension(
            "acme.c",
            vec![hook(HookEvent::SessionOpenBefore)],
            vec![mcp_server("one", McpAgents::All)],
        );
        let other = extension(
            "acme.d",
            Vec::new(),
            vec![mcp_server("two", McpAgents::All)],
        );
        let other_activation = other.activation.clone();
        let set = set_of(vec![owner.clone(), other]);
        let mut merge = SessionMerge::new(&set, &session_input("codex"));
        let owner = participant(owner, HookEvent::SessionOpenBefore);
        merge.merge_step(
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

        let result = merge.finish();
        assert_eq!(server_ids(&result), ["acme.d/two"]);
        // Only the injected server's owner (the chain adds participants
        // itself, in `step`).
        assert_eq!(
            result.deps.iter().cloned().collect::<Vec<_>>(),
            vec![other_activation]
        );
    }
}
