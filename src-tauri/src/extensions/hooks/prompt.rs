//! `prompt.before` (extensions plan §7.3): the merge rule and field
//! whitelist.
//!
//! Owner after wave 0: H.
//!
//! - `replace`: the next participant sees the replaced text; the last
//!   replacement wins.
//! - `removeAttachments`: only ids present in the input; attachments can
//!   never be added.
//! - `append`: visible ones become text after the prompt; hidden ones go to
//!   the extension's context frame, at most 32 KB per extension.
//! - Text an extension produces is cleaned of the route separator
//!   (`strip_route_separator`) so only Codeg can write frames.
//! - `deny`: stops the chain; nothing was changed yet, so nothing to undo.

use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::{
    ExtensionText, HookAction, HookDenial, HookPayload, PromptBeforeInput, PromptBeforeOutput,
    PromptHookResult, MAX_EXTENSION_CONTEXT_BYTES,
};
use codeg_extension::protocol::HookOutput;

use super::chain::{record, strip_route_separator, ChainRun, Participant, Step};
use super::HookChain;

/// What the seam's join may add between two hidden texts of one extension
/// (`"\n\n"`), counted against [`MAX_EXTENSION_CONTEXT_BYTES`] so the joined
/// frame body stays within it.
const HIDDEN_APPEND_SEPARATOR_BYTES: usize = 2;

/// Records `denial`: the send does not happen and nothing was changed.
fn deny_send(result: &mut PromptHookResult, denial: HookDenial) {
    result.replace_text = None;
    result.removed_attachments.clear();
    result.visible_appends.clear();
    result.hidden_appends.clear();
    result.deny = Some(denial);
}

