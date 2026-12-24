import { fireEvent, render, screen } from "@testing-library/react"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

// Codeg's Markdown link, reduced to what matters here: it opens its href on
// click, and — like its real context menu — owns a control rendered in a
// portal.
const { opened, copied } = vi.hoisted(() => ({
  opened: vi.fn(),
  copied: vi.fn(),
}))
vi.mock("@/components/ai-elements/markdown-link", async () => {
  const { createPortal } = await import("react-dom")
  return {
    MarkdownLink: ({
      href,
      children,
    }: {
      href?: string
      children?: ReactNode
    }) => (
      <>
        <button
          type="button"
          onClick={(event) => {
            if (!href) return
            event.preventDefault()
            opened(href)
          }}
        >
          {children}
        </button>
        {createPortal(
          <button type="button" onClick={() => copied(href)}>
            Copy link
          </button>,
          document.body
        )}
      </>
    ),
  }
})

import JsonRenderBlock from "./json-render-block"

const line = (patch: object) => JSON.stringify(patch)

/** A link, and a line of text showing what its `press` binding wrote. */
function linkSpec(link: { href: string; on?: object }) {
  return [
    line({ op: "add", path: "/root", value: "main" }),
    line({
      op: "add",
      path: "/elements/main",
      value: { type: "Stack", props: {}, children: ["link", "status"] },
    }),
    line({
      op: "add",
      path: "/elements/link",
      value: {
        type: "Link",
        props: { label: "Docs", href: link.href },
        ...(link.on ? { on: link.on } : {}),
      },
    }),
    line({
      op: "add",
      path: "/elements/status",
      value: { type: "Text", props: { text: { $state: "/pressed" } } },
    }),
    line({ op: "add", path: "/state/pressed", value: "no" }),
  ].join("\n")
}

const PRESS = {
  press: {
    action: "setState",
    params: { statePath: "/pressed", value: "yes" },
  },
}

beforeEach(() => {
  opened.mockClear()
  copied.mockClear()
})

describe("json-render Link in Codeg", () => {
  it("opens the way every chat link opens", () => {
    render(
      <JsonRenderBlock
        source={linkSpec({ href: "https://example.com/docs" })}
        fallback={null}
      />
    )
    fireEvent.click(screen.getByText("Docs"))
    expect(opened).toHaveBeenCalledWith("https://example.com/docs")
  })

  it("fires its press binding and still opens", () => {
    render(
      <JsonRenderBlock
        source={linkSpec({ href: "https://example.com/docs", on: PRESS })}
        fallback={null}
      />
    )
    expect(screen.getByText("no")).toBeInTheDocument()
    fireEvent.click(screen.getByText("Docs"))
    expect(screen.getByText("yes")).toBeInTheDocument()
    expect(opened).toHaveBeenCalledTimes(1)
  })

  it("stays shut when its press binding prevents the default", () => {
    render(
      <JsonRenderBlock
        source={linkSpec({
          href: "https://example.com/docs",
          on: { press: { ...PRESS.press, preventDefault: true } },
        })}
        fallback={null}
      />
    )
    fireEvent.click(screen.getByText("Docs"))
    expect(screen.getByText("yes")).toBeInTheDocument()
    expect(opened).not.toHaveBeenCalled()
  })

  it("only fires press without an href, from a control the keyboard reaches", () => {
    render(
      <JsonRenderBlock
        source={linkSpec({ href: "", on: PRESS })}
        fallback={null}
      />
    )
    const link = screen.getByRole("button", { name: "Docs" })
    fireEvent.click(link)
    expect(screen.getByText("yes")).toBeInTheDocument()
    expect(opened).not.toHaveBeenCalled()
  })

  it("is not pressed by a click in a portal it owns", () => {
    render(
      <JsonRenderBlock
        source={linkSpec({ href: "https://example.com/docs", on: PRESS })}
        fallback={null}
      />
    )
    fireEvent.click(screen.getByText("Copy link"))
    expect(screen.getByText("no")).toBeInTheDocument()
    expect(copied).toHaveBeenCalledTimes(1)
    expect(opened).not.toHaveBeenCalled()
  })
})

describe("json-render Card in Codeg", () => {
  it("draws no shadow, whatever classes the spec gives it", () => {
    const card = (key: string, props: object, children: string[] = []) =>
      line({
        op: "add",
        path: `/elements/${key}`,
        value: { type: "Card", props, children },
      })
    const { container } = render(
      <JsonRenderBlock
        source={[
          line({ op: "add", path: "/root", value: "main" }),
          card("main", { title: "Outer" }, ["inner", "note"]),
          card("inner", { maxWidth: "sm", className: "shadow-lg" }),
          line({
            op: "add",
            path: "/elements/note",
            value: { type: "Text", props: { text: "Inside" } },
          }),
        ].join("\n")}
        fallback={null}
      />
    )
    const cards = container.querySelectorAll('[data-slot="card"]')
    expect(cards).toHaveLength(2)
    for (const node of cards) {
      expect(
        [...node.classList].filter((name) => name.startsWith("shadow-"))
      ).toEqual(["shadow-none"])
    }
    // The rest is json-render's own card.
    expect(screen.getByText("Outer")).toBeInTheDocument()
    expect(screen.getByText("Inside")).toBeInTheDocument()
    expect(cards[1].classList.contains("max-w-[min(20rem,100%)]")).toBe(true)
    expect(cards[1].classList.contains("max-w-xs")).toBe(false)
  })
})

