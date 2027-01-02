"""The scripted model: Anthropic Messages, OpenAI Responses and Chat
Completions, all streamed. usage: fake_llm.py <port> <log>

The last user text decides the reply:
  SAY <text>    the text
  RUN <cmd>     a shell tool call, then "ran it" once its result is back
  DO <cmd>      the same, without asking to leave the sandbox (Codex)
  WRITE <file> <word>  the same with the tool that writes a file (Claude Code, ZCode)
  BG <cmd>      the same, left running in the background (not Pi)
  KEEP <cmd>    the same, for whoever uses it once the agent is done (OpenCode)
  AGENT <order> a sub-agent told <order>, not waited for (not Pi)
  WAITS <n> <order>  the same after n seconds, waited for (Claude Code)
  LATER <n> <order>  <order> given again in n minutes, by a job of the agent's (Claude Code)
  START <name> [?<options>] <order>  an agent like this one started with Codeg's own tool,
                titled "Work of <name>", on <order>; with those options, else the ones of the
                mention in the request (not Pi)
  TELL <name> <order>  <order> given to that agent, or to `parent`: by the number the request
                has for it, looked up first where it has none
  LIST          the agents looked up
  STOP <name>   that agent stopped
  GATE <file> <text>  the text, once there is such a file beside the log
  ASK <text>    that question asked with Codeg's own tool, to go "Left" or "Right" (Codex)
  LOOK <text>   the conversation looked up with Codeg's own tool, by the number the
                request names (OpenCode)
  SLOW [n]      60 (or n) words, two a second
  FAIL <code>   that HTTP status
  LIMIT <key>   a used-up plan (429) for the account with that key, "relayed" for others;
                with a number behind the key, after that many seconds
  EMPTY <key>   an account without credit (402) for that key, "relayed" for others
  KEY <key>     "right key" for a request with that key, 401 for any other
  HOLD <key>    no answer at all for the account with that key, "let through" for others
  SEALED <key>  no order, a line beside one: whatever is said in that session from
                then on, the account with that key can't read it (400)
  RESETS <n>    a used-up plan that resets n seconds after it was first asked, then "carried on"
Anything else: "ok". A reviewer of OpenCode's, asked about a goal, says that
it is reached, and so does ZCode's model. What another agent asks for is done,
and any other word from one, from Codeg or with the user's answer gets "heard
you". A request to predict the user's next message is no turn and is answered
with "SAY hello again" (logged as NEXT).

The log has a line for each request, <log>.turns the messages of each, by the
same number `n`. `codeg` in the former has the tools of Codeg's that the request
names anywhere: of some, a CLI gives the model no more than the name.
"""
import json, re, socketserver, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse

port, log_path = int(sys.argv[1]), sys.argv[2]
N = [0]
FOR_AGENTS = {"START": "start_agent", "TELL": "tell_agent", "LIST": "list_agents", "STOP": "stop_agent"}
# What is only in the history of older conversations: no agent gets these.
OLD = ("delegate_to_agent", "get_delegation_status", "cancel_delegation", "resume_delegation", "steer_delegation")
LOOK_UP = "get_session_info"
ASK_USER = "ask_user_question"
OF_CODEG = (*FOR_AGENTS.values(), ASK_USER, *OLD)
OWN_TOOL = (*FOR_AGENTS, "ASK")
# How a message from another agent, from Codeg or with the user's answer begins
# (codeg-acp's acp/collab/render.rs).
FROM_AGENTS = r"^<(codeg-(report|message|notice)|user-answer)\b"
# What the agent of START is titled, ahead of its name.
TITLED = "Work of "
# How the agent, or Codeg for it, asks for the user's next message.
PREDICTS = r"\[SUGGESTION MODE|most likely to send you next"
BY_KEY = ("LIMIT", "EMPTY", "KEY", "RESETS", "HOLD")  # orders whose answer depends on the account
resets = {}  # order -> when that plan resets


RECORD_ENDS = "[end of the earlier conversation]"  # what Codeg tells a new session of, ends


def question(text):
    options = [{"label": label, "description": "e2e"} for label in ("Left", "Right")]
    return {"questions": [{"question": text, "header": "Way", "multiSelect": False, "options": options}]}


def strings(value):
    """Every text in `value`, in its order."""
    if isinstance(value, str):
        yield value
    within = value.values() if isinstance(value, dict) else value if isinstance(value, list) else ()
    for one in within:
        yield from strings(one)


