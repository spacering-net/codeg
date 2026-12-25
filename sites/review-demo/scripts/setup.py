"""Sets up a freshly initialized demo computer over its API: the demo agent,
the built-in agents and voice input switched off, the sample project and its conversations.

    CODEG_DEMO_URL=https://… CODEG_DEMO_TOKEN=… python3 -I setup.py [en|zh]

Needs a Codeg newer than 0.60.0 (`conversation_transcript_snapshot`).
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import api  # noqa: E402

LANG = sys.argv[1] if len(sys.argv) > 1 else "en"
PATH = "/data/projects/todo-app"
PROMPTS = {
    "en": [
        "What does this project do?",
        "Run the tests",
    ],
    "zh": [
        "这个项目是做什么的？",
        "跑一下测试",
    ],
}[LANG]

api.call("acp_save_custom_agent", {"params": {
    "registryId": "codeg-demo",
    "name": "Demo Agent",
    "description": "A scripted coding agent for the demo computer. It calls no AI model.",
    "version": "1.1.0",
    "distributionKind": "npx",
    "spec": {"npx": {"package": "codeg-demo-agent@1.1.0", "cmd": "codeg-demo-agent", "args": [], "env": {}}},
    "source": "manual",
}})
agents = api.call("acp_list_agents")
for a in agents:
    if not a["agent_type"].startswith("custom:"):
        api.call("acp_update_agent_preferences", {
            "agentType": a["agent_type"], "enabled": False, "env": {},
            "configJson": None, "codexAuthJson": None, "codexConfigToml": None,
        })
api.call("acp_reorder_agents", {"agentTypes": ["custom:codeg-demo"] + [
    a["agent_type"] for a in agents if not a["agent_type"].startswith("custom:")]})

# Too little memory here for a speech model: no microphone in the message box.
voice = api.call("voice_get_settings")
api.call("voice_set_settings", {"settings": {**voice, "enabled": False}})

folder = api.call("open_folder", {"path": PATH})
fid = folder["id"]


def finished(conn):
    """Whether the turn is over; what it asks on the way is allowed."""
    now = api.call("conversation_transcript_snapshot", {"connectionId": conn})
    for request in now.get("open_requests", []):
        api.call("conversation_request_respond", {
            "connectionId": conn, "requestId": request["request_id"],
            "answer": {"type": "option", "option_id": "allow"},
        })
    turns = now.get("turns", [])
    return bool(turns) and "stop_reason" in turns[-1]


def conversation(text):
    conn = api.call("acp_connect", {"agentType": "custom:codeg-demo", "workingDir": PATH})
    for _ in range(60):
        if api.call("acp_get_session_snapshot", {"connectionId": conn}).get("external_id"):
            break
        time.sleep(1)
    api.call("acp_prompt", {"connectionId": conn, "blocks": [{"type": "text", "text": text}], "folderId": fid})
    for _ in range(120):
        time.sleep(1)
        if finished(conn):
            break
    else:
        raise SystemExit(f"{text!r} did not finish")
    api.call("acp_disconnect", {"connectionId": conn})
    print("done:", text)
    time.sleep(2)


for p in PROMPTS:
    conversation(p)
print([(c["title"], c["message_count"]) for c in api.call("list_conversations", {})])
