//! Consistency tests over the compiled-in records. The comparisons with
//! codeg-acp's tables (`agent_root_slots`, MCP delivery, provider binding)
//! are in `crates/codeg-acp/tests/catalog_consistency.rs`.

use std::collections::HashSet;

use codeg_protocol::agent::SignInInteraction;
use codeg_protocol::models::agent::BUILTIN_AGENT_TYPES;

use super::*;
use crate::acp::registry::{get_agent_meta, AgentDistribution};

fn kind_record(kind: AgentType) -> &'static AgentRecord {
    record(kind).unwrap_or_else(|| panic!("no catalog record for {kind:?}"))
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// The ACP kinds whose static capabilities pass `check`, in record order.
fn acp_kinds_where(check: impl Fn(&SessionCapabilities) -> bool) -> Vec<AgentType> {
    all()
        .iter()
        .filter(|record| record.protocol == Protocol::Acp && check(&record.static_caps))
        .map(|record| record.kind)
        .collect()
}

#[test]
fn every_builtin_kind_has_exactly_one_record() {
    let records = all();
    for &kind in BUILTIN_AGENT_TYPES {
        let count = records.iter().filter(|record| record.kind == kind).count();
        assert_eq!(count, 1, "{kind:?} has {count} records");
    }
    let kinds: Vec<AgentType> = records.iter().map(|record| record.kind).collect();
    assert_eq!(kinds, BUILTIN_AGENT_TYPES);
}

#[test]
fn custom_agents_have_no_record_and_get_the_generic_caps() {
    let custom = AgentType::custom("goose").expect("a valid custom agent id");
    assert!(record(custom).is_none());
    assert_eq!(static_caps(custom), GENERIC_ACP_CAPS);
    assert_eq!(
        static_caps(AgentType::Pi),
        kind_record(AgentType::Pi).static_caps
    );
}

#[test]
fn the_agents_codeg_drives_itself_are_native() {
    for record in all() {
        let expected = match record.kind {
            AgentType::ClaudeCode => Protocol::NativeClaude,
            AgentType::Codex => Protocol::NativeCodex,
            AgentType::Pi => Protocol::NativePi,
            AgentType::OpenCode => Protocol::NativeOpenCode,
            AgentType::ZCode => Protocol::NativeZCode,
            _ => Protocol::Acp,
        };
        assert_eq!(record.protocol, expected, "{:?}", record.kind);
    }
}

/// `SessionCapabilities` reads a missing or misspelled flag as its least
/// capable value, so each file must write exactly the contract's flags.
#[test]
fn static_caps_files_write_every_flag() {
    for &(file, json) in DATA {
        let raw: serde_json::Value = serde_json::from_str(json).expect("valid JSON");
        let kind = AgentType::from_wire(file).expect("a built-in wire name");
        let parsed = serde_json::to_value(kind_record(kind).static_caps).expect("serializable");
        assert_eq!(parsed, raw["static_caps"], "{file}.json");
    }
}

#[test]
fn versions_parse_and_the_floor_is_at_most_the_tested_version() {
    for record in all() {
        let kind = record.kind;
        let parse = |version: &Option<String>| {
            version.as_deref().map(|text| {
                Version::parse(text)
                    .unwrap_or_else(|| panic!("{kind:?}: version {text:?} doesn't parse"))
            })
        };
        let floor = parse(&record.floor_version);
        let tested = parse(&record.tested_version);
        if let (Some(floor), Some(tested)) = (&floor, &tested) {
            assert!(floor <= tested, "{kind:?}: the floor is above the tested version");
        }
        if record.protocol.is_native() {
            assert!(floor.is_some() && tested.is_some(), "{kind:?}");
        } else {
            assert!(floor.is_none(), "{kind:?}: ACP agents take any version");
        }
    }
    let versions = |kind| {
        let record = kind_record(kind);
        (
            record.floor_version.as_deref(),
            record.tested_version.as_deref(),
        )
    };
    assert_eq!(
        versions(AgentType::ClaudeCode),
        (Some("2.1.280"), Some("2.1.358"))
    );
    assert_eq!(
        versions(AgentType::Codex),
        (Some("0.166.0"), Some("0.180.0"))
    );
    assert_eq!(versions(AgentType::Pi), (Some("1.5.1"), Some("1.12.0")));
    assert_eq!(versions(AgentType::OpenCode), (Some("2.6.6"), Some("2.7.0")));
    assert_eq!(versions(AgentType::ZCode), (Some("0.18.4"), Some("0.18.4")));
}

#[test]
fn versions_order_like_semver() {
    let v = |text: &str| Version::parse(text).unwrap_or_else(|| panic!("{text:?} doesn't parse"));
    assert!(v("2.1.280") < v("2.1.352"));
    assert!(v("1.5.1") < v("1.10.0"));
    assert!(v("0.166.0") < v("0.179.0"));
    assert!(v("1.0.0-rc.1") < v("1.0.0"));
    assert!(v("1.0.0-alpha") < v("1.0.0-alpha.1"));
    assert!(v("1.0.0-2") < v("1.0.0-10"));
    assert!(v("1.0.0-10") < v("1.0.0-alpha"));
    assert!(v("2026.12.15-99da7c2") < v("2026.12.15"));
    assert_eq!(v("1.2.3+build.7"), v("1.2.3"));
    assert_eq!(v("1.2.3-rc.1+exp.sha-5.001"), v("1.2.3-rc.1"));
    for bad in [
        "",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        " 1.2.3",
        "01.2.3",
        "1.02.3",
        "1.2.x",
        "1.2.3-",
        "1.2.3-a..b",
        "1.2.3-01",
        "1.2.3+",
        "1.2.3+a..b",
        "1.2.3+a_b",
        "1.2.3+a+b",
    ] {
        assert!(Version::parse(bad).is_none(), "{bad:?} parsed");
    }
}

