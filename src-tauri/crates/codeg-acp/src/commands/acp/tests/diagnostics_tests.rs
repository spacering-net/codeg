//! Environment diagnostics tests.

use super::*;

fn base_inputs() -> DiagInputs {
    DiagInputs {
        node: CmdProbe {
            path: Some("/usr/bin/node".to_string()),
            version: Some("v20.11.1".to_string()),
        },
        npm: CmdProbe {
            path: Some("/usr/bin/npm".to_string()),
            version: Some("10.2.4".to_string()),
        },
        ..Default::default()
    }
}

fn agent_installed_unresolved() -> AgentDiag {
    AgentDiag {
        name: "Gemini CLI".to_string(),
        cmd: "gemini".to_string(),
        distribution: "npx",
        db_version: Some("1.1.2".to_string()),
        ..Default::default()
    }
}

#[test]
fn redact_only_masks_secretish_keys() {
    assert_eq!(redact_secret("NVM_DIR", "/home/u/.nvm"), "/home/u/.nvm");
    assert_eq!(redact_secret("SHELL", "/bin/zsh"), "/bin/zsh");
    // secret-ish key → masked, and multibyte-safe (no panic / no split).
    let masked = redact_secret("XAI_API_KEY", "sk-测试secret-1234567890");
    assert!(masked.contains('•'));
    assert!(!masked.contains("secret"));
    assert_eq!(redact_secret("MY_TOKEN", "abcd"), "••••");
}

#[test]
fn verdict_node_missing() {
    let inp = DiagInputs::default();
    assert_eq!(compute_verdict(&inp).code, "node_missing");
}

#[test]
fn verdict_ok_without_agent() {
    assert_eq!(compute_verdict(&base_inputs()).code, "ok");
}

#[test]
fn verdict_user_prefix_not_on_path() {
    let mut inp = base_inputs();
    let mut a = agent_installed_unresolved();
    a.user_prefix_bin = Some("/home/u/.codeg/npm-global/bin/gemini".to_string());
    inp.agent = Some(a);
    let v = compute_verdict(&inp);
    assert_eq!(v.code, "user_prefix_not_on_path");
    assert_eq!(v.level, DiagLevel::Fail);
}

#[test]
fn verdict_homebrew_bin_not_on_path() {
    let mut inp = base_inputs();
    let mut a = agent_installed_unresolved();
    a.homebrew_bin = Some("/opt/homebrew/bin/gemini".to_string());
    inp.agent = Some(a);
    assert_eq!(compute_verdict(&inp).code, "homebrew_bin_not_on_path");
}

#[test]
fn verdict_terminal_only_path() {
    let mut inp = base_inputs();
    let mut a = agent_installed_unresolved();
    a.detected_version = Some("1.1.2".to_string());
    inp.agent = Some(a);
    inp.terminal.cmd_resolved =
        Some("/Users/u/.nvm/versions/node/v20/bin/gemini".to_string());
    assert_eq!(compute_verdict(&inp).code, "terminal_only_path");
}

#[test]
fn verdict_terminal_only_path_without_npm_evidence() {
    let mut inp = base_inputs();
    inp.agent = Some(AgentDiag {
        name: "Hermes Agent".to_string(),
        cmd: "hermes".to_string(),
        distribution: "npx",
        ..Default::default()
    });
    inp.terminal.cmd_resolved = Some("/Users/u/.local/bin/hermes".to_string());
    let v = compute_verdict(&inp);
    assert_eq!(v.code, "terminal_only_path");
    assert_eq!(v.level, DiagLevel::Fail);
}

// That no-record check sits after the Node checks, so Node problems are
// still reported first, as for every npx agent.
#[test]
fn verdict_node_missing_outranks_terminal_only_path() {
    let mut inp = DiagInputs {
        agent: Some(AgentDiag {
            name: "Hermes Agent".to_string(),
            cmd: "hermes".to_string(),
            distribution: "npx",
            ..Default::default()
        }),
        ..Default::default()
    };
    inp.terminal.cmd_resolved = Some("/Users/u/.local/bin/hermes".to_string());
    assert_eq!(compute_verdict(&inp).code, "node_missing");
}

