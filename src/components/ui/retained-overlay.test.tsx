import { render, screen } from "@testing-library/react"
import { expect, it } from "vitest"
import { OverlayHostHiddenProvider } from "./overlay-host-hidden"
import {
  AlertDialog,
  AlertDialogContent,
  AlertDialogTitle,
} from "./alert-dialog"
import { Dialog, DialogContent, DialogTitle } from "./dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
} from "./dropdown-menu"
import { Popover, PopoverContent } from "./popover"
import { Select, SelectContent, SelectItem } from "./select"

it.each(["dialog", "alert-dialog", "menu", "popover", "select"])(
  "removes a retained ask's %s portal when its host is hidden",
  (kind) => {
    const content =
      kind === "dialog" ? (
        <Dialog open>
          <DialogContent>
            <DialogTitle>Owned overlay</DialogTitle>
          </DialogContent>
        </Dialog>
      ) : kind === "alert-dialog" ? (
        <AlertDialog open>
          <AlertDialogContent>
            <AlertDialogTitle>Owned overlay</AlertDialogTitle>
          </AlertDialogContent>
        </AlertDialog>
      ) : kind === "menu" ? (
        <DropdownMenu open>
          <DropdownMenuContent>
            <DropdownMenuItem>Owned overlay</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      ) : kind === "popover" ? (
        <Popover open>
          <PopoverContent>Owned overlay</PopoverContent>
        </Popover>
      ) : (
        <Select open>
          <SelectContent>
            <SelectItem value="one">Owned overlay</SelectItem>
          </SelectContent>
        </Select>
      )
    const panel = (hidden: boolean) => (
      <OverlayHostHiddenProvider hidden={hidden}>
        {content}
      </OverlayHostHiddenProvider>
    )
    const { rerender } = render(panel(false))
    expect(screen.getAllByText("Owned overlay").length).toBeGreaterThan(0)
    rerender(panel(true))
    expect(screen.queryAllByText("Owned overlay")).toHaveLength(0)
  }
)