#[test]
fn meets_floor_compares_with_the_floor() {
    let claude = kind_record(AgentType::ClaudeCode);
    assert_eq!(claude.meets_floor("2.1.280"), Some(true));
    assert_eq!(claude.meets_floor("2.2.0"), Some(true));
    assert_eq!(claude.meets_floor("2.1.279"), Some(false));
    assert_eq!(claude.meets_floor("2.1.280-beta.1"), Some(false));
    assert_eq!(claude.meets_floor("2.1.352 (Claude Code)"), None);
    assert_eq!(kind_record(AgentType::Gemini).meets_floor("0.1.0"), None);
}

#[test]
fn home_vars_are_variable_names() {
    for record in all() {
        for slot in &record.home_vars {
            assert!(!slot.is_empty(), "{:?}: an empty root", record.kind);
            for var in slot {
                let valid = !var.is_empty()
                    && var
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
                assert!(valid, "{:?}: {var:?}", record.kind);
            }
        }
    }
    for record in all() {
        for var in &record.store_vars {
            let valid = !var.is_empty()
                && var
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            assert!(valid, "{:?}: {var:?}", record.kind);
            assert!(
                !record.home_vars.iter().flatten().any(|home| home == var),
                "{:?}: {var} is a home variable, not a store's",
                record.kind
            );
        }
        // Where one leads in a folder: down into it, for a kind that has such.
        for (var, value) in &record.folder_stores {
            assert!(record.store_vars.contains(var), "{:?}: {var}", record.kind);
            let path = value.strip_prefix(FOLDER_PLACEHOLDER);
            let path = path.map_or(value.as_str(), |path| path.trim_start_matches('/'));
            assert!(
                path.split('/').all(|part| !matches!(part, "" | "." | "..")),
                "{:?}: {value:?}",
                record.kind
            );
            assert!(
                record.account_modes.contains(&AccountMode::SeparateFolder),
                "{:?}",
                record.kind
            );
        }
        // A store sits in a root: a kind without one has none to move.
        assert!(
            record.store_vars.is_empty() || !record.home_vars.is_empty(),
            "{:?}",
            record.kind
        );
    }
    assert_eq!(kind_record(AgentType::Codex).store_vars, ["CODEX_SQLITE_HOME"]);
    let home_var = |kind| kind_record(kind).instance_home_var();
    assert_eq!(home_var(AgentType::Cursor), Some("CURSOR_CONFIG_DIR"));
    assert_eq!(home_var(AgentType::Pi), Some("PI_CODING_AGENT_DIR"));
    assert_eq!(home_var(AgentType::Trae), None);
}

#[test]
fn account_modes_follow_the_home_vars() {
    for record in all() {
        let kind = record.kind;
        let modes = &record.account_modes;
        let unique: HashSet<&AccountMode> = modes.iter().collect();
        assert_eq!(unique.len(), modes.len(), "{kind:?}: a mode is repeated");
        assert!(
            !modes.contains(&AccountMode::SameFolder),
            "{kind:?}: two logins don't fit in one folder"
        );
        if !modes.is_empty() {
            assert!(!record.home_vars.is_empty(), "{kind:?}");
        }
        if modes.contains(&AccountMode::ShareHistory) {
            assert!(
                matches!(record.protocol, Protocol::NativeCodex | Protocol::NativePi),
                "{kind:?}: only Codex and Pi share history"
            );
        }
    }
    // A sign-in kept once for the computer, which no variable moves (CodeBuddy,
    // Cursor), and a variable every subprocess inherits (OpenCode's
    // XDG_DATA_HOME) don't make a separate account.
    for kind in [AgentType::CodeBuddy, AgentType::Cursor, AgentType::OpenCode] {
        assert!(kind_record(kind).account_modes.is_empty(), "{kind:?}");
    }
    for kind in [AgentType::Codex, AgentType::Pi] {
        assert_eq!(
            kind_record(kind).account_modes,
            [AccountMode::SeparateFolder, AccountMode::ShareHistory]
        );
    }
}

#[test]
fn a_vendors_key_goes_in_variables_of_its_own() {
    let kinds: Vec<AgentType> = all()
        .iter()
        .filter(|record| record.own_key.is_some())
        .map(|record| record.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            AgentType::CodeBuddy,
            AgentType::Grok,
            AgentType::Cursor,
            AgentType::Qoder,
            AgentType::Kiro,
            AgentType::Trae,
            AgentType::CommandCode,
        ]
    );
    for record in all() {
        let Some(form) = &record.own_key else {
            continue;
        };
        let names: Vec<&String> = std::iter::once(&form.env).chain(&form.extra).collect();
        let unique: HashSet<&&String> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "{:?}: a name is repeated", record.kind);
        for name in names {
            assert!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "{:?}: {name:?}",
                record.kind
            );
        }
    }
    let code_buddy = own_key(AgentType::CodeBuddy).expect("CodeBuddy takes a key");
    assert_eq!(code_buddy.env, "CODEBUDDY_API_KEY");
    assert_eq!(
        code_buddy.extra,
        strings(&["CODEBUDDY_INTERNET_ENVIRONMENT", "CODEBUDDY_BASE_URL"])
    );
    // Kimi Code asks for its sign-in with a key in the environment, too.
    assert_eq!(own_key(AgentType::KimiCode), None);
}

