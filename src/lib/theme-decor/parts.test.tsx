/**
 * Every part of a theme's `decor` finds the real component it is named after.
 * The selectors are in `compile.ts`, the markers they look for in the
 * components: change either and one of these fails, or one of the tests of
 * the larger components, which ask `decorPartOf` themselves (cards over the
 * composer, the composers, the mention list, tabs, the sidebar).
 */

import type { ReactElement } from "react"
import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { Message, MessageContent } from "@/components/ai-elements/message"
import { NoticeLine } from "@/components/chat/composer/composer-notice"
import { AttentionCard } from "@/components/chat/stop-card/attention-card"
import { WelcomeHero, WelcomeTip } from "@/components/chat/welcome-hero"
import { Island } from "@/components/layout/island"
import { IslandTab } from "@/components/layout/island-tab"
import { SettingsSection } from "@/components/shared/settings-section"
import {
  AlertDialog,
  AlertDialogContent,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { AppToaster } from "@/components/ui/app-toaster"
import { Button } from "@/components/ui/button"
import { Card } from "@/components/ui/card"
import { Checkbox } from "@/components/ui/checkbox"
import {
  Combobox,
  ComboboxChips,
  ComboboxChipsInput,
  ComboboxContent,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
} from "@/components/ui/combobox"
import { Command, CommandItem, CommandList } from "@/components/ui/command"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog"
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  HoverCard,
  HoverCardContent,
  HoverCardTrigger,
} from "@/components/ui/hover-card"
import { Input } from "@/components/ui/input"
import { InputGroup, InputGroupInput } from "@/components/ui/input-group"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { Progress } from "@/components/ui/progress"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Slider } from "@/components/ui/slider"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { Textarea } from "@/components/ui/textarea"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import enMessages from "@/i18n/messages/en.json"
import { PARTS } from "./compile"
import { decorPartOf } from "./test-parts"
import type { DecorPart } from "./types"

vi.mock("next-themes", () => ({
  useTheme: () => ({ resolvedTheme: "light" }),
}))

const show = (ui: ReactElement) =>
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )

/** The element with this text is in `part`. */
function expectPart(text: string, part: DecorPart) {
  expect(decorPartOf(screen.getByText(text), part), text).not.toBeNull()
}

/** What is a part itself, by role: in `part`, and in its active look when
 *  that is `active`. */
function expectIs(element: Element, part: DecorPart, active?: boolean) {
  expect(decorPartOf(element, part)).toBe(element)
  if (active !== undefined) {
    expect(decorPartOf(element, part, "active")).toBe(active ? element : null)
  }
}

beforeEach(() => {
  // Radix and cmdk ask for these; jsdom has none of them.
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    }
  )
  Element.prototype.scrollIntoView ??= () => {}
  Element.prototype.hasPointerCapture ??= () => false
})

