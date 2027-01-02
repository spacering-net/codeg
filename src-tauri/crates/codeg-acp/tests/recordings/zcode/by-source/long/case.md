# ZCode 4.2.1 — A turn with more rows than a snapshot has, and a break in the middle of it

**Not a recording.** Nobody ran this: the wire and the database were written by the program's own source (runtime 0.18.4: a snapshot has the last 60 rows, `v4/conversation/rowsRange` gives at most 200 before a row). Ids and times are made up. Where a real one differs from this, the real one is right.

## Steps

1. One message, for which the model reads 45 notes, one after the other.
2. While it reads the sixth, the connection breaks. It is there again when the fortieth is read: the conversation is followed anew and answers with a snapshot.
3. The rows before that snapshot's are asked for.

## What to look at

- The snapshot begins behind rows nobody was told of, and the call that ran when the connection broke is among those that are missing.

## Files

As those of `../../4.2.1`; of the wire only what a client reads is there.
