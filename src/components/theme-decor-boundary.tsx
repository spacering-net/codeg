"use client"

import { Component, type ReactNode } from "react"
import { useThemeDecorFailed } from "@/hooks/use-appearance"

interface BoundaryProps {
  /** The appearance's; another one for another decor. */
  failed: (error: unknown) => void
  children: ReactNode
}

interface BoundaryState {
  broken: boolean
  failed: BoundaryProps["failed"]
}

class Boundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { broken: false, failed: this.props.failed }

  static getDerivedStateFromError(): Partial<BoundaryState> {
    return { broken: true }
  }

  static getDerivedStateFromProps(
    { failed }: BoundaryProps,
    state: BoundaryState
  ): BoundaryState | null {
    return failed === state.failed ? null : { broken: false, failed }
  }

  componentDidCatch(error: unknown) {
    this.props.failed(error)
  }

  render() {
    return this.state.broken ? null : this.props.children
  }
}

/**
 * Around what a theme's decor puts on a page. Whatever fails in there takes
 * the decor off, all of it, and leaves the theme's colors and the page. The
 * next decor (another theme, the extension loaded again) gets its own chance.
 */
export function ThemeDecorBoundary({ children }: { children: ReactNode }) {
  return <Boundary failed={useThemeDecorFailed()}>{children}</Boundary>
}
