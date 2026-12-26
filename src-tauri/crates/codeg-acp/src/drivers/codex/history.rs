//! The conversation a new thread goes on with (`OpenSession::history`), as the
//! Responses items `thread/inject_items` takes.
//!
//! Each item becomes what any account can read: a message, or a function call
//! with an id of its own and its result right behind it. Nothing another
//! account signed or encrypted is in it.

use codeg_protocol::agent::{
    Image, Item, ItemBody, ItemStatus, TodoEntry, TodoStatus, ToolCall, UserBlock,
};
use serde_json::{json, Map, Value};

/// How much one `thread/inject_items` brings, in bytes: one frame is one line
/// on Codex's stdin.
const BATCH_BYTES: usize = 4 * 1024 * 1024;

/// The longest function name the Responses API takes.
const NAME_CHARS: usize = 64;

/// What stands for an image that can't go along.
const IMAGE: &str = "[image]";

/// `items` in batches to inject one after the other; a call and its result are
/// in the same one. `images`: whether the model takes them.
pub(super) fn batches(items: &[Item], images: bool) -> Vec<Vec<Value>> {
    let mut batches: Vec<Vec<Value>> = Vec::new();
    let mut room = 0;
    for (at, item) in items.iter().enumerate() {
        let made = response_items(item, at, images);
        if made.is_empty() {
            continue;
        }
        let size: usize = made.iter().map(|value| value.to_string().len()).sum();
        if size > room {
            batches.push(Vec::new());
            room = BATCH_BYTES;
        }
        room = room.saturating_sub(size);
        if let Some(batch) = batches.last_mut() {
            batch.extend(made);
        }
    }
    batches
}

/// `item`, the conversation's number `at`.
fn response_items(item: &Item, at: usize, images: bool) -> Vec<Value> {
    match &item.body {
        ItemBody::UserMessage { content, .. } if !content.is_empty() => {
            let content: Vec<Value> = content.iter().map(|block| said(block, images)).collect();
            vec![json!({ "type": "message", "role": "user", "content": content })]
        }
        ItemBody::AssistantText { text } => vec![reply(text)],
        // As Codex has one it proposed itself.
        ItemBody::Plan { text } => {
            let plan = format!("<proposed_plan>\n{}\n</proposed_plan>", text.trim());
            vec![reply(&plan)]
        }
        ItemBody::ToolCall(call) => {
            called(at, &call.name, &arguments(call), result(item.status, call, images))
        }
        ItemBody::Todo { entries } => {
            let plan = json!({ "plan": entries.iter().map(step).collect::<Vec<_>>() });
            called(at, "update_plan", &plan, json!("Plan updated"))
        }
        ItemBody::ImageGeneration { prompt, .. } => {
            let what = prompt.as_deref().map(str::trim).unwrap_or_default();
            vec![reply(format!("[image generated] {what}").trim())]
        }
        _ => Vec::new(),
    }
}

fn reply(text: &str) -> Value {
    json!({
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": text }],
    })
}

fn text_part(text: &str) -> Value {
    json!({ "type": "input_text", "text": text })
}

fn image_part(mime_type: &str, data: &str) -> Value {
    json!({ "type": "input_image", "image_url": format!("data:{mime_type};base64,{data}") })
}

fn said(block: &UserBlock, images: bool) -> Value {
    match block {
        UserBlock::Text { text } => text_part(text),
        UserBlock::Image {
            data, mime_type, ..
        } if images && !data.is_empty() => image_part(mime_type, data),
        UserBlock::Image { .. } => text_part(IMAGE),
    }
}

/// A function call and its result.
fn called(at: usize, name: &str, arguments: &Value, output: Value) -> Vec<Value> {
    let call_id = format!("call_codeg_{at}");
    vec![
        json!({
            "type": "function_call",
            "name": function_name(name),
            "arguments": arguments.to_string(),
            "call_id": call_id,
        }),
        json!({ "type": "function_call_output", "call_id": call_id, "output": output }),
    ]
}