def said(value):
    # What a tool gave back may be JSON in JSON.
    return "\n".join(strings(value)).replace("\\", "")


def sessions(body):
    """The numbers the request has for the agent's `parent` and the other
    agents, by name: from its introduction, from messages and from the list."""
    text = said(body)
    found = {name: int(id) for id, name in re.findall(rf'(\d+)(?:" title="| · ){TITLED}([\w-]+)', text)}
    parent = re.search(r"Session (\d+)(?: \(.*?\))? gave you the task", text)
    return {**found, "parent": int(parent[1])} if parent else found


def looked_up(body):
    """Whether the agents were listed just now."""
    # An agent may put something of its own behind the result.
    last = (body.get("messages") or body.get("input") or [])[-2:]
    return bool(re.search(r"You are session \d+, in ", said(last)))


def own_tool(kind, arg, agent, turns, body):
    """Which of Codeg's own tools the order calls, and with what."""
    if kind == "ASK":
        return ASK_USER, question(arg)
    name, _, rest = arg.partition(" ")
    if kind == "START":
        given = {"agent_type": agent, "title": TITLED + name}
        named = re.findall(r'"options":\s*"([^"]+)"', "\n".join(turn[1] for turn in turns))
        if rest.startswith("?"):
            options, _, rest = rest[1:].partition(" ")
            named.append(options)
        if named:
            given["options"] = named[-1]
        return FOR_AGENTS[kind], {**given, "task": rest}
    known = sessions(body)
    if kind == "LIST" or (name not in known and not looked_up(body)):
        return FOR_AGENTS["LIST"], {}
    given = {"session_id": known.get(name, 0)}
    return FOR_AGENTS[kind], {**given, "message": rest} if kind == "TELL" else given


def text_of(c):
    if isinstance(c, str):
        return c
    out = []
    for b in c or []:
        if isinstance(b, dict) and b.get("type") in ("text", "input_text", "output_text"):
            out.append(b.get("text") or "")
    return "\n".join(out)


def orders(text):
    known = "SAY|RUN|DO|WRITE|BG|KEEP|AGENT|WAITS|LATER|START|TELL|LIST|STOP|ASK|LOOK|GATE|SLOW|FAIL|LIMIT|EMPTY"
    known += "|KEY|RESETS|HOLD"
    return re.findall(rf"^({known})\b[ ]?(.*)$", text or "", re.M)


def order(text):
    hits = orders(text)
    return hits[-1] if hits else None


def times(turns, given):
    """How often the user gives this order in the request."""
    return sum(orders(text).count(given) for role, text, tool in turns if role == "user" and not tool)


def plan(turns, listed=False):
    """turns: [(role, text, is_tool_result)] oldest first; `listed`: whether the
    agents were just looked up."""
    from_agents = bool(turns) and re.search(FROM_AGENTS, turns[-1][1], re.M)
    # It may come in one message with a tool's result.
    asked = order(turns[-1][1]) if from_agents else None
    if asked:
        return asked
    wrote = (text for role, text, tool in reversed(turns) if role == "user" and not tool)
    given = next((o for o in map(order, wrote) if o), None)
    if turns and turns[-1][2]:
        # Whom it is for had to be found out first.
        return given if listed and given and given[0] in ("TELL", "STOP") else ("SAY", "ran it")
    # Claude and OpenCode tell the model that a background task ended, Codex
    # that a sub-agent did; that a command did, Codeg tells Codex.
    ended = "<task-notification>|<background-result|Message Type: FINAL_ANSWER|Codeg background commands"
    if turns and re.search(ended, turns[-1][1]):
        # Claude puts what the user wrote meanwhile behind it.
        _, told, after = turns[-1][1].rpartition("</task-notification>")
        return (told and order(after)) or ("SAY", "noted")
    if from_agents:
        return ("SAY", "heard you")
    return given or ("SAY", "ok")


def aside(system, turns):
    """What ZCode's model says without tools: a conversation's title, whether a
    goal is reached, or what Codeg has it write."""
    if "concise title" in system:
        return ("SAY", '{"title":"e2e"}')
    if turns and "Verify whether the active session goal" in turns[-1][1]:
        return ("SAY", '{"passed": true, "reason": "all said", "nextAction": ""}')
    return plan(turns)