#[test]
fn what_a_login_command_is_and_what_signs_out_are_told() {
    let kinds = |of: fn(&AgentRecord) -> bool| -> Vec<AgentType> {
        all().iter().filter(|record| of(record)).map(|record| record.kind).collect()
    };
    let whole = kinds(|record| record.login.as_ref().is_some_and(|login| login.whole_app));
    for kind in [
        AgentType::Gemini,
        AgentType::OpenClaw,
        AgentType::Hermes,
        AgentType::CodeBuddy,
        AgentType::DeepSeek,
    ] {
        assert!(whole.contains(&kind), "{kind:?}");
    }
    assert_eq!(whole.len(), 5);
    let without_command = kinds(|record| !record.sign_out_files.is_empty());
    assert_eq!(without_command.len(), 5, "{without_command:?}");
    for record in all() {
        // Only files that are listed as the sign-in's, never one with a
        // provider's keys or settings in it.
        for file in &record.sign_out_files {
            assert!(record.secret_files.contains(file), "{:?}: {file}", record.kind);
            assert!(!file.ends_with(".env") && !file.ends_with("config.json"), "{file}");
        }
        let pattern = record.login.as_ref().and_then(|login| login.code_pattern.as_deref());
        if let Some(pattern) = pattern {
            Regex::new(pattern).unwrap_or_else(|error| panic!("{:?}: {error}", record.kind));
        }
    }
    let root = |kind, home| kind_record(kind).sign_in_root(std::path::Path::new(home));
    assert_eq!(root(AgentType::Gemini, "/work/a/.gemini").to_str(), Some("/work/a"));
    // A folder the user chose may be called like one of the agent's own.
    let kimi = "/work/.kimi-code/credentials";
    assert_eq!(root(AgentType::KimiCode, kimi).to_str(), Some(kimi));
    assert_eq!(root(AgentType::Codex, "/work/.codex").to_str(), Some("/work/.codex"));
    assert_eq!(root(AgentType::Qoder, "/work/.qoder").to_str(), Some("/work/.qoder"));
    assert_eq!(
        kinds(|record| record.session_copy).len(),
        3,
        "Claude Code, Codex and Pi"
    );
    assert_eq!(
        kinds(|record| record.login_beside_settings).len(),
        2,
        "Claude Code and Codex"
    );
}

#[test]
fn only_claude_and_codex_sign_out_by_a_command() {
    for record in all() {
        let logout = record.login.as_ref().map(|login| login.logout_args.clone());
        let expected = match record.kind {
            AgentType::ClaudeCode => strings(&["auth", "logout"]),
            AgentType::Codex => strings(&["logout"]),
            _ => Vec::new(),
        };
        assert_eq!(logout.unwrap_or_default(), expected, "{:?}", record.kind);
    }
}

fn contract_interaction(method: SignInMethod) -> SignInInteraction {
    let url = "https://example.invalid/sign-in".to_string();
    match method {
        SignInMethod::Browser => SignInInteraction::Browser { url },
        SignInMethod::DeviceCode => SignInInteraction::DeviceCode {
            url,
            user_code: "ABCD-EFGH".to_string(),
        },
        SignInMethod::PasteCode => SignInInteraction::PasteCode { url },
        SignInMethod::Terminal => SignInInteraction::Terminal {
            command: "agent login".to_string(),
            url: None,
            user_code: None,
            asks: false,
        },
    }
}

#[test]
fn sign_in_methods_are_contract_interactions() {
    for method in [
        SignInMethod::Browser,
        SignInMethod::DeviceCode,
        SignInMethod::PasteCode,
        SignInMethod::Terminal,
    ] {
        let interaction = serde_json::to_value(contract_interaction(method)).expect("serializable");
        let name = serde_json::to_value(method).expect("serializable");
        assert_eq!(interaction["type"], name);
    }
    for record in all() {
        let kind = record.kind;
        let unique: HashSet<&SignInMethod> = record.sign_in.iter().collect();
        assert_eq!(unique.len(), record.sign_in.len(), "{kind:?}: a method is repeated");
        assert_eq!(
            record.sign_in.contains(&SignInMethod::Terminal),
            record.login.is_some(),
            "{kind:?}: a terminal sign-in needs its command, and only it has one"
        );
        if let Some(login) = &record.login {
            let takes_provider = login.args.iter().any(|arg| arg == PROVIDER_PLACEHOLDER);
            assert_eq!(takes_provider, kind == AgentType::Pi, "{kind:?}");
        }
    }
}

