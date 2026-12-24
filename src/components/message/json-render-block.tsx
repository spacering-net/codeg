"use client"

/**
 * A ```spec fence from an assistant reply, rendered as json-render UI.
 *
 * Loaded on demand (see `ai-elements/json-render-pre.tsx`): json-render, zod
 * and the 36 components weigh about 200 KB gzipped, and most replies
 * never contain a spec.
 *
 * The compiler, the provider and the renderer are json-render's own, wired
 * the way its chat examples wire them. Every catalog component with a
 * counterpart in `components/ui` is drawn with Codeg's
 * (`./json-render-codeg-components.tsx`, json-render's props, bindings and
 * events kept); the rest — layout, text, images, alerts — stays
 * json-render's shadcn one. A few more are Codeg's own here. `Link`:
 * json-render's is a bare `<a href>`, and Codeg's main window has no
 * navigation guard, so a click on it would navigate the whole app away.
 * Codeg's own Markdown link opens it the way every other link in the chat
 * opens. `Card`, for one without a shadow. `Table`, for one that scrolls
 * sideways under the chat's own overlay scrollbar instead of the platform's.
 * And `Stack` and `Grid`, for ones never wider than what holds them. The one
 * thing Codeg adds is charts, which json-render leaves to each app
 * (`./json-render-charts.tsx`).
 */

import {
  lazy,
  Suspense,
  useContext,
  useMemo,
  type MouseEvent,
  type ReactNode,
} from "react"
import {
  defineRegistry,
  JSONUIProvider,
  Renderer,
  type BaseComponentProps,
} from "@json-render/react"
import { shadcnComponents, type ShadcnProps } from "@json-render/shadcn"
import type { Spec } from "@json-render/core"
import { StreamdownContext } from "streamdown"

import { MarkdownLink } from "@/components/ai-elements/markdown-link"
import { codegJsonRenderComponents } from "@/components/message/json-render-codeg-components"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Skeleton } from "@/components/ui/skeleton"
import { jsonRenderCatalog } from "@/lib/json-render/catalog"
import { chartBox } from "@/lib/json-render/chart-data"
import type { ChartType } from "@/lib/json-render/charts"
import {
  compileSpec,
  compileWholeSpec,
  hasChildCycle,
  isSpecStream,
} from "@/lib/json-render/spec"
import { cn } from "@/lib/utils"

/**
 * json-render's Link semantics on Codeg's link: `press` fires first, and an
 * `on.press` binding that asks to prevent the default keeps the link from
 * opening. Without an `href` there is nothing to open, so it is a button that
 * only fires `press` — still reachable from the keyboard.
 */
function Link({ props, on }: BaseComponentProps<ShadcnProps<"Link">>) {
  if (!props.href) {
    return (
      <button
        type="button"
        className="wrap-anywhere appearance-none text-left text-sm font-medium text-primary underline"
        onClick={() => on("press").emit()}
      >
        {props.label}
      </button>
    )
  }
  const handleClickCapture = (event: MouseEvent<HTMLSpanElement>) => {
    // React bubbles events from portals through the component tree, so the
    // link's own context menu (copy, open in…) passes through here too; only
    // a click on the link itself is a press.
    if (!event.currentTarget.contains(event.target as Node)) return
    const press = on("press")
    if (press.shouldPreventDefault) {
      event.preventDefault()
      event.stopPropagation()
    }
    press.emit()
  }
  return (
    <span className="text-sm" onClickCapture={handleClickCapture}>
      <MarkdownLink href={props.href}>{props.label}</MarkdownLink>
    </span>
  )
}

const ShadcnStack = shadcnComponents.Stack
const ShadcnGrid = shadcnComponents.Grid
const ShadcnCard = shadcnComponents.Card

/** json-render's stack, never wider than what holds it. A stack lines its
 *  children up at the start, sizing each to what it holds — and never below
 *  its narrowest: a container in it with a table inside (cells never wrap)
 *  would grow to the table's widest row, past the message, which cuts it
 *  off. The table would have nothing to scroll, and whatever shares the
 *  container (a chart, an alert) would be stretched and cut off with it.
 *  `Grid`, `Tabs` and a `Card` with a `maxWidth` are held the same way. */
function Stack({ props, ...rest }: BaseComponentProps<ShadcnProps<"Stack">>) {
  return (
    <ShadcnStack
      {...rest}
      props={{ ...props, className: cn("max-w-full", props.className) }}
    />
  )
}

/** json-render's grid, never wider than what holds it (see `Stack`). */
function Grid({ props, ...rest }: BaseComponentProps<ShadcnProps<"Grid">>) {
  return (
    <ShadcnGrid
      {...rest}
      props={{ ...props, className: cn("max-w-full", props.className) }}
    />
  )
}

/** json-render's `maxWidth` steps (its `max-w-xs`, `-sm` and `-md`), each no
 *  wider than what holds the card: a phone is narrower than the largest. */
const CARD_MAX_WIDTH: Record<string, string> = {
  sm: "max-w-[min(20rem,100%)]",
  md: "max-w-[min(24rem,100%)]",
  lg: "max-w-[min(28rem,100%)]",
}

/** json-render's card without its shadow, whatever classes the spec gives
 *  it: a card in a reply is part of the message, not a layer above it. And
 *  never wider than what holds it (see `Stack`). */
