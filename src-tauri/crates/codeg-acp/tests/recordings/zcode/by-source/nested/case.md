# ZCode 4.2.1 — A sub-agent in the background whose own sub-agent asks for a permission, which another client gives

**Not a recording.** Nobody ran this: the wire and the database were written by the program's own source (runtime 0.18.4) and after `../../4.2.1/subagent` and `../../4.2.1/permission`, whose rows, requests and messages these are, one level deeper. Ids and times are made up. Where a real one differs from this, the real one is right.

## Steps

1. The model calls `Agent` with `run_in_background: true`; the turn ends while that one works.
2. Its sub-agent calls `Agent` itself and waits for it.
3. That one's `Bash` needs a permission. Another client gives it.
4. Both end, and the main agent is told so in a turn of its own.

## What to look at

- Each conversation is followed once the one above says that there is one (`subagent` row, `subagents.running`).
- The request stands in the state of the main conversation, with the session that asks in `origin`. It is gone without an answer of this client's.
- The call that started the first says how it ended only when the next turn begins; in the database that is a `<task-notification>`.

## Files

As those of `../../4.2.1`; of the wire only what a client reads is there.