/// The agents that sign in only by a command their docs name.
#[test]
fn terminal_sign_ins_follow_the_agents_docs() {
    for (kind, command, args) in [
        (AgentType::DeepSeek, "deepseek-acp", "--setup"),
        (AgentType::MiniMaxCode, "mcode", "login"),
        (AgentType::OpenClaw, "openclaw", "onboard"),
        (AgentType::Copilot, "copilot", "login"),
        (AgentType::ZCode, "zcode", "login"),
    ] {
        let record = kind_record(kind);
        assert_eq!(record.command, command, "{kind:?}");
        assert_eq!(record.login_args(None, false), Some(strings(&[args])), "{kind:?}");
        assert_eq!(record.sign_in, [SignInMethod::Terminal], "{kind:?}");
    }
    assert_eq!(
        kind_record(AgentType::ZCode).login_args(None, true),
        Some(strings(&["login", "--no-browser"]))
    );
}

#[test]
fn a_record_without_a_login_has_no_terminal_sign_in() {
    let bare: AgentRecord = serde_json::from_str(
        r#"{
            "kind": "cline",
            "protocol": "acp",
            "command": "cline",
            "account_modes": [],
            "static_caps": {},
            "settings_sections": []
        }"#,
    )
    .expect("a minimal record");
    assert_eq!(bare.login_args(None, false), None);
    assert!(bare.sign_in_methods(false).is_empty());
}

#[test]
fn sign_in_offers_remote_clients_no_browser() {
    use SignInMethod::{Browser, DeviceCode, PasteCode, Terminal};

    let claude = kind_record(AgentType::ClaudeCode);
    assert_eq!(claude.sign_in_methods(false), [Browser, PasteCode, Terminal]);
    assert_eq!(claude.sign_in_methods(true), [PasteCode, Terminal]);

    let codex = kind_record(AgentType::Codex);
    assert_eq!(codex.sign_in_methods(false), [Browser, DeviceCode, Terminal]);
    assert_eq!(codex.sign_in_methods(true), [DeviceCode, Terminal]);
    assert_eq!(codex.login_args(None, false), Some(strings(&["login"])));
    assert_eq!(
        codex.login_args(None, true),
        Some(strings(&["login", "--device-auth"]))
    );

    let pi = kind_record(AgentType::Pi);
    assert_eq!(pi.sign_in_methods(true), [Terminal]);
    assert_eq!(
        pi.login_args(Some("anthropic"), false),
        Some(strings(&["auth", "login", "anthropic"]))
    );
    assert_eq!(
        pi.login_args(Some("anthropic"), true),
        Some(strings(&["auth", "login", "anthropic", "--no-browser"]))
    );
    assert_eq!(pi.login_args(None, false), Some(strings(&["auth", "login"])));
    assert_eq!(pi.login_provider_index(), Some(2));
    assert_eq!(codex.login_provider_index(), None);

    assert_eq!(
        kind_record(AgentType::Gemini).login_args(None, false),
        Some(Vec::new())
    );
}

/// `agy login` signs in to the folder the user's own login is in, whatever
/// `GEMINI_HOME` says; `agy acp` takes a folder.
#[test]
fn a_sign_in_that_reads_no_home_variable_is_given_its_folder() {
    let agy = kind_record(AgentType::Antigravity);
    assert_eq!(
        agy.folder_login_args("/work/agy"),
        Some(strings(&["acp", "--login", "--gemini-dir", "/work/agy"]))
    );
    assert_eq!(kind_record(AgentType::Kiro).folder_login_args("/work/kiro"), None);
    for record in all() {
        let Some(args) = record.login.as_ref().map(|login| &login.folder_args) else {
            continue;
        };
        assert!(
            args.is_empty() || args.iter().any(|arg| arg == FOLDER_PLACEHOLDER),
            "{:?}: {args:?}",
            record.kind
        );
    }
}

#[test]
fn settings_sections_are_in_page_order_and_follow_the_record() {
    for record in all() {
        let kind = record.kind;
        let sections = &record.settings_sections;
        assert!(
            sections.windows(2).all(|pair| pair[0] < pair[1]),
            "{kind:?}: sections out of page order or repeated"
        );
        for required in [
            SettingsSection::Sources,
            SettingsSection::Defaults,
            SettingsSection::Advanced,
        ] {
            assert!(sections.contains(&required), "{kind:?}: no {required:?}");
        }
        // Codeg reads the trust records of the CLIs it drives that keep any,
        // and OpenCode and ZCode have none.
        let keeps_trust = record.protocol.is_native()
            && !matches!(kind, AgentType::OpenCode | AgentType::ZCode);
        assert_eq!(sections.contains(&SettingsSection::Trust), keeps_trust, "{kind:?}");
        let caps = &record.static_caps;
        let servers_reach_it = caps.mcp_delivery != McpDelivery::None || caps.reads_own_mcp_config;
        assert_eq!(
            sections.contains(&SettingsSection::Mcp),
            servers_reach_it,
            "{kind:?}"
        );
    }
}

#[test]
fn featured_rows_are_the_natives_then_gemini() {
    let kinds: Vec<AgentType> = featured().iter().map(|record| record.kind).collect();
    assert_eq!(
        kinds,
        [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Pi,
            AgentType::OpenCode,
            AgentType::Gemini
        ]
    );
    let places: HashSet<u8> = all().iter().filter_map(|record| record.featured).collect();
    assert_eq!(places.len(), kinds.len(), "two rows share a place");
}