afterEach(() => {
  toast.dismiss()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe("a theme's look finds", () => {
  it("islands, and the tab on one", () => {
    show(
      <>
        <Island>content</Island>
        <IslandTab>name</IslandTab>
      </>
    )
    expectPart("content", "island")
    expectPart("name", "tab")
    expect(decorPartOf(screen.getByText("name"), "island")).toBeNull()
  })

  it("the user's messages, not the agent's", () => {
    show(
      <>
        <Message from="user">
          <MessageContent>asked</MessageContent>
        </Message>
        <Message from="assistant">
          <MessageContent>answered</MessageContent>
        </Message>
      </>
    )
    expectPart("asked", "message")
    expect(decorPartOf(screen.getByText("answered"), "message")).toBeNull()
  })

  it("the cards over the composer", () => {
    show(
      <>
        <NoticeLine slot="a" text="line" />
        <AttentionCard slot="b" title="card" />
      </>
    )
    expectPart("line", "notice")
    expectPart("card", "notice")
  })

  it("buttons, the main one apart", () => {
    show(
      <>
        <Button>main</Button>
        <Button variant="outline">outline</Button>
        <Button variant="secondary" aria-expanded>
          open
        </Button>
        <Button variant="ghost">ghost</Button>
      </>
    )
    const button = (name: string) => screen.getByRole("button", { name })
    expectIs(button("main"), "buttonPrimary", false)
    expect(decorPartOf(button("main"), "button")).toBeNull()
    expectIs(button("outline"), "button", false)
    expectIs(button("open"), "button", true)
    expect(decorPartOf(button("ghost"), "button")).toBeNull()
  })

  it("fields", () => {
    show(
      <>
        <Input aria-label="input" />
        <Textarea aria-label="textarea" />
        <Select>
          <SelectTrigger aria-label="select">
            <SelectValue />
          </SelectTrigger>
        </Select>
        <InputGroup>
          <InputGroupInput aria-label="group" />
        </InputGroup>
        <Combobox items={["one"]} multiple>
          <ComboboxChips>
            <ComboboxChipsInput aria-label="chips" />
          </ComboboxChips>
        </Combobox>
      </>
    )
    for (const name of ["input", "textarea", "select", "group", "chips"]) {
      expect(
        decorPartOf(screen.getByLabelText(name), "field"),
        name
      ).not.toBeNull()
    }
    act(() => screen.getByLabelText("input").focus())
    expectIs(screen.getByLabelText("input"), "field", true)
    expectIs(screen.getByLabelText("textarea"), "field", false)
  })

  it("dropdown menus, their submenus and items", () => {
    show(
      <DropdownMenu open>
        <DropdownMenuTrigger>open</DropdownMenuTrigger>
        <DropdownMenuContent>
          <DropdownMenuItem>item</DropdownMenuItem>
          <DropdownMenuCheckboxItem>checkbox</DropdownMenuCheckboxItem>
          <DropdownMenuRadioGroup>
            <DropdownMenuRadioItem value="a">radio</DropdownMenuRadioItem>
          </DropdownMenuRadioGroup>
          <DropdownMenuSub open>
            <DropdownMenuSubTrigger>more</DropdownMenuSubTrigger>
            <DropdownMenuSubContent>
              <DropdownMenuItem>nested</DropdownMenuItem>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        </DropdownMenuContent>
      </DropdownMenu>
    )
    for (const name of ["item", "checkbox", "radio", "more", "nested"]) {
      expectPart(name, "menu")
      expectPart(name, "menuItem")
    }
    expect(decorPartOf(screen.getByText("nested"), "menu")).not.toBe(
      decorPartOf(screen.getByText("item"), "menu")
    )
    act(() => screen.getByText("item").focus())
    expectIs(screen.getByText("item"), "menuItem", true)
    expectIs(screen.getByText("checkbox"), "menuItem", false)
  })

  it("context menus, their submenus and items", () => {
    show(
      <ContextMenu>
        <ContextMenuTrigger>here</ContextMenuTrigger>
        <ContextMenuContent>
          <ContextMenuItem>item</ContextMenuItem>
          <ContextMenuSub open>
            <ContextMenuSubTrigger>more</ContextMenuSubTrigger>
            <ContextMenuSubContent>
              <ContextMenuItem>nested</ContextMenuItem>
            </ContextMenuSubContent>
          </ContextMenuSub>
        </ContextMenuContent>
      </ContextMenu>
    )
    fireEvent.contextMenu(screen.getByText("here"))
    for (const name of ["item", "more", "nested"]) {
      expectPart(name, "menu")
      expectPart(name, "menuItem")
    }
  })

  it("the lists of selects, comboboxes and commands", () => {
    show(
      <>
        <Select open value="a">
          <SelectTrigger>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="a">chosen</SelectItem>
          </SelectContent>
        </Select>
        <Combobox items={["found"]} open>
          <ComboboxInput aria-label="combobox" />
          <ComboboxContent>
            <ComboboxList>
              {(item: string) => (
                <ComboboxItem key={item} value={item}>
                  {item}
                </ComboboxItem>
              )}
            </ComboboxList>
          </ComboboxContent>
        </Combobox>
        <Command>
          <CommandList>
            <CommandItem>first</CommandItem>
            <CommandItem>second</CommandItem>
          </CommandList>
        </Command>
      </>
    )
    const chosen = document.querySelector('[data-slot="select-item"]')!
    expect(decorPartOf(chosen, "menu")).not.toBeNull()
    expectIs(chosen, "menuItem")
    expectPart("found", "menu")
    expectPart("found", "menuItem")
    expectIs(screen.getByText("first"), "menuItem", true)
    expectIs(screen.getByText("second"), "menuItem", false)
  })

  it("popovers and hover cards", () => {
    show(
      <>
        <Popover open>
          <PopoverTrigger />
          <PopoverContent>popover</PopoverContent>
        </Popover>
        <HoverCard open>
          <HoverCardTrigger />
          <HoverCardContent>hover card</HoverCardContent>
        </HoverCard>
      </>
    )
    expectPart("popover", "menu")
    expectPart("hover card", "menu")
  })

  it.each([
    [
      "dialogs",
      <Dialog key="d" open>
        <DialogContent>
          <DialogTitle>title</DialogTitle>
        </DialogContent>
      </Dialog>,
    ],
    [
      "alert dialogs",
      <AlertDialog key="a" open>
        <AlertDialogContent>
          <AlertDialogTitle>title</AlertDialogTitle>
        </AlertDialogContent>
      </AlertDialog>,
    ],
    [
      "drawers",
      <Drawer key="w" open>
        <DrawerContent>
          <DrawerTitle>title</DrawerTitle>
        </DrawerContent>
      </Drawer>,
    ],
  ])("%s", (_name, ui) => {
    show(ui)
    expectPart("title", "dialog")
  })

  it("drawers whole, with the grabber a phone's has over its content", () => {
    show(
      <Drawer open>
        <DrawerContent>
          <DrawerTitle>title</DrawerTitle>
        </DrawerContent>
      </Drawer>
    )
    expectIs(screen.getByRole("dialog"), "dialog")
  })

  it("switches, checkboxes and radio buttons, on and off", () => {
    show(
      <>
        <Switch aria-label="switch on" checked />
        <Switch aria-label="switch off" />
        <Checkbox aria-label="checkbox on" checked />
        <Checkbox aria-label="checkbox off" />
        <RadioGroup value="a">
          <RadioGroupItem aria-label="radio on" value="a" />
          <RadioGroupItem aria-label="radio off" value="b" />
        </RadioGroup>
      </>
    )
    for (const kind of ["switch", "checkbox", "radio"]) {
      expectIs(screen.getByLabelText(`${kind} on`), "toggle", true)
      expectIs(screen.getByLabelText(`${kind} off`), "toggle", false)
    }
  })

  it("tabs", () => {
    show(
      <Tabs value="a">
        <TabsList>
          <TabsTrigger value="a">one</TabsTrigger>
          <TabsTrigger value="b">two</TabsTrigger>
        </TabsList>
      </Tabs>
    )
    expectPart("one", "tabs")
    const active = (name: string) =>
      decorPartOf(screen.getByRole("tab", { name }), "tabs", "active")
    expect(active("one")).toBe(screen.getByRole("tab", { name: "one" }))
    expect(active("two")).toBeNull()
    expect(PARTS.tabs.hover).toContain('[data-slot="tabs-trigger"]')
  })

  it("cards, and the blocks of the settings", () => {
    show(
      <>
        <Card>card</Card>
        <SettingsSection title="settings">
          <p>option</p>
        </SettingsSection>
      </>
    )
    expectPart("card", "card")
    expectPart("option", "card")
  })

  it("notifications and their buttons", async () => {
    show(<AppToaster closeButton />)
    act(() => {
      toast("said", {
        action: { label: "do", onClick: () => {} },
        cancel: { label: "leave", onClick: () => {} },
      })
    })
    const said = await screen.findByText("said")
    expect(decorPartOf(said, "toast")).not.toBeNull()
    expectIs(screen.getByText("do"), "buttonPrimary")
    expectIs(screen.getByText("leave"), "button")
    expectIs(document.querySelector("[data-close-button]")!, "button")
  })

  it("tooltips", () => {
    show(
      <TooltipProvider>
        <Tooltip open>
          <TooltipTrigger />
          <TooltipContent>tip</TooltipContent>
        </Tooltip>
      </TooltipProvider>
    )
    expect(decorPartOf(screen.getAllByText("tip")[0], "tooltip")).not.toBeNull()
  })

  it("what fills a progress bar and a slider", () => {
    const { container } = show(
      <>
        <Progress value={40} />
        <Slider value={[40]} />
      </>
    )
    expect(
      container.querySelectorAll(PARTS.progress.base.join(", "))
    ).toHaveLength(2)
  })

  it("the overlay scrollbars", () => {
    const queue: (() => void)[] = []
    const later = (run: () => void) => queue.push(run)
    vi.stubGlobal("requestIdleCallback", later)
    vi.stubGlobal("cancelIdleCallback", () => {})
    vi.stubGlobal("requestAnimationFrame", later)
    vi.stubGlobal("cancelAnimationFrame", () => {})
    // The library leaves an element without a size alone.
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(200)
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(200)
    show(<ScrollArea>long</ScrollArea>)
    for (let round = 0; round < 2; round++) {
      act(() => queue.splice(0).forEach((run) => run()))
    }
    expect(
      document.querySelector(PARTS.scrollbar.base.join(", "))
    ).not.toBeNull()
  })

  it("the welcome page's lines, for what lies on them", () => {
    const { container } = show(
      <>
        <WelcomeHero />
        <WelcomeTip />
      </>
    )
    for (const name of ["title", "tip"]) {
      expect(
        container.querySelector(`[data-welcome-ledge="${name}"]`)
      ).not.toBeNull()
    }
  })
})