/// `name` as the Responses API takes one: `[A-Za-z0-9_-]{1,64}`.
fn function_name(name: &str) -> String {
    let name: String = name
        .chars()
        .take(NAME_CHARS)
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    if name.is_empty() {
        "tool".to_owned()
    } else {
        name
    }
}

/// The arguments the model gave: without what the transcript adds to a call to
/// show it.
fn arguments(call: &ToolCall) -> Value {
    let mut input = match &call.input {
        Some(Value::Object(input)) => input.clone(),
        None | Some(Value::Null) => Map::new(),
        Some(input) => return json!({ "input": input }),
    };
    if call.name.starts_with("mcp__") && input.contains_key("server") {
        return match input.remove("arguments") {
            Some(Value::Object(arguments)) => Value::Object(arguments),
            _ => json!({}),
        };
    }
    if call.name == "exec_command" {
        input.remove("commandActions");
        for (shown, given) in [("command", "cmd"), ("cwd", "workdir")] {
            if let Some(value) = input.remove(shown) {
                input.insert(given.to_owned(), value);
            }
        }
    }
    Value::Object(input)
}

/// What a call that ended with `status` returned.
fn result(status: ItemStatus, call: &ToolCall, images: bool) -> Value {
    let mut text = String::new();
    if let Some(code) = call.exit_code.filter(|code| *code != 0) {
        text.push_str(&format!("Exit code: {code}\n"));
    }
    text.push_str(call.output.as_deref().unwrap_or_default());
    let nothing = text.trim().is_empty();
    let end = match status {
        ItemStatus::Cancelled => "[cancelled]",
        ItemStatus::Failed if nothing => "[failed]",
        _ if nothing && call.images.is_empty() => "(no output)",
        _ => "",
    };
    if !end.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(end);
    }
    if call.images.is_empty() {
        return Value::String(text);
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(text_part(&text));
    }
    parts.extend(call.images.iter().map(|image| shown(image, images)));
    Value::Array(parts)
}

fn shown(image: &Image, images: bool) -> Value {
    match &image.data {
        Some(data) if images && !data.is_empty() => image_part(&image.mime_type, data),
        _ => text_part(IMAGE),
    }
}