/// Static capabilities are upper bounds, so a kind without a record leaves
/// every negotiated flag to the handshake.
#[test]
fn the_fallback_leaves_negotiated_flags_open() {
    let caps = GENERIC_ACP_CAPS;
    assert_eq!(caps.fork, ForkSupport::Checkpoint);
    assert_eq!(caps.rewind, RewindSupport::Files);
    assert_eq!(caps.steering, SteeringMode::Inject);
    assert_eq!(
        caps.prompt,
        PromptCapabilities {
            image: true,
            audio: true,
            embedded_context: true
        }
    );
    // No session negotiates these.
    assert!(!caps.reads_own_mcp_config);
    assert!(!caps.resumes_after_background_work);
    assert!(!caps.out_of_turn_activity);
}

#[test]
fn acp_records_differ_from_the_generic_caps_only_in_kind_facts() {
    for record in all().iter().filter(|record| record.protocol == Protocol::Acp) {
        let mut caps = record.static_caps;
        caps.fork = GENERIC_ACP_CAPS.fork;
        caps.rewind = GENERIC_ACP_CAPS.rewind;
        caps.mcp_delivery = GENERIC_ACP_CAPS.mcp_delivery;
        caps.reads_own_mcp_config = GENERIC_ACP_CAPS.reads_own_mcp_config;
        caps.resumes_after_background_work = GENERIC_ACP_CAPS.resumes_after_background_work;
        caps.out_of_turn_activity = GENERIC_ACP_CAPS.out_of_turn_activity;
        caps.steering = GENERIC_ACP_CAPS.steering;
        caps.steering_accepts_attachments = GENERIC_ACP_CAPS.steering_accepts_attachments;
        assert_eq!(caps, GENERIC_ACP_CAPS, "{:?}", record.kind);
    }
    // One that reads a message sent during a turn only after it takes none
    // into the turn, attachments or not.
    for takes_none in [
        acp_kinds_where(|caps| caps.steering == SteeringMode::Queue),
        acp_kinds_where(|caps| !caps.steering_accepts_attachments),
    ] {
        assert_eq!(takes_none, [AgentType::Cline]);
    }
    // Fork points are honoured per kind (`acp::fork::resolve_fork_point`, or
    // the dialect's own), and so is a rewind (the handshake gate in
    // `acp::connection`, or the dialect's own way: Kimi Code's `/undo`,
    // Grok's `_x.ai/rewind/execute`).
    assert_eq!(
        acp_kinds_where(|caps| caps.fork == ForkSupport::Checkpoint),
        [AgentType::Grok, AgentType::DeepSeek, AgentType::Antigravity]
    );
    assert_eq!(
        acp_kinds_where(|caps| caps.rewind != RewindSupport::None),
        [AgentType::KimiCode, AgentType::Grok, AgentType::DeepSeek]
    );
    assert_eq!(
        acp_kinds_where(|caps| caps.out_of_turn_activity),
        [AgentType::Grok, AgentType::Antigravity, AgentType::Copilot]
    );
}

#[test]
fn native_caps_name_their_own_mcp_routes() {
    for record in all().iter().filter(|record| record.protocol.is_native()) {
        let (kind, caps) = (record.kind, record.static_caps);
        assert_eq!(caps.fork, ForkSupport::Checkpoint, "{kind:?}");
        assert_eq!(caps.steering, SteeringMode::Inject, "{kind:?}");
        assert!(caps.rewind >= RewindSupport::Conversation, "{kind:?}");
        // ZCode is sent the servers Codeg keeps for it.
        assert_eq!(caps.reads_own_mcp_config, kind != AgentType::ZCode, "{kind:?}");
        assert!(caps.out_of_turn_activity, "{kind:?}");
    }
    let caps = |kind| kind_record(kind).static_caps;
    assert_eq!(caps(AgentType::ClaudeCode).rewind, RewindSupport::Files);
    assert_eq!(caps(AgentType::OpenCode).rewind, RewindSupport::Files);
    assert_eq!(caps(AgentType::ZCode).rewind, RewindSupport::Files);
    assert_eq!(caps(AgentType::Codex).mcp_delivery, McpDelivery::Wire);
    assert_eq!(caps(AgentType::OpenCode).mcp_delivery, McpDelivery::Wire);
    assert_eq!(caps(AgentType::ZCode).mcp_delivery, McpDelivery::Wire);
    assert_eq!(caps(AgentType::Pi).mcp_delivery, McpDelivery::Extension);
}

