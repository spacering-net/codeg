import { render, screen } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import {
  FileTree,
  FileTreeFile,
  FileTreeFolder,
} from "@/components/ai-elements/file-tree"

import { CommitFileTreeRowContent } from "./commit-file-tree-row"

function renderRow(status?: string) {
  render(
    <FileTree expanded={new Set(["src"])}>
      <FileTreeFolder path="src" name="src">
        <FileTreeFile path="src/a.ts" name="a.ts">
          <CommitFileTreeRowContent
            path="src/a.ts"
            name="a.ts"
            status={status}
            statusKind={status ? "modified" : undefined}
            additions={3}
            deletions={1}
          />
        </FileTreeFile>
      </FileTreeFolder>
    </FileTree>
  )
  const row = screen
    .getAllByRole("treeitem")
    .find((item) => item.getAttribute("data-tree-row-path") === "src/a.ts")
  if (!row) throw new Error("row not rendered")
  return row
}

describe("CommitFileTreeRowContent", () => {
  it("leads with the file icon, in the slot a folder spends on its chevron", () => {
    // A leading status letter (one or two characters) pushed each file name a
    // different distance from the folder names above it.
    const row = renderRow("M")

    const slot = row.firstElementChild
    expect(slot).toHaveClass("size-4", "justify-center")
    expect(slot?.querySelector(".lucide-file")).not.toBeNull()
    expect(slot?.nextElementSibling).toHaveTextContent("a.ts")
  })

  it("ends with the status letter in a fixed-width column", () => {
    const row = renderRow(" M")

    const status = row.lastElementChild
    // Porcelain codes carry a blank column; it would otherwise be centered
    // as a space beside the letter.
    expect(status).toHaveTextContent(/^M$/)
    expect(status).toHaveClass("w-4", "text-center")
  })

  it("leaves the status column out when no status is given", () => {
    const row = renderRow()

    // The row ends at the +/- counts.
    expect(row.lastElementChild?.querySelector(".lucide-plus")).not.toBeNull()
  })
})