fn step(entry: &TodoEntry) -> Value {
    let status = match entry.status {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in_progress",
        TodoStatus::Completed => "completed",
    };
    json!({ "step": entry.content, "status": status })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Items by their fields, completed unless they say otherwise.
    fn items(items: Value) -> Vec<Item> {
        let Value::Array(items) = items else {
            panic!("a list of items");
        };
        items
            .into_iter()
            .enumerate()
            .map(|(at, fields)| {
                let mut item = json!({ "id": format!("i{at}"), "status": "completed" });
                for (key, value) in fields.as_object().unwrap() {
                    item[key] = value.clone();
                }
                serde_json::from_value(item).unwrap()
            })
            .collect()
    }

    fn one_batch(items: &[Item], images: bool) -> Vec<Value> {
        let mut batches = batches(items, images);
        assert_eq!(batches.len(), 1);
        batches.remove(0)
    }

    fn arguments_of(call: &Value) -> Value {
        serde_json::from_str(call["arguments"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn messages_and_calls_become_what_any_account_can_read() {
        let items = items(json!([
            { "type": "user_message", "source": "prompt", "content": [
                { "type": "text", "text": "look at this" },
                { "type": "image", "data": "AAAA", "mime_type": "image/png" },
            ] },
            { "type": "reasoning", "text": "private" },
            { "type": "assistant_text", "text": "I run the tests." },
            {
                "type": "tool_call", "name": "exec_command", "canonical": "shell",
                "input": { "command": "cargo test", "cwd": "/w", "commandActions": [{}] },
                "output": "1 failed", "exit_code": 101,
            },
            { "type": "plan", "text": "1. fix it\n" },
        ]));
        let made = one_batch(&items, true);
        assert_eq!(made.len(), 5, "no reasoning: {made:#?}");
        assert_eq!(
            made[0],
            json!({ "type": "message", "role": "user", "content": [
                { "type": "input_text", "text": "look at this" },
                { "type": "input_image", "image_url": "data:image/png;base64,AAAA" },
            ] })
        );
        assert_eq!(made[1], reply("I run the tests."));
        assert_eq!(made[2]["type"], "function_call");
        assert_eq!(made[2]["name"], "exec_command");
        assert_eq!(
            arguments_of(&made[2]),
            json!({ "cmd": "cargo test", "workdir": "/w" })
        );
        assert_eq!(
            made[3],
            json!({
                "type": "function_call_output",
                "call_id": made[2]["call_id"],
                "output": "Exit code: 101\n1 failed",
            })
        );
        assert_eq!(
            made[4],
            reply("<proposed_plan>\n1. fix it\n</proposed_plan>")
        );
        // A model that takes no images is told where one was.
        assert_eq!(
            one_batch(&items, false)[0]["content"][1],
            json!({ "type": "input_text", "text": "[image]" })
        );
    }

    #[test]
    fn a_call_always_has_a_result() {
        let output = |status: &str, fields: Value| {
            let mut call = json!({
                "type": "tool_call", "name": "Read", "canonical": "read", "status": status,
            });
            for (key, value) in fields.as_object().unwrap() {
                call[key] = value.clone();
            }
            let made = one_batch(&items(json!([call])), true);
            assert_eq!(made.len(), 2);
            assert_eq!(made[0]["call_id"], made[1]["call_id"]);
            made[1]["output"].clone()
        };
        assert_eq!(output("completed", json!({})), "(no output)");
        assert_eq!(output("failed", json!({})), "[failed]");
        assert_eq!(
            output("failed", json!({ "output": "no such file" })),
            "no such file"
        );
        assert_eq!(
            output("cancelled", json!({ "output": "half" })),
            "half\n[cancelled]"
        );
        let image = json!({ "images": [{ "mime_type": "image/png", "data": "AAAA" }] });
        assert_eq!(
            output("completed", image),
            json!([{ "type": "input_image", "image_url": "data:image/png;base64,AAAA" }])
        );
        // Only its place is known.
        let gone = json!({ "output": "a cat", "images": [{ "mime_type": "image/png" }] });
        assert_eq!(
            output("completed", gone),
            json!([
                { "type": "input_text", "text": "a cat" },
                { "type": "input_text", "text": "[image]" },
            ])
        );
    }

    #[test]
    fn names_and_arguments_are_the_ones_the_api_takes() {
        let items = items(json!([
            {
                "type": "tool_call", "name": "mcp__docs__search.all", "canonical": "other",
                "input": { "server": "docs", "tool": "search.all", "arguments": { "q": "x" } },
            },
            { "type": "tool_call", "name": "", "canonical": "other", "input": "raw" },
            { "type": "todo", "entries": [{ "content": "fix it", "status": "in_progress" }] },
        ]));
        let made = one_batch(&items, true);
        assert_eq!(made[0]["name"], "mcp__docs__search_all");
        assert_eq!(arguments_of(&made[0]), json!({ "q": "x" }));
        assert_eq!(made[2]["name"], "tool");
        assert_eq!(arguments_of(&made[2]), json!({ "input": "raw" }));
        assert_eq!(made[4]["name"], "update_plan");
        assert_eq!(
            arguments_of(&made[4]),
            json!({ "plan": [{ "step": "fix it", "status": "in_progress" }] })
        );
        assert_eq!(function_name(&"n".repeat(80)).len(), NAME_CHARS);
    }

    #[test]
    fn a_long_conversation_goes_in_batches_with_every_pair_together() {
        let call = json!({
            "type": "tool_call", "name": "Read", "canonical": "read",
            "output": "x".repeat(BATCH_BYTES / 2),
        });
        let made = batches(&items(json!([call, call, call])), true);
        assert_eq!(made.len(), 3);
        assert!(made.iter().all(|batch| batch.len() == 2));
        assert!(batches(&[], true).is_empty());
    }
}