#[test]
fn verdict_node_too_old() {
    let mut inp = base_inputs();
    inp.node.version = Some("v18.19.0".to_string());
    let mut a = agent_installed_unresolved();
    a.node_required = Some("20.0.0".to_string());
    a.resolve_npx = Some("/x/gemini".to_string()); // resolves, but node too old
    inp.agent = Some(a);
    assert_eq!(compute_verdict(&inp).code, "node_too_old");
}

// The floor is a full version, and diagnostics must read it the way the
// launch preflight does: for an agent that needs 20.3.0,
// a Node 20.2 that resolves the command is still too old.
#[test]
fn verdict_node_too_old_within_the_required_major() {
    let mut inp = base_inputs();
    inp.node.version = Some("v20.2.0".to_string());
    let mut a = agent_installed_unresolved();
    a.node_required = Some("20.3.0".to_string());
    a.resolve_npx = Some("/x/gemini".to_string());
    inp.agent = Some(a);
    assert_eq!(compute_verdict(&inp).code, "node_too_old");

    inp.node.version = Some("v20.3.0".to_string());
    assert_eq!(compute_verdict(&inp).code, "ok");
}

#[test]
fn node_requirement_compares_whole_versions() {
    assert_eq!(node_meets_requirement("v20.2.0", "20.3.0"), Some(false));
    assert_eq!(node_meets_requirement("v20.3.0", "20.3.0"), Some(true));
    assert_eq!(node_meets_requirement("v20.19.1", "20.3.0"), Some(true));
    assert_eq!(node_meets_requirement("v22.18.0", "22.19.0"), Some(false));
    assert_eq!(node_meets_requirement("v24.0.0", "22.19.0"), Some(true));
    assert_eq!(
        node_meets_requirement("v22.0.0-nightly", "22.0.0"),
        Some(true)
    );
    // A version without its patch still compares by major.
    assert_eq!(node_meets_requirement("v20", "20.3.0"), Some(true));
    assert_eq!(node_meets_requirement("v18", "20.3.0"), Some(false));
    assert_eq!(node_meets_requirement("unknown", "20.3.0"), None);
}

#[test]
fn verdict_ok_when_resolved() {
    let mut inp = base_inputs();
    let mut a = agent_installed_unresolved();
    a.resolve_npx = Some("/usr/local/bin/gemini".to_string());
    inp.agent = Some(a);
    assert_eq!(compute_verdict(&inp).code, "ok");
}

#[test]
fn verdict_not_installed_when_nothing_recorded() {
    let mut inp = base_inputs();
    inp.agent = Some(AgentDiag {
        cmd: "gemini".to_string(),
        distribution: "npx",
        ..Default::default()
    });
    assert_eq!(compute_verdict(&inp).code, "not_installed");
}

