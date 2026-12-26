"use client"

import { useState } from "react"
import { FileSearch, MonitorDot } from "lucide-react"

import { ServerFileBrowserDialog } from "@/components/shared/server-file-browser-dialog"
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group"
import { isLocalDesktop, openFileDialog } from "@/lib/platform"

interface BinaryPathInputProps {
  id?: string
  value: string
  onValueChange(path: string): void
  placeholder?: string
  disabled?: boolean
  /** The picker button's accessible name and the file browser's title. */
  browseLabel: string
}

/**
 * A program path with a file picker on its trailing edge — the file-picking
 * counterpart of `DirectoryPathInput`. The OS dialog opens only when this
 * window's files are the backend's (the local desktop app); otherwise the
 * in-app browser walks the host that runs the agent. A pick only fills the
 * field in; using it stays with the form.
 */
export function BinaryPathInput({
  id,
  value,
  onValueChange,
  placeholder,
  disabled,
  browseLabel,
}: BinaryPathInputProps) {
  const [browserOpen, setBrowserOpen] = useState(false)
  const nativePicker = isLocalDesktop()

  const browse = async () => {
    if (!nativePicker) {
      setBrowserOpen(true)
      return
    }
    const selected = await openFileDialog({
      multiple: false,
      title: browseLabel,
    })
    const path = Array.isArray(selected) ? selected[0] : selected
    if (path) onValueChange(path)
  }

  return (
    <>
      <InputGroup>
        <InputGroupInput
          id={id}
          value={value}
          onChange={(event) => onValueChange(event.target.value)}
          placeholder={placeholder}
          disabled={disabled}
          autoComplete="off"
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          className="font-mono"
        />
        <InputGroupAddon align="inline-end" className="py-0">
          <InputGroupButton
            size="icon-xs"
            variant="ghost"
            type="button"
            onClick={() => void browse()}
            disabled={disabled}
            aria-label={browseLabel}
            title={browseLabel}
          >
            {nativePicker ? (
              <MonitorDot className="size-3.5" />
            ) : (
              <FileSearch className="size-3.5" />
            )}
          </InputGroupButton>
        </InputGroupAddon>
      </InputGroup>

      <ServerFileBrowserDialog
        open={browserOpen}
        onOpenChange={setBrowserOpen}
        onSelect={(paths) => {
          if (paths[0]) onValueChange(paths[0])
        }}
        title={browseLabel}
        multiple={false}
      />
    </>
  )
}