def predicts(turns):
    return bool(turns) and re.search(PREDICTS, turns[-1][1])


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    n = None  # the request's number; asking for the models has none
    named = ()  # the tools of Codeg's it names

    def log_message(self, *a):
        pass

    def note(self, turns=None, **k):
        if turns is not None:
            k.update(messages=len(turns), codeg=self.named)
            with open(log_path + ".turns", "a") as f:
                said = {"turns": [turn[:2] for turn in turns], "results": self.results}
                f.write(json.dumps({"n": self.n, **said}) + "\n")
        with open(log_path, "a") as f:
            f.write(json.dumps({"t": time.time(), "n": self.n, "path": self.path, "key": self.key(), **k}) + "\n")

    def key(self):
        return (self.headers.get("x-api-key") or self.headers.get("Authorization") or "").split(" ")[-1]

    def of_zcode(self):
        return (self.headers.get("User-Agent") or "").startswith("ZCode/")

    def cannot_read(self, turns):
        """Refuses a session with something in it that is sealed for this
        account, as a server does with reasoning it didn't encrypt. What is told of
        it in a record can be read by anybody."""
        line = f"SEALED {self.key()}"
        said = [text.rpartition(RECORD_ENDS)[2] for role, text, _ in turns if role == "user"]
        if not any(line in text.splitlines() for text in said):
            return False
        self.js(400, {"type": "error", "error": {
            "type": "invalid_request_error", "code": "invalid_encrypted_content",
            "message": "The encrypted content for item rs_1 could not be verified."}})
        return True

    def limit(self, kind, arg, api):
        """Answers a used-up account or a refused key, in the words of that
        API, or holds the request; for any other, what to say."""
        if kind == "KEY":
            return "right key" if self.key() == arg.strip() else self.fail("401")
        if kind == "EMPTY":
            return "relayed" if self.key() != arg.strip() else self.fail("402", "Insufficient Balance")
        if kind == "HOLD":
            if self.key() != arg.strip():
                return "let through"
            self.close_connection = True
            self.rfile.read(1)  # returns when the client goes away
            return None
        at = int(time.time()) + 3600
        if kind == "LIMIT":
            key, _, wait = arg.strip().partition(" ")
            if self.key() != key:
                return "relayed"
            time.sleep(int(wait or 0))
        if kind == "RESETS":
            at = resets.setdefault(arg, int(time.time()) + int(arg))
            if time.time() >= at:
                return "carried on"
        error = {"type": "usage_limit_reached", "message": "The usage limit has been reached",
                 "plan_type": "plus", "resets_at": at}
        if api == "anthropic":
            # Claude Code shows the message, and the time is read from there.
            error = {"type": "rate_limit_error", "message": f"Claude AI usage limit reached|{at}"}
            if self.of_zcode():
                # Z.ai's number for it. ZCode tries again after any other 429.
                error["code"] = "1308"
        if api == "chat":
            error = {"type": "insufficient_quota", "code": "insufficient_quota", "message": "The quota is used up",
                     "resets_at": at}
        # Codex reads the windows from the headers, not the body. The others
        # would try again for minutes.
        headers = {"x-codex-primary-used-percent": 100, "x-codex-primary-window-minutes": 300,
                   "x-codex-primary-reset-at": at, "x-should-retry": "false"}
        self.js(429, {"type": "error", "error": error}, headers)
        return None

    def js(self, st, obj, headers=None):
        b = json.dumps(obj).encode()
        self.send_response(st)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        for name, value in (headers or {}).items():
            self.send_header(name, str(value))
        self.end_headers()
        self.wfile.write(b)

    def do_HEAD(self):
        self.send_response(200); self.send_header("Content-Length", "0"); self.end_headers()

    def do_GET(self):
        self.note(method="GET")
        if urlparse(self.path).path.endswith("/models"):
            return self.js(200, {"object": "list", "has_more": False, "data": [
                {"id": "fake-1", "type": "model", "object": "model", "display_name": "Fake 1"}]})
        self.js(404, {"error": {"message": "no"}})

    def sse(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True

    def ev(self, obj, name=True):
        head = f"event: {obj['type']}\n" if name else ""
        self.wfile.write((head + "data: " + json.dumps(obj) + "\n\n").encode())
        self.wfile.flush()

    def words(self, kind, arg):
        if kind == "SLOW":
            for i in range(int(arg or 60)):
                yield f"w{i} "
                time.sleep(0.5)
        elif kind == "GATE":
            file, _, text = arg.partition(" ")
            while not (Path(log_path).parent / file).exists():
                time.sleep(0.1)
            yield text
        else:
            yield arg or "ok"

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n)
        try:
            body = json.loads(raw or b"{}")
        except ValueError:
            self.note(bad=len(raw)); return self.js(400, {"error": {"message": "json"}})
        N[0] += 1
        self.n = N[0]
        self.results = []
        self.named = [tool for tool in OF_CODEG if tool.encode() in raw]
        p = urlparse(self.path).path
        try:
            if p.endswith("/count_tokens"):
                return self.js(200, {"input_tokens": 10})
            if p.endswith("/messages"):
                return self.anthropic(body)
            if p.endswith("/responses"):
                return self.openai_responses(body)
            if p.endswith("/chat/completions"):
                return self.chat(body)
            self.note(unknown=p); self.js(404, {"error": {"message": "no"}})
        except (BrokenPipeError, ConnectionResetError):
            self.note(hangup=True)

    def fail(self, code, message=None):
        kinds = {"401": "authentication_error", "429": "rate_limit_error"}
        self.js(int(code or 500), {"type": "error", "error": {
            "type": kinds.get(code, "api_error"), "message": message or f"fake {code}"}})

    def anthropic(self, b):
        turns = []
        for m in b.get("messages", []):
            c = m.get("content")
            for x in c if isinstance(c, list) else []:
                if x.get("type") == "tool_result":
                    self.results.append(text_of(x.get("content")))
            tool = isinstance(c, list) and any(x.get("type") == "tool_result" for x in c)
            if tool and self.of_zcode():
                # What it is told after a command that was cut off is in one
                # message with the command's end.
                tool = not re.search("Codeg was restarted", text_of(c)) and not order(text_of(c))
            turns.append((m["role"], text_of(c), tool))
        names = [t.get("name") for t in b.get("tools") or []]
        kind, arg = ("SAY", '{"title":"e2e"}')
        if names:
            kind, arg = plan([t for t in turns if t[0] == "user"], looked_up(b))
        if self.of_zcode() and not names:
            kind, arg = aside(text_of(b.get("system")), [t for t in turns if t[0] == "user"])
        if predicts(turns):
            kind, arg = "NEXT", "SAY hello again"
        self.note(api="anthropic", model=b.get("model"), kind=kind, arg=arg[:80], times=times(turns, (kind, arg)),
                  tools=len(names), mcp=[x for x in names if "codeg" in (x or "")][:3], turns=turns)
        if kind == "FAIL":
            return self.fail(arg.strip())
        if kind in BY_KEY:
            kind, arg = "SAY", self.limit(kind, arg, "anthropic")
            if arg is None:
                return
        mid = f"msg_{N[0]}"
        if not b.get("stream"):
            return self.js(200, {"id": mid, "type": "message", "role": "assistant", "model": b.get("model"),
                                 "content": [{"type": "text", "text": arg or "ok"}], "stop_reason": "end_turn",
                                 "stop_sequence": None, "usage": {"input_tokens": 10, "output_tokens": 2}})
        self.sse()
        self.ev({"type": "message_start", "message": {"id": mid, "type": "message", "role": "assistant",
                 "model": b.get("model"), "content": [], "stop_reason": None, "stop_sequence": None,
                 "usage": {"input_tokens": 10, "output_tokens": 1}}})
        stop = "end_turn"
        if kind in ("RUN", "DO", "WRITE", "BG", "AGENT", "WAITS", "LATER", *OWN_TOOL):
            stop = "tool_use"
            tool, args = "Bash", {"command": arg, "description": "e2e"}
            if kind == "WRITE":
                file, _, word = arg.rpartition(" ")
                tool, args = "Write", {"file_path": file, "content": word + "\n"}
            if kind == "BG":
                args["run_in_background"] = True
            if kind in ("AGENT", "WAITS"):
                if kind == "WAITS":
                    secs, _, arg = arg.partition(" ")
                    time.sleep(int(secs))
                tool = "Agent" if "Agent" in names else "Task"
                args = {"description": "e2e", "prompt": arg, "subagent_type": "general-purpose",
                        "run_in_background": kind == "AGENT"}
            if kind == "LATER":
                minutes, _, arg = arg.partition(" ")
                at = time.localtime(time.time() + int(minutes) * 60)
                when = f"{at.tm_min} {at.tm_hour} {at.tm_mday} {at.tm_mon} *"
                tool, args = "CronCreate", {"cron": when, "prompt": arg, "recurring": False}
            if kind in OWN_TOOL:
                tool, args = own_tool(kind, arg, "zcode" if self.of_zcode() else "claude_code", turns, b)
                tool = f"mcp__codeg-mcp__{tool}"
            self.ev({"type": "content_block_start", "index": 0, "content_block": {
                "type": "tool_use", "id": f"toolu_{N[0]}", "name": tool, "input": {}}})
            self.ev({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta",
                     "partial_json": json.dumps(args)}})
        else:
            self.ev({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})
            for w in self.words(kind, arg):
                self.ev({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": w}})
        self.ev({"type": "content_block_stop", "index": 0})
        self.ev({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None},
                 "usage": {"output_tokens": 5}})
        self.ev({"type": "message_stop"})

    def openai_responses(self, b):
        turns = []
        inp = b.get("input") or []
        for m in [] if isinstance(inp, str) else inp:
            t = m.get("type", "message")
            if t == "message":
                turns.append((m.get("role"), text_of(m.get("content")), False))
            elif t.endswith("_output"):
                turns.append(("user", "", True))
            elif t == "agent_message":
                # Between agents. What a sub-agent is told is in the field for
                # sealed text, as the model wrote it.
                turns.append(("user", "\n".join(
                    c.get("text") or c.get("encrypted_content") or "" for c in m.get("content") or []), False))
        names = [t.get("name") or t.get("type") for t in b.get("tools") or []]
        kind, arg = plan([t for t in turns if t[0] == "user"], looked_up(b))
        if predicts(turns):
            kind, arg = "NEXT", "SAY hello again"
        with open(log_path + ".body", "w") as f:
            json.dump(b, f)
        self.note(api="responses", model=b.get("model"), kind=kind, arg=arg[:80], times=times(turns, (kind, arg)),
                  tools=names[:40], turns=turns)
        if self.cannot_read(turns):
            return
        if kind == "FAIL":
            return self.fail(arg.strip())
        if kind in BY_KEY:
            kind, arg = "SAY", self.limit(kind, arg, "responses")
            if arg is None:
                return
        rid = f"resp_{N[0]}"
        self.sse()
        # Cline takes no stream that has no time.
        base = {"id": rid, "object": "response", "created_at": int(time.time()), "model": b.get("model"),
                "status": "in_progress", "output": []}
        self.ev({"type": "response.created", "response": base})
        shell = {"cmd": arg}
        if kind != "DO":
            shell.update(sandbox_permissions="require_escalated", justification="e2e")
        if kind == "BG":
            # Returns after this long, with the command still running.
            shell["yield_time_ms"] = 500
        own, given = own_tool(kind, arg, "codex", turns, b) if kind in OWN_TOOL else (None, None)
        if kind in ("RUN", "DO", "BG", *OWN_TOOL) and "additional_tools" in json.dumps(inp)[:4000]:
            js = f"const r = await tools.exec_command({json.dumps(shell)}); text(r.output)"
            if own:
                js = f"const r = await tools.mcp__codeg_mcp__{own}({json.dumps(given)}); text(JSON.stringify(r))"
            item = {"type": "custom_tool_call", "id": f"ctc_{N[0]}", "call_id": f"call_{N[0]}", "name": "exec",
                    "namespace": "functions", "input": js, "status": "completed"}
            self.ev({"type": "response.output_item.added", "output_index": 0, "item": {**item, "input": ""}})
        elif kind == "AGENT":
            item = {"type": "function_call", "id": f"fc_{N[0]}", "call_id": f"call_{N[0]}", "name": "spawn_agent",
                    "namespace": "collaboration", "status": "completed",
                    "arguments": json.dumps({"task_name": f"e2e_{N[0]}", "fork_turns": "none", "message": arg})}
            self.ev({"type": "response.output_item.added", "output_index": 0, "item": {**item, "arguments": ""}})
        elif own:
            server = next((n for n in names if "codeg" in (n or "")), "mcp__codeg_mcp")
            item = {"type": "function_call", "id": f"fc_{N[0]}", "call_id": f"call_{N[0]}", "name": own,
                    "namespace": server, "status": "completed", "arguments": json.dumps(given)}
            self.ev({"type": "response.output_item.added", "output_index": 0, "item": {**item, "arguments": ""}})
        elif kind in ("RUN", "DO", "BG"):
            if "exec_command" in names:
                name, args = "exec_command", shell
            elif "shell_command" in names:
                name, args = "shell_command", {"command": arg}
            else:
                name, args = "shell", {"command": ["bash", "-lc", arg]}
            item = {"type": "function_call", "id": f"fc_{N[0]}", "call_id": f"call_{N[0]}", "name": name,
                    "arguments": json.dumps(args), "status": "completed"}
            self.ev({"type": "response.output_item.added", "output_index": 0, "item": {**item, "arguments": ""}})
        else:
            iid, full = f"item_{N[0]}", ""
            self.ev({"type": "response.output_item.added", "output_index": 0, "item": {
                "type": "message", "id": iid, "role": "assistant", "status": "in_progress", "content": []}})
            for w in self.words(kind, arg):
                full += w
                self.ev({"type": "response.output_text.delta", "item_id": iid, "output_index": 0,
                         "content_index": 0, "delta": w})
            item = {"type": "message", "id": iid, "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": full, "annotations": []}]}
        self.ev({"type": "response.output_item.done", "output_index": 0, "item": item})
        self.ev({"type": "response.completed", "response": {**base, "status": "completed", "output": [item],
                 "usage": {"input_tokens": 10, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 5,
                           "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 15}}})

    def chat(self, b):
        turns = [(("user" if m["role"] == "tool" else m["role"]), text_of(m.get("content")), m["role"] == "tool")
                 for m in b.get("messages", [])]
        names = [(t.get("function") or {}).get("name") for t in b.get("tools") or []]
        kind, arg = plan([t for t in turns if t[0] == "user"], looked_up(b))
        # OpenCode has the first message titled, on the side.
        if any(role != "user" and re.search("title generator|name conversations", text) for role, text, _ in turns):
            kind, arg = "SAY", "e2e"
        # It asks whether a goal is reached, too. The goal itself is quoted there.
        if turns and "the reviewer for the session's goal" in turns[-1][1]:
            kind, arg = "SAY", '{"verdict": "done", "reason": "all said"}'
        self.note(api="chat", model=b.get("model"), kind=kind, arg=arg[:80], times=times(turns, (kind, arg)),
                  tools=names[:60], turns=turns)
        if kind == "FAIL":
            return self.fail(arg.strip())
        if kind in BY_KEY:
            kind, arg = "SAY", self.limit(kind, arg, "chat")
            if arg is None:
                return
        self.sse()

        def chunk(delta, finish=None, usage=None):
            o = {"id": f"c{N[0]}", "object": "chat.completion.chunk", "created": 0, "model": b.get("model"),
                 "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            if usage:
                o["usage"] = usage
            self.ev(o, name=False) if "type" in o else self.wfile.write(b"data: " + json.dumps(o).encode() + b"\n\n")
            self.wfile.flush()

        if kind in ("RUN", "DO", "BG", "KEEP", "AGENT", "LOOK", *OWN_TOOL):
            tool, args = "shell" if "shell" in names else "bash", {"command": arg}
            if kind == "BG":
                args["background"] = True
            if kind == "KEEP":
                args["persistent"] = True
            if kind == "AGENT":
                tool, args = "subagent", {"description": "e2e", "prompt": arg, "agent": "general"}
            if kind in OWN_TOOL:
                own, args = own_tool(kind, arg, "open_code", turns, b)
                tool = next((n for n in names if own in (n or "")), own)
            if kind == "LOOK":
                tool = next((n for n in names if LOOK_UP in (n or "")), LOOK_UP)
                told = re.findall(rf"{LOOK_UP}\b.* session_id (\d+)", "\n".join(turn[1] for turn in turns))
                args = {"session_id": int(told[-1]) if told else 0}
            chunk({"role": "assistant", "tool_calls": [{"index": 0, "id": f"call_{N[0]}", "type": "function",
                   "function": {"name": tool, "arguments": json.dumps(args)}}]})
            chunk({}, "tool_calls", {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15})
        else:
            for w in self.words(kind, arg):
                chunk({"role": "assistant", "content": w})
            chunk({}, "stop", {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15})
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


class Model(ThreadingHTTPServer):
    def server_bind(self):
        # Without HTTPServer's lookup of this computer's name, which can take
        # half a minute on macOS.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address


Model(("127.0.0.1", port), H).serve_forever()