/// The records repeat what `acp::registry` pins of an agent that Codeg doesn't
/// install by itself; this keeps them in step.
#[test]
fn records_follow_the_registry() {
    for record in all() {
        let kind = record.kind;
        let meta = get_agent_meta(kind);
        if matches!(meta.distribution, AgentDistribution::Native { .. }) {
            assert!(record.protocol.is_native(), "{kind:?}");
            continue;
        }
        if record.protocol == Protocol::Acp {
            assert_eq!(
                record.tested_version.as_deref(),
                meta.registry_version(),
                "{kind:?}: tested version"
            );
        }
        match &meta.distribution {
            AgentDistribution::Npx {
                version,
                package,
                cmd,
                node_required,
                ..
            } => {
                assert_eq!(record.command, *cmd, "{kind:?}");
                let unversioned = package
                    .strip_suffix(format!("@{version}").as_str())
                    .unwrap_or_else(|| panic!("{kind:?}: {package} isn't pinned at {version}"));
                let expected = InstallRoute::Npm {
                    package: unversioned.to_string(),
                    min_node: node_required.map(str::to_owned),
                    musl_only: false,
                };
                assert_eq!(record.install, [expected], "{kind:?}");
                assert_eq!(record.update_command, None, "{kind:?}: Codeg updates it");
            }
            AgentDistribution::Binary { cmd, platforms, .. } => {
                assert_eq!(record.command, *cmd, "{kind:?}");
                let [InstallRoute::BinaryRelease { source }] = record.install.as_slice() else {
                    panic!("{kind:?}: expected one binary release route");
                };
                assert!(!platforms.is_empty(), "{kind:?}");
                for platform in platforms.iter() {
                    assert!(
                        platform.url.starts_with(source.as_str()),
                        "{kind:?}: {} is not under {source}",
                        platform.url
                    );
                }
            }
            AgentDistribution::System {
                cmd,
                install_url,
                update_args,
                ..
            } => {
                assert_eq!(record.command, *cmd, "{kind:?}");
                let expected = InstallRoute::Vendor {
                    url: install_url.to_string(),
                };
                assert_eq!(record.install, [expected], "{kind:?}");
                assert_eq!(
                    record.update_command,
                    update_args.map(|args| format!("{cmd} {}", args.join(" "))),
                    "{kind:?}: the vendor's updater"
                );
            }
            AgentDistribution::Uvx { .. } => {
                panic!("{kind:?}: the catalog has no uvx route")
            }
            AgentDistribution::Native { .. } => unreachable!("passed over above"),
        }
    }
}

#[test]
fn claude_code_entrypoints() {
    let claude = kind_record(AgentType::ClaudeCode);
    let own = claude.own_entrypoints.as_ref().expect("Claude Code's list");
    assert_eq!(own.names.len(), 29);
    let unique: HashSet<&String> = own.names.iter().collect();
    assert_eq!(unique.len(), 29, "a name is repeated");
    for value in [
        "cli",
        "bench",
        "local_agent",
        "claude_in_slack",
        "ssh-remote",
        "remote_mobile",
        "sdk-py",
        "sdk-anything",
        "remote-next",
        "claude-next",
        "claude_next",
        "local-next",
    ] {
        assert!(claude.is_own_entrypoint(value), "{value:?}");
    }
    for value in ["codeg", "", "my-cli", "acme_remote", "CLI", "bench2"] {
        assert!(!claude.is_own_entrypoint(value), "{value:?}");
    }
    for record in all().iter().filter(|record| record.kind != AgentType::ClaudeCode) {
        assert!(record.own_entrypoints.is_none(), "{:?}", record.kind);
    }
}

#[test]
fn codex_config_overrides_take_only_the_listed_keys() {
    let codex = kind_record(AgentType::Codex);
    assert_eq!(codex.config_override_keys.len(), 10);
    for key in [
        "thread_unload_delay_secs",
        "cli_auth_credentials_store",
        "model",
        "model_provider",
        "model_providers.acme",
        "model_providers.acme.base_url",
        "openai_base_url",
        "chatgpt_base_url",
        "forced_login_method",
        "model_catalog_json",
        "marketplaces.local",
    ] {
        assert!(codex.allows_config_override(key), "{key:?}");
    }
    for key in [
        "sandbox_mode",
        "model_providers",
        "model_providers.",
        "model_providersx.acme",
        "model_provider.acme",
        "marketplaces",
    ] {
        assert!(!codex.allows_config_override(key), "{key:?}");
    }
    for record in all().iter().filter(|record| record.kind != AgentType::Codex) {
        assert!(record.config_override_keys.is_empty(), "{:?}", record.kind);
    }
}

