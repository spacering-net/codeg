import { NodeViewWrapper, type ReactNodeViewProps } from "@tiptap/react"
import { useCallback } from "react"

import { cn } from "@/lib/utils"

import { ReferenceBadge } from "../badges/reference-badge"
import type { ReferenceAttrs } from "../types"
import { AgentOptionsButton } from "./agent-options-button"

/**
 * React node view for the `reference` atom. Renders the inline badge and marks
 * the surface non-editable so the caret treats the whole reference as one unit.
 * An agent's has a button beside it for what it is to run with.
 */
export function ReferenceView({
  node,
  editor,
  updateAttributes,
}: ReactNodeViewProps) {
  const attrs = node.attrs as ReferenceAttrs
  const update = useCallback(
    (next: Pick<ReferenceAttrs, "label" | "uri">) => {
      // Locked while it sends, say.
      if (editor.isEditable) updateAttributes(next)
    },
    [editor, updateAttributes]
  )
  const uri = attrs.refType === "agent" ? attrs.uri : null
  return (
    <NodeViewWrapper
      as="span"
      className={cn(
        "codeg-reference",
        uri && "inline-flex max-w-full items-center align-middle"
      )}
      contentEditable={false}
    >
      <ReferenceBadge data={attrs} />
      {uri ? (
        <AgentOptionsButton
          agentType={attrs.meta?.agentType ?? attrs.id}
          label={attrs.label || attrs.id}
          uri={uri}
          onChange={update}
        />
      ) : null}
    </NodeViewWrapper>
  )
}
