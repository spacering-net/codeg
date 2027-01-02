import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { describe, expect, it } from "vitest"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"

import JsonRenderBlock from "./json-render-block"

const line = (patch: object) => JSON.stringify(patch)

/** `setState` of `value` at `path`: what an event's binding wrote shows in
 *  the echo line. */
const set = (path: string, value: unknown) => ({
  action: "setState",
  params: { statePath: path, value },
})

/** A card's spec: the element under test (with the `more` elements it
 *  holds), then a line of text — the `echo` template over the state — that
 *  shows what the element wrote. */
function source(
  element: object,
  {
    more = {},
    state = {},
    echo,
  }: {
    more?: Record<string, object>
    state?: Record<string, unknown>
    echo?: string
  } = {}
): string {
  const elements: Record<string, object> = {
    main: {
      type: "Stack",
      props: {},
      children: echo ? ["element", "echo"] : ["element"],
    },
    element,
    ...more,
  }
  if (echo) {
    elements.echo = { type: "Text", props: { text: { $template: echo } } }
  }
  return [
    line({ op: "add", path: "/root", value: "main" }),
    ...Object.entries(elements).map(([key, value]) =>
      line({ op: "add", path: `/elements/${key}`, value })
    ),
    ...Object.entries(state).map(([key, value]) =>
      line({ op: "add", path: `/state/${key}`, value })
    ),
  ].join("\n")
}

function draw(element: object, options?: Parameters<typeof source>[1]) {
  return render(
    <JsonRenderBlock
      source={source(element, options)}
      fallback={<pre>not a spec</pre>}
    />
  )
}

const slot = (name: string) =>
  document.querySelector<HTMLElement>(`[data-slot="${name}"]`)