/// §5A: the shadow layout is exactly the design's lists, `auth.json` is
/// never shared, and patterns appear only where §5A has one.
#[test]
fn the_codex_shadow_layout_never_shares_the_login() {
    use crate::agents::shadow_home::is_shared;

    let layout = kind_record(AgentType::Codex)
        .shadow_layout
        .as_ref()
        .expect("Codex has a shadow layout");
    assert_eq!(
        layout.shared_dirs,
        strings(&[
            "sessions",
            "archived_sessions",
            "rollout-migrations",
            "thread-writer-locks",
            "shell_snapshots",
            "worktrees",
            "skills",
            "plugins",
            "prompts",
            "rules",
            "hooks",
            "themes",
            "automations",
            "mcp-oauth-locks",
            // X10: inside the private `.tmp`.
            ".tmp/bundled-marketplaces",
        ])
    );
    assert_eq!(
        layout.shared_files,
        strings(&[
            "config.toml",
            // Named by config.toml, relative to the home.
            "codeg-model-catalog.json",
            "AGENTS*.md",
            "history.jsonl",
            "session_index.jsonl",
            "session_index.jsonl.lock",
            ".credentials.json",
        ])
    );
    assert_eq!(
        layout.lock_dirs,
        strings(&["thread-writer-locks", "mcp-oauth-locks"])
    );
    let globs: Vec<&String> = layout
        .shared_files
        .iter()
        .chain(&layout.shared_dirs)
        .filter(|entry| entry.contains('*'))
        .collect();
    assert_eq!(globs, ["AGENTS*.md"]);
    for login in ["auth.json", "auth.lock", "./auth.json", "AGENTS.json"] {
        assert!(!is_shared(layout, login), "{login}");
    }
    for record in all().iter().filter(|record| record.kind != AgentType::Codex) {
        assert!(record.shadow_layout.is_none(), "{:?}", record.kind);
    }
    // Deleting an account takes its login with it, and only that: a plain
    // name at the top of the home, never one that is shared.
    for (kind, login) in [
        (AgentType::ClaudeCode, ".credentials.json"),
        (AgentType::Codex, "auth.json"),
        (AgentType::Pi, "auth.json"),
    ] {
        assert_eq!(kind_record(kind).login_files, strings(&[login]), "{kind:?}");
    }
    for record in all() {
        assert!(
            record.login_files.is_empty() || record.secret_files.is_empty(),
            "{:?}",
            record.kind
        );
        for file in &record.secret_files {
            let plain = |part: &str| !matches!(part, "" | "." | "..") && !part.contains('\\');
            assert!(file.split('/').all(plain), "{:?}: {file}", record.kind);
        }
        for file in &record.login_files {
            assert!(
                !file.is_empty() && !file.contains(['/', '\\']) && file != "..",
                "{:?}: {file}",
                record.kind
            );
            if let Some(layout) = &record.shadow_layout {
                assert!(!is_shared(layout, file), "{file} is shared");
            }
        }
    }
}

/// Beside the modes, which it overrules.
#[test]
fn an_option_that_has_the_agent_ask_nothing_is_full_access_in_every_mode() {
    let record: AgentRecord = {
        let mut json: serde_json::Value = serde_json::from_str(DATA[0].1).unwrap();
        json["permission_modes"] = serde_json::json!([["plan", "ask"]]);
        json["full_access_option"] = serde_json::json!("allow_all");
        serde_json::from_value(json).unwrap()
    };
    let level = |mode, value: Option<&str>| {
        let set = value.map(|value| ("allow_all".to_owned(), value.to_owned()));
        record.level_in(mode, &set.into_iter().collect())
    };
    assert_eq!(level(Some("plan"), None), Some(PermissionLevel::Ask));
    assert_eq!(level(None, None), None);
    for (on, off) in [("on", "off"), ("true", "false")] {
        assert_eq!(level(Some("plan"), Some(on)), Some(PermissionLevel::Full));
        assert_eq!(level(None, Some(on)), Some(PermissionLevel::Full));
        assert_eq!(level(Some("plan"), Some(off)), Some(PermissionLevel::Ask));
    }
    assert_eq!(level(Some("plan"), Some("auto")), Some(PermissionLevel::Auto));

    let copilot = kind_record(AgentType::Copilot);
    assert_eq!(copilot.full_access_option.as_deref(), Some("allow_all"));
}

