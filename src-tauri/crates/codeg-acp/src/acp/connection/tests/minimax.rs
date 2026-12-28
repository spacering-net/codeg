//! MiniMax Code tests.

use super::*;

fn minimax_tool_call(id: &str, status: &str, raw_input: &str) -> AcpEvent {
    AcpEvent::ToolCall {
        tool_call_id: id.to_string(),
        title: "write".to_string(),
        kind: "edit".to_string(),
        status: status.to_string(),
        content: None,
        raw_input: Some(raw_input.to_string()),
        raw_output: None,
        locations: None,
        meta: None,
        images: None,
    }
}

// Which call a permission request gates, and the wait for it, are tested
// in `dialect::minimax`.

/// The card a MiniMax Code permission request raises, and the approval
/// recorded from its answer, name the call it gates rather than the
/// agent's own `perm_<hex>` id.
#[tokio::test]
async fn a_minimax_code_permission_card_names_the_call_it_gates() {
    use agent_client_protocol::schema::v1::{
        PermissionOption, ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::Channel;

    let (client_end, agent_end) = Channel::duplex();
    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-test".to_string(),
        AgentType::MiniMaxCode,
        None,
        "win".to_string(),
        None,
    )));
    state.write().await.apply_event(&minimax_tool_call(
        "call_7",
        "in_progress",
        r#"{"path":"/outside/w.txt","content":"x\n"}"#,
    ));
    let perms = PendingPermissions::default();

    let agent = tokio::spawn(Agent.builder().connect_with(
        agent_end,
        async |cx: ConnectionTo<Client>| {
            cx.send_request_to(
                Client,
                RequestPermissionRequest::new(
                    SessionId::new("s1"),
                    ToolCallUpdate::new(
                        "perm_4a0b3f1b",
                        ToolCallUpdateFields::new().title("write").raw_input(
                            serde_json::json!({"path": "/outside/w.txt", "content": "x\n"}),
                        ),
                    ),
                    vec![
                        PermissionOption::new(
                            "allow-once",
                            "Allow once",
                            PermissionOptionKind::AllowOnce,
                        ),
                        PermissionOption::new("deny", "Deny", PermissionOptionKind::RejectOnce),
                    ],
                ),
            )
            .block_task()
            .await
        },
    ));

    let client = tokio::spawn({
        let state = Arc::clone(&state);
        let perms = perms.clone();
        Client
            .builder()
            .on_receive_request(
                async move |req: RequestPermissionRequest,
                            responder: Responder<RequestPermissionResponse>,
                            cx: ConnectionTo<Agent>| {
                    handle_permission_request(
                        &cx,
                        &state,
                        &EventEmitter::Noop,
                        &perms,
                        "/tmp",
                        AgentType::MiniMaxCode,
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                },
                on_receive_request!(),
            )
            .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
    });

    let shown = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(id) = perms.lock().await.showing.clone() {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the card is shown");
    assert_eq!(
        state
            .read()
            .await
            .pending_permission
            .as_ref()
            .map(|p| p.tool_call_id.as_str()),
        Some("call_7")
    );

    resolve_permission(
        &perms,
        &state,
        &EventEmitter::Noop,
        shown,
        "allow-once".to_string(),
        PermissionAnswerOrigin::User,
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the agent gets its answer")
        .expect("agent task")
        .expect("a response, not an error");
    client.abort();

    let approvals: Vec<String> = state
        .read()
        .await
        .tool_approvals
        .iter()
        .map(|a| a.tool_call_id.clone())
        .collect();
    assert_eq!(approvals, vec!["call_7".to_string()]);
}

#[test]
fn minimax_code_model_config_preserves_opaque_native_ids() {
    let model = "m:minimax:MiniMax-M2.5:u";
    let options: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([{
        "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": model,
        "options": [{"value": model, "name": "MiniMax M2.5"}]
    }]))
    .unwrap();
    let mapped = map_session_config_options(&options);
    assert!(is_model_config_option(&options[0]));
    assert!(config_option_already_holds(&options[0], model));
    assert_eq!(current_model_id_from_opts(&mapped).as_deref(), Some(model));
    assert_eq!(
        serde_json::to_value(encode_config_option_value(false, model)).unwrap(),
        serde_json::json!({"value": model})
    );
}

/// MiniMax's native ask_user is scoped to the session. Reply with option
/// IDs rather than their display labels so the runtime resumes the pending
/// questionnaire (not a new user prompt).
#[tokio::test]
async fn a_minimax_ask_returns_option_ids_without_a_synthesized_card() {
    let (reply, events, _) = answer_form_elicitation(
        AgentType::MiniMaxCode,
        serde_json::json!({
            "mode": "form",
            "sessionId": "s1",
            // MiniMax's wire shape for one `ask_user` step (header is
            // never sent; every step with options gets an Other field).
            "message": "MiniMax Code needs your input",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "overwrite": {
                        "type": "string",
                        "title": "现有文档都有正文，新版精读如何写入？",
                        "oneOf": [
                            {"const": "replace", "title": "覆盖为新版精读", "description": "先导出备份旧文到本地，再全文替换"},
                            {"const": "append", "title": "保留旧正文，追加在文末"}
                        ]
                    },
                    "overwrite__other": {
                        "type": "string",
                        "title": "现有文档都有正文，新版精读如何写入？ — Other",
                        "description": "Others..."
                    }
                }
            }
        }),
    )
    .await;
    assert_eq!(reply["action"], "accept", "{reply}");
    assert_eq!(reply["content"], serde_json::json!({"overwrite": "replace"}));
    assert!(!events.iter().any(|e| matches!(e, AcpEvent::ToolCall { .. })));
}
