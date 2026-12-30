# ZCode 4.2.1 — Goals: thinking, a list of things to do, the output limit, a check that sends it on, one that is content, a goal that is stopped

**Not a recording.** Nobody ran this: the wire and the database were written by the program's own source (runtime 0.18.4: `product-projection.ts` for the rows and the state, `turn.ts`, `turn-model-step.ts`, `control-only-turn.ts`, `target.ts` and `events.ts` for what is stored), since a scripted model can't be brought to a goal's check. Ids and times are made up. Where a real one differs from this, the real one is right.

## Steps

1. `/goal Tidy up the notes`. The message is a turn of its own that is over at once (`executionKind` = `controlOnly`), and `state.goal` comes only behind it.
2. The first round (`origin` = `goalContinuation`, no `userInput` row): reasoning, `TodoWrite`, a text the output limit cuts off (`finish` = `length`), which goes on in the next message. Checked: not reached.
3. The second round. Checked: reached.
4. `/goal Write a summary of them`, stopped in the first round's text: `state.goal` is `paused`.
5. A message that has nothing to do with it.

## What to look at

- A `goalVerify` marker has the turn of the round it is about, which ended before, and `<targetId>_<iteration>` as its `entityId`.
- The text that goes on is the same row: its `entityId` becomes the later message's, and so does the item's id.
- `session_entry` has each check twice, begun and ended, and there is a message with it as well (`timelineType` = `goal_verification`).
- `session_target` has the status of the last goal alone.

## Files

As those of `../../4.2.1`; of the wire only what a client reads is there.