#[test]
fn pi_quota_patterns_compile_and_classify() {
    let pi = kind_record(AgentType::Pi);
    assert_eq!(pi.limit_patterns.len(), 14);
    assert_eq!(pi.limit_matchers.len(), 14);
    let classify = |message: &str| {
        pi.limit_pattern_for(message)
            .map(|pattern| (pattern.kind, pattern.model_scoped))
    };
    let window = Some((LimitKind::Window, false));
    let credits = Some((LimitKind::Credits, false));
    assert_eq!(classify(r#"429 {"error":{"type":"GoUsageLimitError"}}"#), window);
    assert_eq!(classify("OpenAI API error (429): insufficient_quota"), credits);
    assert_eq!(classify("QUOTA EXCEEDED for this key"), window);
    assert_eq!(classify(r#"429 {"error":{"code": "1308","msg":"x"}}"#), window);
    assert_eq!(classify(r#"429 {"error":{"code":1308}}"#), window);
    assert_eq!(classify(r#"429 {"error":{"code":13080}}"#), None);
    assert_eq!(classify("You have reached your monthly allowance."), window);
    assert_eq!(
        classify("429 rate limit exceeded: gemini-3-pro is not available on the Google AI Ultra plan"),
        Some((LimitKind::NotEntitled, true))
    );
    assert_eq!(classify("429 Too Many Requests: rate limit, retry in 2s"), None);
    for record in all().iter().filter(|record| record.kind != AgentType::Pi) {
        assert!(record.limit_patterns.is_empty(), "{:?}", record.kind);
    }
}

/// A conversation keeps its level when another agent goes on with it, so a
/// level must be right both ways: no less runs unasked in the mode than the
/// level says (it is left) and no more (it is entered). What only half fits
/// stays out and leaves the choice to the user:
///
/// - Kimi Code's `default` writes unasked in a git work tree and asks
///   elsewhere; its `yolo` and ZCode's `guarded` run nearly every command
///   unjudged and ask for the dangerous ones;
/// - in Claude Code's `plan` a classifier lets commands through, CodeBuddy's
///   keeps what the mode before it allowed;
/// - Kimi Code's and TRAE's `plan` do ask, but no working mode of theirs asks
///   for everything, and a conversation must not end up planning for want of
///   one;
/// - OpenCode's, Cline's, DeepSeek's, Grok's, Cursor's and Kiro's modes say
///   what the agent works on, and its settings or launch flags what it asks
///   for; Hermes' are about edits alone, whichever commands run;
/// - Antigravity's Turbo setting launches it with a flag that has every mode
///   ask for nothing.
#[test]
fn permission_modes_by_what_runs_unasked() {
    let table: String = all()
        .iter()
        .flat_map(|record| {
            let kind = record.kind.as_wire();
            let listed = record.permission_modes.iter();
            listed.map(move |(mode, level)| format!("{kind} {mode}: {level:?}\n"))
        })
        .collect();
    let expected = "\
claude_code default: Ask
claude_code dontAsk: Ask
claude_code acceptEdits: Edits
claude_code auto: Auto
claude_code bypassPermissions: Full
codex read-only: Ask
codex auto: Auto
codex auto-review: Auto
codex full-access: Full
gemini default: Ask
gemini plan: Ask
gemini autoEdit: Edits
gemini yolo: Full
code_buddy default: Ask
code_buddy dontAsk: Ask
code_buddy acceptEdits: Edits
code_buddy auto: Auto
code_buddy bypassPermissions: Full
code_buddy fullAccess: Full
kimi_code auto: Full
qoder default: Ask
qoder dontAsk: Ask
qoder acceptEdits: Edits
qoder auto: Auto
qoder yolo: Full
zcode build: Ask
zcode yolo: Full
trae default: Auto
trae auto: Auto
trae bypass_permissions: Full
command_code default: Ask
command_code plan: Ask
command_code dont-ask: Ask
command_code auto-accept: Edits
command_code bypass: Full
copilot https://agentclientprotocol.com/protocol/session-modes#agent: Ask
copilot https://agentclientprotocol.com/protocol/session-modes#plan: Ask
copilot https://agentclientprotocol.com/protocol/session-modes#autopilot: Full
";
    assert_eq!(table, expected);
}

/// Every mode of every agent, and one nobody can place, against every agent
/// that may go on: it gets the most it has within the level, never more.
#[test]
fn no_agent_gets_more_than_the_mode_before_it_had() {
    for left in all() {
        let listed = left.permission_modes.iter().map(|(mode, _)| mode.as_str());
        for mode in listed.chain(["profile:unplaced"]) {
            let level = left.permission_level(mode);
            let level = level.unwrap_or(PermissionLevel::Ask);
            for next in all() {
                let within = next.permission_modes.iter().map(|(_, is)| *is);
                let most = within.filter(|is| *is <= level).max();
                let given = next.mode_within(level);
                assert_eq!(
                    given.and_then(|mode| next.permission_level(mode)),
                    most,
                    "{:?} in {mode}, then {:?} in {given:?}",
                    left.kind,
                    next.kind
                );
            }
        }
    }
}

#[test]
fn a_mode_is_listed_once_and_nothing_leads_into_planning() {
    use PermissionLevel::{Ask, Auto, Edits, Full};
    for record in all() {
        let modes = &record.permission_modes;
        let ids: HashSet<&str> = modes.iter().map(|(mode, _)| mode.as_str()).collect();
        assert_eq!(ids.len(), modes.len(), "{:?}", record.kind);
        for level in [Ask, Edits, Auto, Full] {
            let given = record.mode_within(level).unwrap_or_default();
            // Copilot's modes are the protocol's addresses.
            assert!(!given.ends_with("plan"), "{:?}", record.kind);
        }
    }
}

#[test]
fn a_call_waits_a_little_less_than_the_agent_does() {
    let wait = |kind, version| tool_call_wait(kind, version).as_secs();
    assert_eq!(wait(AgentType::Hermes, None), 25);
    assert_eq!(wait(AgentType::Cursor, None), 55);
    assert_eq!(wait(AgentType::Antigravity, None), 175);
    assert_eq!(wait(AgentType::Copilot, None), 1795);
    assert_eq!(wait(AgentType::ClaudeCode, None), 86395);
    // What nobody knows is taken for the shortest.
    assert_eq!(wait(AgentType::CommandCode, None), 25);
    assert_eq!(wait(AgentType::Custom("some-agent"), Some("1.0.0")), 25);
    // A limit that came with a version is that version's.
    assert_eq!(wait(AgentType::Kiro, Some("3.12.0")), 86395);
    for version in [None, Some("3.11.9"), Some("unknown")] {
        assert_eq!(wait(AgentType::Kiro, version), 25, "{version:?}");
    }
    for record in all() {
        let Some(limit) = &record.tool_call_limit else {
            continue;
        };
        assert!(limit.secs > CALL_LIMIT_MARGIN.as_secs(), "{:?}", record.kind);
        let since = limit.since.as_deref();
        assert!(since.is_none_or(|since| Version::parse(since).is_some()), "{:?}", record.kind);
    }
}

#[test]
fn who_asks_with_a_tool_of_its_own() {
    assert!(asks_by_itself(AgentType::ClaudeCode));
    assert!(asks_by_itself(AgentType::Grok));
    for kind in [AgentType::Codex, AgentType::Pi, AgentType::Hermes, AgentType::Custom("x")] {
        assert!(!asks_by_itself(kind), "{kind:?}");
    }
}