/// Runs `prompt.before` and merges the result.
pub async fn run(chain: &HookChain, input: PromptBeforeInput) -> PromptHookResult {
    let run = ChainRun::start(chain, HookEvent::PromptBefore).await;
    let mut result = PromptHookResult::default();
    let original_order: Vec<String> = input
        .attachments
        .iter()
        .map(|attachment| attachment.id.clone())
        .collect();
    let mut input = input;
    for participant in &run.participants {
        // Each participant sees the text and attachments the previous ones
        // left.
        let payload = HookPayload::PromptBefore(input.clone());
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
            Step::Answered(HookOutput::PromptBefore(output)) => {
                let actions = merge_step(&mut result, &mut input, participant, output);
                record(chain, participant, actions, &mut result.trace);
            }
            // `run_participant` only answers with this hook's output; a
            // skipped participant no longer takes part.
            Step::Answered(_) | Step::Skipped => {}
            Step::Failed { message, denies } => {
                if denies {
                    deny_send(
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
            return result;
        }
    }
    // Participants remove in their own turn; the result lists the ids in
    // the order the attachments came in.
    result.removed_attachments.sort_by_key(|id| {
        original_order
            .iter()
            .position(|original| original == id)
            .unwrap_or(usize::MAX)
    });
    result
}

/// Folds one participant's answer into `result` and updates `input` for the
/// next participant (its text becomes the replaced text, removed attachments
/// disappear). Returns the trace actions.
pub fn merge_step(
    result: &mut PromptHookResult,
    input: &mut PromptBeforeInput,
    participant: &Participant,
    output: PromptBeforeOutput,
) -> Vec<HookAction> {
    let instance = participant.active.instance();
    if let Some(deny) = output.deny {
        deny_send(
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

    let mut actions = Vec::new();
    let mut dropped = Vec::new();

    if let Some(mut text) = output.replace {
        strip_route_separator(&mut text);
        input.text = text.clone();
        result.replace_text = Some(text);
        actions.push(HookAction::Rewrote);
    }

    // Attachments can only be removed: ids not in the input are dropped (an
    // id an earlier participant already removed is not an error).
    for (index, id) in output.remove_attachments.iter().enumerate() {
        let known = input
            .attachments
            .iter()
            .any(|attachment| &attachment.id == id)
            || result.removed_attachments.contains(id);
        if !known {
            dropped.push(format!("removeAttachments[{index}]"));
        }
    }
    let before = input.attachments.len();
    let mut kept = Vec::with_capacity(before);
    for attachment in std::mem::take(&mut input.attachments) {
        if output.remove_attachments.contains(&attachment.id) {
            result.removed_attachments.push(attachment.id);
        } else {
            kept.push(attachment);
        }
    }
    input.attachments = kept;
    let removed = before - input.attachments.len();
    if removed > 0 {
        actions.push(HookAction::RemovedAttachments {
            count: u32::try_from(removed).unwrap_or(u32::MAX),
        });
    }

    // This extension's hidden text so far, as the seam will join it.
    let (mut hidden_count, mut hidden_bytes) = result
        .hidden_appends
        .iter()
        .filter(|append| &append.instance == instance)
        .fold((0usize, 0usize), |(count, bytes), append| {
            let separator = if count > 0 {
                HIDDEN_APPEND_SEPARATOR_BYTES
            } else {
                0
            };
            (count + 1, bytes + separator + append.text.len())
        });
    let mut appended_visible = false;
    let mut appended_hidden = false;
    for (index, append) in output.append.into_iter().enumerate() {
        let mut text = append.text;
        strip_route_separator(&mut text);
        if text.is_empty() {
            continue;
        }
        if append.visible {
            result.visible_appends.push(ExtensionText {
                instance: instance.clone(),
                text,
            });
            appended_visible = true;
            continue;
        }
        let separator = if hidden_count > 0 {
            HIDDEN_APPEND_SEPARATOR_BYTES
        } else {
            0
        };
        let grown = hidden_bytes + separator + text.len();
        // Whole texts only: an entry past the budget is dropped, never cut
        // (which could split a UTF-8 sequence).
        if grown > MAX_EXTENSION_CONTEXT_BYTES {
            dropped.push(format!("append[{index}]"));
            continue;
        }
        hidden_count += 1;
        hidden_bytes = grown;
        result.hidden_appends.push(ExtensionText {
            instance: instance.clone(),
            text,
        });
        appended_hidden = true;
    }
    if appended_visible {
        actions.push(HookAction::Appended { visible: true });
    }
    if appended_hidden {
        actions.push(HookAction::Appended { visible: false });
    }

    if !dropped.is_empty() {
        actions.push(HookAction::Dropped { fields: dropped });
    }
    actions
}

#[cfg(test)]
mod tests {
    use codeg_extension::hooks::{
        Deny, ExtensionHooks, PromptAppend, PromptAttachment, PromptAttachmentKind,
    };
    use codeg_extension::protocol::HOOK_RUN;
    use serde_json::{json, Value};

    use super::super::tests::{actions, extension, hook, participant, prompt_input, Fixture};
    use super::*;

    fn prompt_participant(id: &str) -> Participant {
        participant(
            extension(id, vec![hook(HookEvent::PromptBefore)], Vec::new()),
            HookEvent::PromptBefore,
        )
    }

    fn attachment(id: &str) -> PromptAttachment {
        PromptAttachment {
            id: id.to_owned(),
            kind: PromptAttachmentKind::Image,
            name: None,
            mime_type: Some("image/png".to_owned()),
            uri: None,
        }
    }

    fn append(text: &str, visible: bool) -> PromptAppend {
        PromptAppend {
            text: text.to_owned(),
            visible,
        }
    }

    fn texts(appends: &[ExtensionText]) -> Vec<String> {
        appends.iter().map(|append| append.text.clone()).collect()
    }

    #[tokio::test]
    async fn hooks_prompt_replace_feeds_the_next_participant() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply_with(HOOK_RUN, |params: &Value| {
            assert_eq!(params["payload"]["text"], json!("hi"));
            Ok(json!({ "replace": "hello" }))
        });
        fx.runtime(&b).reply_with(HOOK_RUN, |params: &Value| {
            let text = params["payload"]["text"].as_str().unwrap_or_default();
            Ok(json!({ "append": [{ "text": format!("saw {text}") }] }))
        });

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(result.replace_text.as_deref(), Some("hello"));
        assert_eq!(
            result.visible_appends,
            vec![ExtensionText {
                instance: b.instance.clone(),
                text: "saw hello".to_owned(),
            }]
        );
        assert!(result.hidden_appends.is_empty());
        assert_eq!(
            actions(&result.trace),
            [HookAction::Rewrote, HookAction::Appended { visible: true },]
        );
        assert_eq!(
            fx.runtime(&b).requests_for(HOOK_RUN)[0]["payload"]["text"],
            json!("hello")
        );
    }

    #[test]
    fn hooks_prompt_attachments_can_only_be_removed() {
        let a = prompt_participant("acme.a");
        let b = prompt_participant("acme.b");
        let mut input = prompt_input("look");
        input.attachments = vec![attachment("1"), attachment("2"), attachment("3")];
        let mut result = PromptHookResult::default();

        let trace = merge_step(
            &mut result,
            &mut input,
            &a,
            PromptBeforeOutput {
                remove_attachments: vec![
                    "3".to_owned(),
                    "9".to_owned(),
                    "1".to_owned(),
                    "1".to_owned(),
                ],
                ..PromptBeforeOutput::default()
            },
        );

        assert_eq!(result.removed_attachments, ["1", "3"]);
        let left: Vec<&str> = input
            .attachments
            .iter()
            .map(|attachment| attachment.id.as_str())
            .collect();
        assert_eq!(left, ["2"]);
        assert_eq!(
            trace,
            [
                HookAction::RemovedAttachments { count: 2 },
                HookAction::Dropped {
                    fields: vec!["removeAttachments[1]".to_owned()],
                },
            ]
        );

        // The next participant cannot bring one back, and removing one that
        // is already gone is no error.
        let trace = merge_step(
            &mut result,
            &mut input,
            &b,
            PromptBeforeOutput {
                remove_attachments: vec!["1".to_owned(), "2".to_owned()],
                ..PromptBeforeOutput::default()
            },
        );
        assert_eq!(result.removed_attachments, ["1", "3", "2"]);
        assert!(input.attachments.is_empty());
        assert_eq!(trace, [HookAction::RemovedAttachments { count: 1 }]);
    }

    #[test]
    fn hooks_prompt_hidden_appends_capped_per_extension() {
        let a = prompt_participant("acme.a");
        let b = prompt_participant("acme.b");
        let mut input = prompt_input("hi");
        let mut result = PromptHookResult::default();
        let ten_kb = "h".repeat(10 * 1024);

        let trace = merge_step(
            &mut result,
            &mut input,
            &a,
            PromptBeforeOutput {
                append: vec![
                    append(&ten_kb, false),
                    append(&ten_kb, false),
                    append(&ten_kb, false),
                    append(&ten_kb, false),
                    append(&ten_kb, true),
                ],
                ..PromptBeforeOutput::default()
            },
        );

        // 40 KB of hidden text: the fourth entry would pass 32 KB and is
        // dropped whole; visible text does not count.
        assert_eq!(result.hidden_appends.len(), 3);
        assert_eq!(result.visible_appends.len(), 1);
        assert_eq!(
            trace,
            [
                HookAction::Appended { visible: true },
                HookAction::Appended { visible: false },
                HookAction::Dropped {
                    fields: vec!["append[3]".to_owned()],
                },
            ]
        );
        let joined: usize = result
            .hidden_appends
            .iter()
            .map(|append| append.text.len())
            .sum::<usize>()
            + 2 * HIDDEN_APPEND_SEPARATOR_BYTES;
        assert!(joined <= MAX_EXTENSION_CONTEXT_BYTES);

        // The budget is per extension: acme.b still has its own.
        merge_step(
            &mut result,
            &mut input,
            &b,
            PromptBeforeOutput {
                append: vec![append(&ten_kb, false)],
                ..PromptBeforeOutput::default()
            },
        );
        assert_eq!(result.hidden_appends.len(), 4);
        assert_eq!(
            result.hidden_appends[3].instance,
            b.active.activation.instance
        );
    }

    #[test]
    fn hooks_prompt_extension_text_is_stripped_of_route_separators() {
        let a = prompt_participant("acme.a");
        let mut input = prompt_input("hi");
        let mut result = PromptHookResult::default();

        merge_step(
            &mut result,
            &mut input,
            &a,
            PromptBeforeOutput {
                replace: Some("fix\u{1e}PROJ-1\u{1e}".to_owned()),
                append: vec![
                    append("\u{1e}shown\u{1e}", true),
                    append("hid\u{1e}den", false),
                    append("\u{1e}", true),
                ],
                ..PromptBeforeOutput::default()
            },
        );

        assert_eq!(result.replace_text.as_deref(), Some("fixPROJ-1"));
        assert_eq!(input.text, "fixPROJ-1");
        assert_eq!(texts(&result.visible_appends), ["shown"]);
        assert_eq!(texts(&result.hidden_appends), ["hidden"]);
    }

    #[tokio::test]
    async fn hooks_prompt_deny_keeps_everything_unchanged() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::PromptBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(
            HOOK_RUN,
            json!({
                "replace": "changed",
                "append": [{ "text": "more" }, { "text": "context", "visible": false }]
            }),
        );
        fx.runtime(&b).reply(
            HOOK_RUN,
            json!({ "deny": { "reason": "contains a secret" } }),
        );

        let result = fx.chain.prompt_before(prompt_input("hi")).await;

        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: b.instance.clone(),
                reason: "contains a secret".to_owned(),
            })
        );
        assert_eq!(result.replace_text, None);
        assert!(result.removed_attachments.is_empty());
        assert!(result.visible_appends.is_empty());
        assert!(result.hidden_appends.is_empty());
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(
            actions(&result.trace),
            [
                HookAction::Rewrote,
                HookAction::Appended { visible: true },
                HookAction::Appended { visible: false },
                HookAction::Denied {
                    reason: "contains a secret".to_owned()
                },
            ]
        );

        // The merge rule alone.
        let mut input = prompt_input("hi");
        let mut merged = PromptHookResult::default();
        merge_step(
            &mut merged,
            &mut input,
            &prompt_participant("acme.c"),
            PromptBeforeOutput {
                deny: Some(Deny {
                    reason: String::new(),
                }),
                replace: Some("ignored".to_owned()),
                ..PromptBeforeOutput::default()
            },
        );
        assert!(merged.is_denied());
        assert_eq!(merged.replace_text, None);
        assert_eq!(input.text, "hi");
    }
}