describe("json-render Table in Codeg", () => {
  it("is as wide as its container in a Stack, so a wide one scrolls rather than spilling out", () => {
    const { container } = render(
      <JsonRenderBlock
        source={[
          line({ op: "add", path: "/root", value: "main" }),
          line({
            op: "add",
            path: "/elements/main",
            value: { type: "Stack", props: {}, children: ["table"] },
          }),
          line({
            op: "add",
            path: "/elements/table",
            value: {
              type: "Table",
              props: {
                columns: ["Module", "Gap"],
                rows: [["Overview", "a very long line ".repeat(20)]],
              },
            },
          }),
        ].join("\n")}
        fallback={null}
      />
    )
    // json-render's Stack puts its children at the start, each as wide as
    // what it holds: the table's box must take its container's width for
    // its cells, which never wrap, to scroll inside it.
    const stack = container.querySelector("[data-json-render] > div")
    expect(stack?.classList.contains("items-start")).toBe(true)
    const box = container.querySelector("[data-json-render-table]")
    expect(box?.classList.contains("w-full")).toBe(true)
    expect(box?.classList.contains("overflow-hidden")).toBe(true)
    expect(box?.querySelector('[data-slot="table"]')).not.toBeNull()
    expect(screen.getByText("Overview")).toBeInTheDocument()
  })
})

describe("json-render containers in Codeg", () => {
  it("are never wider than what holds them, so a wide table in nested ones scrolls (#1556)", () => {
    const { container } = render(
      <JsonRenderBlock
        source={JSON.stringify({
          root: "main",
          elements: {
            main: { type: "Stack", props: {}, children: ["inner"] },
            inner: {
              type: "Stack",
              props: { className: "gap-1" },
              children: ["tabs", "grid"],
            },
            tabs: {
              type: "Tabs",
              props: { tabs: [{ label: "Plan", value: "plan" }] },
              children: ["card"],
            },
            card: {
              type: "Card",
              props: { title: "Steps", maxWidth: "lg" },
              children: ["table"],
            },
            table: {
              type: "Table",
              props: { columns: ["Step"], rows: [["long ".repeat(60)]] },
            },
            grid: { type: "Grid", props: { columns: 2 }, children: ["note"] },
            note: { type: "Text", props: { text: "Note" } },
          },
        })}
        fallback={null}
      />
    )
    // jsdom has no layout. What a Stack (`items-start`) sizes to its content
    // must carry a cap, or it grows to the table's widest row.
    const main = container.querySelector("[data-json-render] > div")
    const inner = main?.firstElementChild
    const tabs = container.querySelector('[data-slot="tabs"]')
    const grid = container.querySelector(".grid-cols-2")
    expect(tabs?.parentElement).toBe(inner)
    expect(grid?.parentElement).toBe(inner)
    for (const node of [main, inner, tabs, grid]) {
      expect(node?.classList.contains("max-w-full")).toBe(true)
    }
    expect(inner?.classList.contains("gap-1")).toBe(true)
    expect(
      container
        .querySelector('[data-slot="card"]')
        ?.classList.contains("max-w-[min(28rem,100%)]")
    ).toBe(true)
  })
})

describe("json-render fallback", () => {
  it("shows the fence as code when the spec cannot render", () => {
    render(
      <JsonRenderBlock
        source={line({
          op: "test",
          path: "/root",
          value: "something else",
        })}
        fallback={<pre>the code block</pre>}
      />
    )
    expect(screen.getByText("the code block")).toBeInTheDocument()
  })
})

describe("json-render's other spec shapes", () => {
  it("draws a nested tree written as one JSON document", () => {
    const nested = {
      type: "Card",
      props: { title: "Release" },
      children: [
        { type: "Text", props: { text: "Shipped on Friday" } },
        {
          type: "Table",
          props: { columns: ["Name", "Status"], rows: [["api", "done"]] },
        },
      ],
    }
    render(
      <JsonRenderBlock
        source={JSON.stringify(nested, null, 2)}
        fallback={<pre>the code block</pre>}
      />
    )
    expect(screen.queryByText("the code block")).not.toBeInTheDocument()
    expect(screen.getByText("Release")).toBeInTheDocument()
    expect(screen.getByText("Shipped on Friday")).toBeInTheDocument()
    expect(screen.getByText("done")).toBeInTheDocument()
  })

  it("draws a whole flat spec written as one JSON document", () => {
    const flat = {
      root: "main",
      elements: {
        main: { type: "Card", props: { title: "Flat" }, children: ["t"] },
        t: { type: "Text", props: { text: { $state: "/greeting" } } },
      },
      state: { greeting: "hello" },
    }
    render(
      <JsonRenderBlock
        source={JSON.stringify(flat, null, 2)}
        fallback={<pre>the code block</pre>}
      />
    )
    expect(screen.queryByText("the code block")).not.toBeInTheDocument()
    expect(screen.getByText("Flat")).toBeInTheDocument()
    expect(screen.getByText("hello")).toBeInTheDocument()
  })
})

describe("other JSON in a spec fence", () => {
  it.each([
    ["a JSON Schema", { type: "object", properties: {} }],
    [
      "a flat spec whose root is no component",
      {
        root: "main",
        elements: { main: { type: "Nope", props: {} } },
      },
    ],
    ["a document cut off mid-stream", '{"type":"Card","props":{"title":"Re'],
    ["an array", [{ type: "Card" }]],
  ])("leaves %s as code", (_, document) => {
    render(
      <JsonRenderBlock
        source={
          typeof document === "string"
            ? document
            : JSON.stringify(document, null, 2)
        }
        fallback={<pre>the code block</pre>}
      />
    )
    expect(screen.getByText("the code block")).toBeInTheDocument()
  })
})
