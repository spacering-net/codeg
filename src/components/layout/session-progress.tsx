"use client"

import { useTranslations } from "next-intl"
import { MessageResponse } from "@/components/ai-elements/message"
import { SessionDigestPanel } from "@/components/chat/session-digest-panel"
import {
  useDigestActions,
  useSessionBrief,
  useSessionDigest,
} from "@/hooks/use-session-digest"

export function SessionProgress({
  conversationId,
}: {
  conversationId: number
}) {
  const t = useTranslations("SessionProgress")
  const td = useTranslations("SessionDigest")
  const { digest, refresh } = useSessionDigest(conversationId)
  const { answer, dismiss, canAnswer } = useDigestActions(
    conversationId,
    digest,
    refresh
  )
  const brief = useSessionBrief(conversationId)

  return (
    <section className="min-w-0 rounded-lg border border-border p-3">
      <h3 className="font-medium">{t("progress")}</h3>
      {digest && (
        <div className="-mx-3">
          <h4 className="px-3 text-xs text-muted-foreground">{td("title")}</h4>
          <SessionDigestPanel
            digest={digest}
            disabled={!canAnswer}
            onAnswer={answer}
            onDismiss={dismiss}
          />
        </div>
      )}
      {brief?.text && (
        <details className="mt-2">
          <summary className="cursor-pointer text-xs text-muted-foreground">
            {t("brief")}
          </summary>
          <div className="mt-1 max-h-64 overflow-auto text-xs">
            <MessageResponse
              mode="static"
              className="plan-markdown [&_ol]:ps-5! [&_ul]:ps-5!"
            >
              {brief.text}
            </MessageResponse>
          </div>
        </details>
      )}
    </section>
  )
}