function Card({ props, ...rest }: BaseComponentProps<ShadcnProps<"Card">>) {
  return (
    <ShadcnCard
      {...rest}
      props={{
        ...props,
        className: cn(
          CARD_MAX_WIDTH[props.maxWidth ?? ""],
          props.className,
          "shadow-none"
        ),
      }}
    />
  )
}

/** json-render's table — the same markup, classes and slots — scrolled
 *  sideways in Codeg's ScrollArea: a table wider than its message takes the
 *  thin overlay bar the conversation scrolls with, not the platform's thick
 *  one under its last row. Its box is its container's width (`w-full`, as
 *  the library's own table container): a `Stack` lines its children up at
 *  the start, sizing each to what it holds, and a table whose cells never
 *  wrap would otherwise grow past the card to its widest row rather than
 *  scroll. */
function Table({ props }: BaseComponentProps<ShadcnProps<"Table">>) {
  const columns = props.columns ?? []
  const rows = (props.rows ?? []).map((row) => row.map(String))
  return (
    <div
      data-json-render-table
      className="w-full min-w-0 overflow-hidden rounded-md border border-border"
    >
      <ScrollArea x="scroll" y="hidden">
        <table data-slot="table" className="w-full caption-bottom text-sm">
          {props.caption ? (
            <caption
              data-slot="table-caption"
              className="mt-4 text-sm text-muted-foreground"
            >
              {props.caption}
            </caption>
          ) : null}
          <thead data-slot="table-header" className="[&_tr]:border-b">
            <tr
              data-slot="table-row"
              className="border-b transition-colors hover:bg-muted/50"
            >
              {columns.map((col) => (
                <th
                  key={col}
                  data-slot="table-head"
                  className="h-10 px-2 text-left align-middle font-medium whitespace-nowrap text-foreground"
                >
                  {col}
                </th>
              ))}
            </tr>
          </thead>
          <tbody data-slot="table-body" className="[&_tr:last-child]:border-0">
            {rows.map((row, i) => (
              <tr
                key={i}
                data-slot="table-row"
                className="border-b transition-colors hover:bg-muted/50"
              >
                {row.map((cell, j) => (
                  <td
                    key={j}
                    data-slot="table-cell"
                    className="p-2 align-middle whitespace-nowrap"
                  >
                    {cell}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </ScrollArea>
    </div>
  )
}

/** Recharts and the charts that use it, loaded the first time a card has a
 *  chart: they weigh nearly as much as the rest of this chunk. */
const JsonRenderChart = lazy(() => import("./json-render-charts"))

function chart(type: ChartType) {
  return function Chart({
    props,
    loading,
  }: BaseComponentProps<Record<string, unknown>>) {
    return (
      <Suspense fallback={<Skeleton {...chartBox(type, props)} />}>
        <JsonRenderChart
          type={type}
          props={props}
          streaming={loading === true}
        />
      </Suspense>
    )
  }
}

/** Every component a card can hold, as a session's card draws it; an
 *  assistant's card (`personal-agent/pa-json-render-block.tsx`) swaps its
 *  Button and Link. */
export const jsonRenderComponents = {
  ...shadcnComponents,
  ...codegJsonRenderComponents,
  Card,
  Grid,
  Link,
  Stack,
  Table,
  AreaChart: chart("AreaChart"),
  BarChart: chart("BarChart"),
  LineChart: chart("LineChart"),
  PieChart: chart("PieChart"),
  RadarChart: chart("RadarChart"),
  RadialChart: chart("RadialChart"),
  ScatterChart: chart("ScatterChart"),
}

const { registry } = defineRegistry(jsonRenderCatalog, {
  components: jsonRenderComponents,
})

/** The fence's spec — a patch stream, or one whole spec as a JSON
 *  document — or `null` when it is not one json-render can render (then it
 *  stays code). */
export function renderableSpec(source: string): Spec | null {
  let compiled: Spec | null
  if (isSpecStream(source)) {
    try {
      compiled = compileSpec(source)
    } catch {
      // A `test` patch that fails throws; the fence stays code.
      return null
    }
  } else {
    compiled = compileWholeSpec(source)
    // Other JSON in a spec fence — a JSON Schema's `{"type": "object"}` —
    // stays code: a whole document is a card only when its root is a
    // component a card can hold.
    const rootType = compiled?.elements[compiled.root]?.type
    if (
      !rootType ||
      !Object.prototype.hasOwnProperty.call(jsonRenderComponents, rootType)
    ) {
      return null
    }
  }
  return compiled && !hasChildCycle(compiled) ? compiled : null
}

export default function JsonRenderBlock({
  source,
  fallback,
}: {
  source: string
  /** The fence as an ordinary code block: shown for anything that is not a
   *  spec json-render can render. */
  fallback: ReactNode
}) {
  // Streamdown's own streaming flag for this message: while the reply is
  // still arriving, json-render keeps quiet about children that have not
  // arrived yet.
  const { mode } = useContext(StreamdownContext)
  const spec = useMemo(() => renderableSpec(source), [source])

  if (!spec) return <>{fallback}</>
  return (
    <div className="my-3 w-full min-w-0" data-json-render="">
      <JSONUIProvider registry={registry} initialState={spec.state ?? {}}>
        <Renderer
          spec={spec}
          registry={registry}
          loading={mode === "streaming"}
        />
      </JSONUIProvider>
    </div>
  )
}