#[test]
fn verdict_binary_launchable_ignores_node() {
    // Binary agents (e.g. Cursor) do not need Node; a launchable cached/system
    // binary must read "ok" even with no node/npm on PATH — regression guard
    // against the npx model being applied to every distribution.
    // node & npm absent
    let inp = DiagInputs {
        agent: Some(AgentDiag {
            name: "Cursor".to_string(),
            cmd: "cursor-agent".to_string(),
            distribution: "binary",
            launchable: Some("/Users/u/.local/bin/cursor-agent".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(compute_verdict(&inp).code, "ok");
}

#[test]
fn verdict_binary_recorded_but_unresolved() {
    let inp = DiagInputs {
        agent: Some(AgentDiag {
            cmd: "cursor-agent".to_string(),
            distribution: "binary",
            db_version: Some("2026.07.16".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(compute_verdict(&inp).code, "installed_but_unresolved");
}

#[test]
fn verdict_uvx_launchable_ok_else_not_installed() {
    let ok = DiagInputs {
        agent: Some(AgentDiag {
            cmd: "hermes".to_string(),
            distribution: "uvx",
            launchable: Some("/Users/u/.local/bin/uvx".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(compute_verdict(&ok).code, "ok");

    let missing = DiagInputs {
        agent: Some(AgentDiag {
            cmd: "hermes".to_string(),
            distribution: "uvx",
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(compute_verdict(&missing).code, "not_installed");
}

#[test]
fn a_native_agent_is_judged_by_the_copy_a_launch_runs() {
    let native = |launchable: Option<&str>| DiagInputs {
        agent: Some(AgentDiag {
            name: "Claude Code".to_string(),
            cmd: "claude".to_string(),
            distribution: "native",
            launchable: launchable.map(str::to_string),
            detected_version: launchable.map(|_| "2.1.300".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let used = native(Some("/Users/u/.local/bin/claude"));
    // Neither Node nor npm is needed.
    assert_eq!(compute_verdict(&used).code, "ok");
    let report = build_report(&used, "FIXED-TS".to_string(), Some(AgentType::ClaudeCode), None);
    assert!(report.plain_text.contains("/Users/u/.local/bin/claude"));
    assert!(report.plain_text.contains("2.1.300"));
    assert!(!report.plain_text.contains("npm list -g"));
    assert_eq!(compute_verdict(&native(None)).code, "not_installed");
}

/// ZCode is an app: npm and the Node on PATH don't matter, the one its program
/// would be run with does.
#[test]
fn zcode_is_judged_by_its_app_and_the_node_that_runs_it() {
    const APP: &str = "/Applications/ZCode.app/Contents/Resources/glm/zcode.cjs";
    let zcode = |runs_on| DiagInputs {
        agent: Some(AgentDiag {
            name: "ZCode".to_string(),
            cmd: "zcode".to_string(),
            distribution: "system",
            launchable: Some(APP.to_string()),
            detected_version: Some("0.18.4".to_string()),
            runs_on: Some(runs_on),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ready = zcode(Ok("/opt/node/bin/node".to_string()));
    assert_eq!(compute_verdict(&ready).code, "ok");
    let report = build_report(&ready, "FIXED-TS".to_string(), Some(AgentType::ZCode), None);
    for shown in [APP, "0.18.4", "/opt/node/bin/node"] {
        assert!(report.plain_text.contains(shown), "{shown}");
    }

    let too_old = zcode(Err(("node_too_old", "needs Node.js 22.16".to_string())));
    let verdict = compute_verdict(&too_old);
    assert_eq!((verdict.code.as_str(), verdict.level), ("node_too_old", DiagLevel::Fail));
    let report = build_report(&too_old, "FIXED-TS".to_string(), Some(AgentType::ZCode), None);
    assert!(report.plain_text.contains("needs Node.js 22.16"));
}

#[test]
fn build_report_is_deterministic_and_includes_plain_text() {
    let inp = base_inputs();
    let r = build_report(&inp, "FIXED-TS".to_string(), None, None);
    assert_eq!(r.generated_at, "FIXED-TS");
    assert!(r.plain_text.contains("Codeg environment diagnostics"));
    assert!(r.plain_text.contains("verdict [ok]"));
    assert!(!r.sections.is_empty());
}

/// Asked from a conversation, the report starts with it; what else it says is
/// what the settings page's says.
#[test]
fn a_conversations_report_adds_one_section() {
    let inp = base_inputs();
    let plain = build_report(&inp, "FIXED-TS".to_string(), None, None);
    let conversation = DiagSection {
        title: "This conversation".to_string(),
        checks: vec![diag_check("errors", "one\ntwo", DiagLevel::Info, None)],
    };
    let asked = build_report(&inp, "FIXED-TS".to_string(), None, Some(conversation));

    let titles = |report: &AgentDiagnosticsReport| -> Vec<String> {
        report.sections.iter().map(|section| section.title.clone()).collect()
    };
    assert_eq!(titles(&asked)[0], "This conversation");
    assert_eq!(titles(&asked)[1..], titles(&plain));
    assert!(!plain.plain_text.contains("This conversation"));
    let block = "\n## This conversation\n  [--  ] errors: one\n        two\n";
    assert_eq!(asked.plain_text.replace(block, ""), plain.plain_text);
}
