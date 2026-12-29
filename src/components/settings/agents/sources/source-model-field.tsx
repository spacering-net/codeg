"use client"

import { useState } from "react"
import { ChevronsUpDown } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import { SourceModelList, useSourceModels } from "./source-model-list"

/**
 * A model of a source: one the agent offers there, read by starting it once
 * the list is opened, or an id typed. `null` is a choice of its own, called
 * `noneLabel`.
 */
export function SourceModelField({
  id,
  kind,
  source,
  value,
  noneLabel,
  disabled = false,
  onChange,
}: {
  id?: string
  kind: AgentType
  source: AgentInstanceId
  value: string | null
  noneLabel: string
  disabled?: boolean
  onChange: (model: string | null) => void
}) {
  const [open, setOpen] = useState(false)
  const { offered, read } = useSourceModels(kind, source)
  const models = offered?.state === "read" ? offered.models : []

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (!next) return
        if (offered === null || offered.state === "failed") read()
      }}
    >
      <PopoverTrigger asChild>
        <Button
          id={id}
          type="button"
          variant="outline"
          size="sm"
          role="combobox"
          aria-expanded={open}
          disabled={disabled}
          className="w-60 justify-between bg-background font-normal"
        >
          <span
            className={cn(
              "truncate",
              value === null && "text-muted-foreground"
            )}
          >
            {value === null
              ? noneLabel
              : (models.find((model) => model.value === value)?.name ?? value)}
          </span>
          <ChevronsUpDown aria-hidden className="size-3.5 opacity-50" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-72 gap-0 overflow-hidden p-0">
        <SourceModelList
          offered={offered}
          value={value}
          noneLabel={noneLabel}
          onPick={(model) => {
            setOpen(false)
            if (model !== value) onChange(model)
          }}
        />
      </PopoverContent>
    </Popover>
  )
}
