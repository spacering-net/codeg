"use client"

/**
 * A json-render panel (`ui: "declarative"`, plan §8.3): what
 * `<ExtensionPanelHost>` draws for a declarative panel, in an aux tab or a
 * full page. The host keys it by activation, so a new activation starts a
 * new panel.
 *
 * The body (`./renderer.tsx`) is loaded the first time a panel shows:
 * json-render, zod and the components stay out of the main bundle. Around
 * it, an error boundary keeps a panel that throws — or a chunk that fails to
 * load — inside the panel, with a way to try again; a new spec or state from
 * the process gets another try by itself.
 *
 * What the panel holds comes from the extension and is treated as data:
 * json-render draws it as React elements (text as text), and the body
 * checks every spec, state and write first (`./panel-store`).
 */

import { Component, lazy, Suspense, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import type { ExtensionPanelRenderProps } from "@/components/extensions/panel-props"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

const loadRenderer = () =>
  import("@/components/extensions/declarative-panel/renderer")

const DeclarativePanelRenderer = lazy(loadRenderer)

export type ExtensionPanelProps = ExtensionPanelRenderProps

export function ExtensionPanel({
  view,
  extension,
  placement,
  context,
  className,
}: ExtensionPanelProps) {
  // A lazy component keeps a failed load for good: "try again" after one
  // takes a fresh one (the bundler fetches a chunk that failed anew).
  const [Body, setBody] = useState(() => DeclarativePanelRenderer)
  return (
    <div
      data-ext-panel="declarative"
      data-panel-key={view.key}
      className={cn("h-full min-h-0 min-w-0 overflow-auto p-3", className)}
    >
      <PanelBoundary
        resetKey={view}
        fallback={(retry, error) => (
          <PanelCrashed
            loadFailed={isChunkLoadError(error)}
            onRetry={() => {
              setBody(() => lazy(loadRenderer))
              retry()
            }}
          />
        )}
      >
        <Suspense fallback={<PanelLoading />}>
          <Body
            view={view}
            extension={extension}
            placement={placement}
            context={context}
          />
        </Suspense>
      </PanelBoundary>
    </div>
  )
}

function PanelLoading() {
  const t = useTranslations("extensions.U5")
  return (
    <p role="status" className="py-6 text-center text-xs text-muted-foreground">
      {t("loading")}
    </p>
  )
}

/** The panel's code could not be fetched (a chunk), as webpack, Turbopack
 *  and the browsers word it. After an update of a served Codeg the old
 *  chunk is gone for good: only reloading the window gets the new one. */
function isChunkLoadError(error: unknown): boolean {
  if (!(error instanceof Error)) return false
  return (
    error.name === "ChunkLoadError" ||
    /chunk|dynamically imported module|module script/i.test(error.message)
  )
}

function PanelCrashed({
  loadFailed,
  onRetry,
}: {
  loadFailed: boolean
  onRetry: () => void
}) {
  const t = useTranslations("extensions.U5")
  return (
    <div
      role="alert"
      data-ext-panel-problem={loadFailed ? "loadFailed" : "crashed"}
      className="flex flex-col items-start gap-2 rounded-md bg-destructive/15 px-3 py-2 text-xs"
    >
      <p className="font-medium text-destructive">{t("problem.title")}</p>
      <p className="text-muted-foreground">
        {loadFailed ? t("problem.loadFailed") : t("problem.crashed")}
      </p>
      <div className="flex flex-wrap gap-2">
        <Button variant="outline" size="sm" onClick={onRetry}>
          {t("problem.retry")}
        </Button>
        {loadFailed ? (
          <Button
            variant="outline"
            size="sm"
            onClick={() => window.location.reload()}
          >
            {t("problem.reload")}
          </Button>
        ) : null}
      </div>
    </div>
  )
}

interface PanelBoundaryProps {
  /** A new value (the store's next `PanelView`) clears a failure. */
  resetKey: unknown
  fallback: (retry: () => void, error: unknown) => ReactNode
  children: ReactNode
}

interface PanelBoundaryState {
  failed: boolean
  error: unknown
  resetKey: unknown
}

/** As the chat's `CardBoundary` (`ai-elements/json-render-pre.tsx`): a
 *  render error stays in the panel instead of taking the page down. */
class PanelBoundary extends Component<PanelBoundaryProps, PanelBoundaryState> {
  state: PanelBoundaryState = {
    failed: false,
    error: null,
    resetKey: this.props.resetKey,
  }

  static getDerivedStateFromError(error: unknown): Partial<PanelBoundaryState> {
    return { failed: true, error }
  }

  static getDerivedStateFromProps(
    props: PanelBoundaryProps,
    state: PanelBoundaryState
  ): Partial<PanelBoundaryState> | null {
    return props.resetKey === state.resetKey
      ? null
      : { failed: false, error: null, resetKey: props.resetKey }
  }

  componentDidCatch(error: unknown) {
    console.error("[Extensions] panel render failed:", error)
  }

  retry = () => {
    this.setState({ failed: false, error: null })
  }

  render() {
    return this.state.failed
      ? this.props.fallback(this.retry, this.state.error)
      : this.props.children
  }
}
