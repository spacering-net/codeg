"use client"

/**
 * The lines codeg writes for messages between assistants, in the middle of
 * the list, light, as a time line is:
 * - one line: "Sent a message to (avatar) Dev" or "Message from (avatar)
 *   Dev"; hovering it shows the message's first line;
 * - a run of them (a turn that wrote to several, answers that came in one
 *   after another): one line, "Exchanged 5 messages with Dev and Review",
 *   that opens to each.
 * Any line opens the exchange it is on, both sides' words (`ExchangeSheet`).
 * Written by codeg, never by the model.
 */

import { useRef, useState } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { ChevronDown } from "lucide-react"

import type { BotAvatar as AvatarValue, TimelineRow } from "@/lib/types"
import { cn } from "@/lib/utils"

import { BotAvatar } from "./bot-avatar"
import { ExchangeSheet, lineMessageOf } from "./exchange-sheet"
import type { MessageItem } from "./message-items"
import { useEnterClass } from "./message-row"
import { num, str, useBotName } from "./shared"

type ExchangeItem = Extract<MessageItem, { kind: "exchange" }>

/** The other assistant a line names, as the line keeps it. */
export interface Peer {
  id: number | null
  name: string
  avatar: AvatarValue | null
  kind: string | null
}

export function peerOf(row: TimelineRow): Peer {
  const peer = row.data?.peer
  const p =
    peer && typeof peer === "object" ? (peer as Record<string, unknown>) : null
  return {
    id: num(p, "id"),
    name: str(p, "name") ?? "",
    avatar: (p?.avatar as AvatarValue | null | undefined) ?? null,
    kind: str(p, "kind"),
  }
}

/** Where a message stands, when that is worth a word: taken back or held. */
function useStateWord(): (row: TimelineRow) => string | null {
  const t = useTranslations("PersonalAgent.exchange")
  return (row) => {
    const s = str(row.data, "state")
    return s === "stopped" || s === "looped" || s === "canceled"
      ? t(`state.${s}` as "state.stopped")
      : null
  }
}

/** Another assistant on a line: its avatar and its name. */
function PeerName({ peer, name }: { peer: Peer; name: string }) {
  return (
    <span className="inline-flex min-w-0 items-center gap-1">
      <BotAvatar avatar={peer.avatar} name={name} size={16} />
      <span className="min-w-0 truncate font-medium text-foreground/80">
        {name}
      </span>
    </span>
  )
}

function Line({
  row,
  onOpen,
  nested,
}: {
  row: TimelineRow
  onOpen: (row: TimelineRow) => void
  nested?: boolean
}) {
  const t = useTranslations("PersonalAgent.exchange")
  const stateWord = useStateWord()
  const out = str(row.data, "direction") === "out"
  const botName = useBotName()
  const peer = peerOf(row)
  const peerName = botName(peer)
  const word = stateWord(row)
  const who = () => <PeerName peer={peer} name={peerName} />
  return (
    <button
      type="button"
      data-row-id={nested ? row.id : undefined}
      data-pa-exchange-line={out ? "out" : "in"}
      onClick={() => onOpen(row)}
      className={cn(
        "inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-full px-2 py-0.5 text-xs text-muted-foreground transition-colors hover:bg-foreground/5 hover:text-foreground",
        word && "line-through decoration-muted-foreground/50"
      )}
    >
      <span className="inline-flex min-w-0 items-center gap-1">
        {t.rich(out ? "sentTo" : "from", { peer: who })}
      </span>
      {word ? <span className="shrink-0">· {word}</span> : null}
    </button>
  )
}

export function ExchangeRow({ item }: { item: ExchangeItem }) {
  const t = useTranslations("PersonalAgent.exchange")
  const format = useFormatter()
  const [open, setOpen] = useState(false)
  const [sheetRow, setSheetRow] = useState<TimelineRow | null>(null)
  // The bubble stands over the whole line — the run opening or folding, or
  // another line joining it, leaves it where it is.
  const anchor = useRef<HTMLDivElement | null>(null)
  const botName = useBotName()
  const enter = useEnterClass()
  const rows = item.rows
  // Each assistant in the run once, as a single line names it: its avatar
  // and its name.
  // By its id — two assistants a rename left with one name are two.
  const peers = new Map<string, Peer>()
  for (const r of rows) {
    const peer = peerOf(r)
    const key = peer.id != null ? `#${peer.id}` : botName(peer)
    if (!peers.has(key)) peers.set(key, peer)
  }
  const who = [...peers].map(([key, peer]) => (
    <PeerName key={key} peer={peer} name={botName(peer)} />
  ))
  return (
    <div
      ref={anchor}
      data-row-id={item.row.id}
      data-pa-divider
      data-pa-exchange
      className={cn(
        "flex flex-col items-center gap-0.5 py-2 select-none [[data-pa-row-first]>&:first-child]:pt-0",
        enter
      )}
    >
      {rows.length === 1 ? (
        <Line row={rows[0]} onOpen={setSheetRow} />
      ) : (
        <>
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((v) => !v)}
            className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs text-muted-foreground transition-colors hover:bg-foreground/5 hover:text-foreground"
          >
            <span className="inline-flex min-w-0 items-center gap-1">
              {t.rich("exchanged", {
                count: rows.length,
                names: () => format.list(who, { type: "conjunction" }),
              })}
            </span>
            <ChevronDown
              className={cn(
                "size-3 transition-transform",
                open && "rotate-180"
              )}
              aria-hidden
            />
          </button>
          {open
            ? rows.map((r) => (
                <Line key={r.id} row={r} onOpen={setSheetRow} nested />
              ))
            : null}
        </>
      )}
      <ExchangeSheet
        row={sheetRow}
        onClose={() => setSheetRow(null)}
        anchor={anchor}
        target={sheetRow ? lineMessageOf(sheetRow) : null}
      />
    </div>
  )
}