describe("json-render's catalog drawn with Codeg's components", () => {
  it("Button: Codeg's pill, its variant, disabled, and press", async () => {
    draw(
      { type: "Stack", props: {}, children: ["go", "del", "off"] },
      {
        more: {
          go: { type: "Button", props: { label: "Go", variant: "primary" } },
          del: {
            type: "Button",
            props: { label: "Delete", variant: "danger" },
            on: { press: set("/fired", "press") },
          },
          off: {
            type: "Button",
            props: { label: "Later", variant: "secondary", disabled: true },
          },
        },
        echo: "fired=${/fired}",
      }
    )
    const go = screen.getByRole("button", { name: "Go" })
    expect(go).toHaveAttribute("data-slot", "button")
    expect(go).toHaveAttribute("data-variant", "default")
    expect(go).toHaveClass("rounded-4xl")
    expect(go).toBeEnabled()
    // A label longer than the card wraps in it.
    expect(go).toHaveClass("max-w-full", "h-auto", "whitespace-normal")
    expect(go).not.toHaveClass("whitespace-nowrap")
    const del = screen.getByRole("button", { name: "Delete" })
    expect(del).toHaveAttribute("data-variant", "destructive")
    const off = screen.getByRole("button", { name: "Later" })
    expect(off).toHaveAttribute("data-variant", "secondary")
    expect(off).toBeDisabled()

    fireEvent.click(del)
    expect(await screen.findByText("fired=press")).toBeInTheDocument()
  })

  it("Badge: Codeg's badge in the spec's variant", () => {
    draw({ type: "Badge", props: { text: "Beta", variant: "secondary" } })
    const badge = screen.getByText("Beta")
    expect(badge).toHaveAttribute("data-slot", "badge")
    expect(badge).toHaveAttribute("data-variant", "secondary")
    expect(badge).toHaveClass("rounded-4xl")
  })

  it("Input: Codeg's field, bound both ways, its checks on blur, submit on Enter", async () => {
    draw(
      {
        type: "Input",
        props: {
          label: "Name",
          name: "name",
          placeholder: "Who",
          value: { $bindState: "/name" },
          checks: [{ type: "required", message: "Needed" }],
        },
        on: { submit: set("/fired", "submit") },
      },
      { state: { name: "" }, echo: "name=${/name} fired=${/fired}" }
    )
    const input = screen.getByLabelText("Name")
    expect(input).toHaveAttribute("data-slot", "input")
    expect(input).toHaveClass("rounded-4xl")
    expect(input).toHaveAttribute("placeholder", "Who")
    expect(input).toHaveAttribute("type", "text")

    fireEvent.blur(input)
    expect(await screen.findByText("Needed")).toBeInTheDocument()
    expect(input).toHaveAttribute("aria-invalid", "true")

    fireEvent.change(input, { target: { value: "Ada" } })
    expect(await screen.findByText("name=Ada fired=")).toBeInTheDocument()
    fireEvent.keyDown(input, { key: "Enter" })
    expect(await screen.findByText("name=Ada fired=submit")).toBeInTheDocument()
  })

  it("Textarea: Codeg's field, three rows, bound both ways", async () => {
    draw(
      {
        type: "Textarea",
        props: {
          label: "Notes",
          name: "notes",
          value: { $bindState: "/notes" },
        },
      },
      { state: { notes: "" }, echo: "notes=${/notes}" }
    )
    const field = screen.getByLabelText("Notes")
    expect(field).toHaveAttribute("data-slot", "textarea")
    expect(field).toHaveClass("rounded-xl", "bg-input/30")
    expect(field).toHaveAttribute("rows", "3")

    fireEvent.change(field, { target: { value: "Later" } })
    expect(await screen.findByText("notes=Later")).toBeInTheDocument()
  })

  it("Select: Codeg's trigger and list, the pick bound, change fired", async () => {
    const user = userEvent.setup()
    draw(
      {
        type: "Select",
        props: {
          label: "Size",
          name: "size",
          options: ["Small", "Large"],
          value: { $bindState: "/size" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { size: "" }, echo: "size=${/size} fired=${/fired}" }
    )
    const trigger = screen.getByRole("combobox")
    expect(trigger).toHaveAttribute("data-slot", "select-trigger")
    expect(trigger).toHaveClass("rounded-4xl", "w-full")
    expect(trigger).toHaveTextContent("Select...")

    await user.click(trigger)
    const list = await screen.findByRole("listbox")
    await user.click(within(list).getByRole("option", { name: "Large" }))
    expect(
      await screen.findByText("size=Large fired=change")
    ).toBeInTheDocument()
  })

  it("Checkbox: Codeg's box, its label, checked bound, change fired", async () => {
    draw(
      {
        type: "Checkbox",
        props: {
          label: "Agree",
          name: "agree",
          checked: { $bindState: "/agree" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { agree: false }, echo: "agree=${/agree} fired=${/fired}" }
    )
    const box = screen.getByRole("checkbox", { name: "Agree" })
    expect(box).toHaveAttribute("data-slot", "checkbox")
    expect(box).toHaveClass("focus-visible:ring-3")
    expect(box).not.toHaveClass("shadow-xs")

    fireEvent.click(box)
    expect(
      await screen.findByText("agree=true fired=change")
    ).toBeInTheDocument()
    expect(box).toBeChecked()
  })

  it("Radio: Codeg's radio group, the pick bound, change fired", async () => {
    draw(
      {
        type: "Radio",
        props: {
          label: "Colour",
          name: "colour",
          options: ["Red", "Blue"],
          value: { $bindState: "/colour" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { colour: "Red" }, echo: "colour=${/colour} fired=${/fired}" }
    )
    const red = screen.getByRole("radio", { name: "Red" })
    const blue = screen.getByRole("radio", { name: "Blue" })
    expect(red).toHaveAttribute("data-slot", "radio-group-item")
    expect(red).toHaveClass("data-checked:bg-primary")
    expect(red).toBeChecked()

    fireEvent.click(blue)
    expect(
      await screen.findByText("colour=Blue fired=change")
    ).toBeInTheDocument()
    expect(blue).toBeChecked()
  })

  it("Switch: Codeg's switch, checked bound, change fired", async () => {
    draw(
      {
        type: "Switch",
        props: {
          label: "Alerts",
          name: "alerts",
          checked: { $bindState: "/alerts" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { alerts: false }, echo: "alerts=${/alerts} fired=${/fired}" }
    )
    const toggle = screen.getByRole("switch", { name: "Alerts" })
    expect(toggle).toHaveAttribute("data-slot", "switch")
    expect(toggle).toHaveClass("bg-muted-foreground/30")

    fireEvent.click(toggle)
    expect(
      await screen.findByText("alerts=true fired=change")
    ).toBeInTheDocument()
    expect(toggle).toHaveAttribute("aria-checked", "true")
  })

  it("Slider: Codeg's slider, its range and step, the value bound", async () => {
    draw(
      {
        type: "Slider",
        props: {
          label: "Volume",
          min: 0,
          max: 10,
          step: 2,
          value: { $bindState: "/volume" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { volume: 4 }, echo: "volume=${/volume} fired=${/fired}" }
    )
    expect(slot("slider")).toHaveClass("data-[disabled]:cursor-not-allowed")
    const thumb = screen.getByRole("slider")
    expect(thumb).toHaveAttribute("aria-valuemin", "0")
    expect(thumb).toHaveAttribute("aria-valuemax", "10")
    expect(thumb).toHaveAttribute("aria-valuenow", "4")

    fireEvent.keyDown(thumb, { key: "ArrowRight" })
    expect(await screen.findByText("volume=6 fired=change")).toBeInTheDocument()
    expect(thumb).toHaveAttribute("aria-valuenow", "6")
  })

  it("Tabs: Codeg's tab list, the active tab bound, change fired", async () => {
    draw(
      {
        type: "Tabs",
        props: {
          tabs: [
            { label: "One", value: "one" },
            { label: "Two", value: "two" },
          ],
          value: { $bindState: "/tab" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { tab: "one" }, echo: "tab=${/tab} fired=${/fired}" }
    )
    expect(screen.getByRole("tablist")).toHaveAttribute(
      "data-slot",
      "tabs-list"
    )
    expect(screen.getByRole("tablist")).toHaveClass("rounded-4xl")
    expect(screen.getByRole("tab", { name: "One" })).toHaveAttribute(
      "aria-selected",
      "true"
    )

    fireEvent.mouseDown(screen.getByRole("tab", { name: "Two" }))
    expect(await screen.findByText("tab=two fired=change")).toBeInTheDocument()
    expect(screen.getByRole("tab", { name: "Two" })).toHaveAttribute(
      "aria-selected",
      "true"
    )
  })

  it("Separator: Codeg's rule in the spec's orientation", () => {
    draw({ type: "Separator", props: { orientation: "vertical" } })
    const rule = slot("separator")
    expect(rule).toHaveAttribute("data-orientation", "vertical")
    expect(rule).toHaveClass("bg-border", "mx-2", "h-full")
  })

  it("Collapsible: Codeg's collapsible, shut until its title is pressed", async () => {
    draw(
      {
        type: "Collapsible",
        props: { title: "More", defaultOpen: false },
        children: ["inside"],
      },
      {
        more: {
          inside: { type: "Text", props: { text: "The rest" } },
        },
      }
    )
    expect(slot("collapsible")).not.toBeNull()
    const trigger = screen.getByRole("button", { name: "More" })
    expect(trigger).toHaveAttribute("data-slot", "collapsible-trigger")
    expect(trigger).toHaveClass("rounded-xl")
    expect(trigger).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByText("The rest")).toBeNull()

    fireEvent.click(trigger)
    expect(await screen.findByText("The rest")).toBeInTheDocument()
    expect(trigger).toHaveAttribute("aria-expanded", "true")
  })

  it("Dialog: Codeg's dialog, open by its state path, closed into it", async () => {
    draw(
      {
        type: "Dialog",
        props: { title: "Confirm", description: "Sure?", openPath: "/open" },
        children: ["body"],
      },
      {
        more: { body: { type: "Text", props: { text: "Dialog body" } } },
        state: { open: true },
        echo: "open=${/open}",
      }
    )
    const dialog = screen.getByRole("dialog")
    expect(dialog).toHaveAttribute("data-slot", "dialog-content")
    expect(dialog).toHaveClass("rounded-4xl")
    expect(within(dialog).getByText("Confirm")).toBeInTheDocument()
    expect(within(dialog).getByText("Sure?")).toBeInTheDocument()
    expect(within(dialog).getByText("Dialog body")).toBeInTheDocument()

    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }))
    expect(await screen.findByText("open=false")).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("Dialog: drawn closed while its host is hidden, back when shown", async () => {
    const element = {
      type: "Dialog",
      props: { title: "Confirm", openPath: "/open" },
      children: [],
    }
    const spec = source(element, {
      state: { open: true },
      echo: "open=${/open}",
    })
    const block = (hidden: boolean) => (
      <OverlayHostHiddenProvider hidden={hidden}>
        <JsonRenderBlock source={spec} fallback={<pre>not a spec</pre>} />
      </OverlayHostHiddenProvider>
    )
    const { rerender } = render(block(false))
    expect(screen.getByRole("dialog")).toBeInTheDocument()

    rerender(block(true))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
    // Its state is left open.
    expect(screen.getByText("open=true")).toBeInTheDocument()

    rerender(block(false))
    expect(await screen.findByRole("dialog")).toBeInTheDocument()
  })

  it("Drawer: Codeg's drawer, open by its state path, closed into it", async () => {
    draw(
      {
        type: "Drawer",
        props: { title: "Details", openPath: "/open" },
        children: ["body"],
      },
      {
        more: { body: { type: "Text", props: { text: "Drawer body" } } },
        state: { open: true },
        echo: "open=${/open}",
      }
    )
    expect(await screen.findByText("Details")).toBeInTheDocument()
    expect(screen.getByText("Drawer body")).toBeInTheDocument()
    expect(slot("drawer-popup")).toHaveClass("rounded-4xl")

    fireEvent.click(screen.getByRole("button", { name: "Close" }))
    expect(await screen.findByText("open=false")).toBeInTheDocument()
  })

  it("Avatar: Codeg's avatar in its sizes, initials as the fallback", () => {
    draw(
      { type: "Stack", props: {}, children: ["big", "plain"] },
      {
        more: {
          big: { type: "Avatar", props: { name: "Jane Doe", size: "lg" } },
          plain: { type: "Avatar", props: { name: "ada", size: "md" } },
        },
      }
    )
    const avatars = document.querySelectorAll('[data-slot="avatar"]')
    expect([...avatars].map((a) => a.getAttribute("data-size"))).toEqual([
      "lg",
      "default",
    ])
    expect(avatars[0]).toHaveTextContent("JD")
    expect(avatars[1]).toHaveTextContent("A")
  })

  it("Progress: Codeg's bar at the spec's value, its label above", () => {
    draw({ type: "Progress", props: { value: 40, label: "Upload" } })
    expect(screen.getByText("Upload")).toHaveAttribute("data-slot", "label")
    const indicator = slot("progress-indicator")
    expect(indicator).toHaveClass("transition-transform")
    expect(indicator?.style.transform).toBe("translateX(-60%)")
  })

  it("Skeleton: Codeg's skeleton, its size, round when asked", () => {
    draw(
      { type: "Stack", props: {}, children: ["box", "dot"] },
      {
        more: {
          box: { type: "Skeleton", props: { width: "8rem" } },
          dot: {
            type: "Skeleton",
            props: { width: "2rem", height: "2rem", rounded: true },
          },
        },
      }
    )
    const [box, dot] = document.querySelectorAll<HTMLElement>(
      '[data-slot="skeleton"]'
    )
    expect(box).toHaveClass("bg-muted", "rounded-xl")
    expect(box.style.width).toBe("8rem")
    expect(box.style.height).toBe("1.25rem")
    expect(dot).toHaveClass("rounded-4xl")
  })

  it("Spinner: Codeg's spinner in the spec's size, its label beside it", () => {
    draw({ type: "Spinner", props: { size: "lg", label: "Loading" } })
    expect(slot("synced-spinner")).toHaveClass("size-8")
    expect(screen.getByText("Loading")).toBeInTheDocument()
  })

  it("Tooltip: Codeg's tooltip over the text", async () => {
    draw({
      type: "Tooltip",
      props: { text: "API", content: "Application programming interface" },
    })
    const trigger = screen.getByText("API")
    expect(trigger).toHaveAttribute("data-slot", "tooltip-trigger")

    fireEvent.focus(trigger)
    await waitFor(() => expect(slot("tooltip-content")).not.toBeNull())
    expect(slot("tooltip-content")).toHaveClass("rounded-2xl")
    expect(slot("tooltip-content")).toHaveTextContent(
      "Application programming interface"
    )
  })

  it("Popover: Codeg's outline button opens Codeg's popover", async () => {
    draw({
      type: "Popover",
      props: { trigger: "More info", content: "The details" },
    })
    const trigger = screen.getByRole("button", { name: "More info" })
    expect(trigger).toHaveAttribute("data-variant", "outline")
    expect(trigger).toHaveClass("rounded-4xl")

    fireEvent.click(trigger)
    const content = await screen.findByText("The details")
    expect(content.closest('[data-slot="popover-content"]')).toHaveClass(
      "rounded-2xl"
    )
  })

  it("DropdownMenu: Codeg's menu, the pick bound, select fired", async () => {
    const user = userEvent.setup()
    draw(
      {
        type: "DropdownMenu",
        props: {
          label: "Sort",
          items: [
            { label: "Newest", value: "new" },
            { label: "Oldest", value: "old" },
          ],
          value: { $bindState: "/sort" },
        },
        on: { select: set("/fired", "select") },
      },
      { state: { sort: "" }, echo: "sort=${/sort} fired=${/fired}" }
    )
    const trigger = screen.getByRole("button", { name: "Sort" })
    expect(trigger).toHaveAttribute("data-variant", "outline")

    await user.click(trigger)
    const oldest = await screen.findByRole("menuitem", { name: "Oldest" })
    expect(oldest).toHaveAttribute("data-slot", "dropdown-menu-item")
    expect(slot("dropdown-menu-content")).toHaveClass("rounded-2xl")
    await user.click(oldest)
    expect(await screen.findByText("sort=old fired=select")).toBeInTheDocument()
  })

  it("Toggle: Codeg's toggle in the spec's variant, pressed bound", async () => {
    draw(
      {
        type: "Toggle",
        props: {
          label: "Bold",
          variant: "outline",
          pressed: { $bindState: "/bold" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { bold: false }, echo: "bold=${/bold} fired=${/fired}" }
    )
    const toggle = screen.getByRole("button", { name: "Bold" })
    expect(toggle).toHaveAttribute("data-slot", "toggle")
    expect(toggle).toHaveClass("rounded-4xl", "border-input")
    expect(toggle).toHaveAttribute("aria-pressed", "false")

    fireEvent.click(toggle)
    expect(
      await screen.findByText("bold=true fired=change")
    ).toBeInTheDocument()
    expect(toggle).toHaveAttribute("aria-pressed", "true")
  })

  it("ToggleGroup: Codeg's group; one kept picked, several joined with commas", async () => {
    draw(
      { type: "Stack", props: {}, children: ["size", "style"] },
      {
        more: {
          size: {
            type: "ToggleGroup",
            props: {
              items: [
                { label: "S", value: "s" },
                { label: "M", value: "m" },
              ],
              value: { $bindState: "/size" },
            },
          },
          style: {
            type: "ToggleGroup",
            props: {
              type: "multiple",
              items: [
                { label: "B", value: "b" },
                { label: "I", value: "i" },
              ],
              value: { $bindState: "/style" },
            },
          },
        },
        state: { size: "s", style: "b" },
        echo: "size=${/size} style=${/style}",
      }
    )
    const m = screen.getByRole("radio", { name: "M" })
    expect(m).toHaveAttribute("data-slot", "toggle-group-item")
    expect(m).toHaveClass("rounded-4xl")

    fireEvent.click(m)
    expect(await screen.findByText("size=m style=b")).toBeInTheDocument()
    // Pressing the picked one again leaves it picked.
    fireEvent.click(m)
    expect(screen.getByText("size=m style=b")).toBeInTheDocument()
    expect(m).toHaveAttribute("aria-checked", "true")

    fireEvent.click(screen.getByRole("button", { name: "I" }))
    expect(await screen.findByText("size=m style=b,i")).toBeInTheDocument()
  })

  it("ButtonGroup: Codeg's buttons in Codeg's group, the pick bound", async () => {
    draw(
      {
        type: "ButtonGroup",
        props: {
          buttons: [
            { label: "Day", value: "day" },
            { label: "Week", value: "week" },
          ],
          selected: { $bindState: "/span" },
        },
        on: { change: set("/fired", "change") },
      },
      { state: { span: "day" }, echo: "span=${/span} fired=${/fired}" }
    )
    expect(slot("button-group")).not.toBeNull()
    const day = screen.getByRole("button", { name: "Day" })
    const week = screen.getByRole("button", { name: "Week" })
    expect(day).toHaveAttribute("data-slot", "button")
    expect(day).toHaveAttribute("data-variant", "default")
    expect(day).toHaveAttribute("aria-pressed", "true")
    expect(week).toHaveAttribute("data-variant", "outline")

    fireEvent.click(week)
    expect(
      await screen.findByText("span=week fired=change")
    ).toBeInTheDocument()
    expect(week).toHaveAttribute("data-variant", "default")
  })

  it("Pagination: Codeg's page buttons, the page bound, change fired", async () => {
    draw(
      {
        type: "Pagination",
        props: { totalPages: 10, page: { $bindState: "/page" } },
        on: { change: set("/fired", "change") },
      },
      { state: { page: 2 }, echo: "page=${/page} fired=${/fired}" }
    )
    expect(screen.getByRole("navigation")).toHaveAttribute(
      "aria-label",
      "pagination"
    )
    const current = screen.getByRole("button", { name: "2" })
    expect(current.tagName).toBe("BUTTON")
    expect(current).toHaveAttribute("data-slot", "pagination-link")
    expect(current).toHaveAttribute("aria-current", "page")

    fireEvent.click(screen.getByRole("button", { name: "Go to next page" }))
    expect(await screen.findByText("page=3 fired=change")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "3" })).toHaveAttribute(
      "aria-current",
      "page"
    )
  })
})
