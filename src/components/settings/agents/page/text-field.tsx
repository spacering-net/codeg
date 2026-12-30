"use client"

// A text of the agent's that is saved by itself: a configuration file, the
// variables, the instructions, a list of rules.

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Textarea } from "@/components/ui/textarea"
import { cn } from "@/lib/utils"

import { SaveRow, useSaveState } from "./save-row"
import { useTextDraft } from "./text-drafts"
import { useAgentPage } from "./use-agents"

export interface AgentTextFieldProps {
  /** Tells this text from the agent's others. */
  field: string
  /** What the text area is called. */
  label: string
  /** What is stored now. */
  stored: string
  /** Stores the text; its rejection is shown under it. */
  write: (text: string) => Promise<void>
  /** Why the text can't be stored as it is. */
  check?: (text: string) => string | null
  /** A failed write in words; by default the error's own. */
  describeError?: (error: unknown) => string
  placeholder?: string
  /** Hidden until it is worked in: it holds credentials. */
  covered?: boolean
  className?: string
  /** Under the text area. */
  children?: ReactNode
}

export function AgentTextField({
  field,
  label,
  stored,
  write,
  check,
  describeError,
  placeholder,
  covered = false,
  className,
  children,
}: AgentTextFieldProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = useAgentPage()
  const { text, setText, dirty, outdated, discard, saved } = useTextDraft(
    agent.agent_type,
    field,
    stored
  )
  const state = useSaveState()
  const problem = dirty && check ? check(text) : null

  const store = async () => {
    const done = await state.run(async () => {
      await write(text)
      saved(text)
    }, describeError)
    if (done) {
      toast.success(t("toasts.configSaved"), {
        description: t("toasts.configSavedHint"),
      })
    }
  }

  return (
    <div className="space-y-2">
      <div className="group relative">
        <Textarea
          aria-label={label}
          value={text}
          onChange={(event) => {
            setText(event.target.value)
            state.clear()
          }}
          placeholder={placeholder}
          spellCheck={false}
          dir="ltr"
          className={cn(
            "max-h-96 min-h-40 overflow-y-auto font-mono text-xs md:text-xs",
            className
          )}
        />
        {covered ? (
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-0 rounded-xl bg-background/10 backdrop-blur-[3px] transition-opacity duration-200 group-focus-within:opacity-0"
          />
        ) : null}
      </div>
      {children}
      <SaveRow
        state={state}
        dirty={dirty}
        outdated={outdated}
        problem={problem}
        onSave={() => void store()}
        onDiscard={discard}
      />
    </div>
  )
}
