import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { resetClock } from "@/lib/usage-limits/format"
import {
  DelegationStatusWord,
  delegationStepStatus,
  StatusBadge,
} from "./delegation-status-badge"

const UNTIL = "2099-12-28T09:00:00Z"
const clock = () => resetClock(Date.parse(UNTIL), Date.now(), "en")

function renderBadge(props: Parameters<typeof StatusBadge>[0]) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StatusBadge {...props} />
    </NextIntlClientProvider>
  )
}

describe("StatusBadge", () => {
  it("words the status beside its icon", () => {
    renderBadge({ status: "ok" })
    const badge = screen.getByText("done")
    expect(badge.querySelector("svg")).not.toBeNull()
    expect(badge).not.toHaveAttribute("title")
  })

  it("words a failure by its code, which it keeps in its tooltip", () => {
    renderBadge({ status: "err", errorCode: "timeout" })
    expect(screen.getByText("timeout")).toHaveAttribute("title", "timeout")
  })

  it("rotates a span wrapper instead of the SVG icon for starting and running states", () => {
    for (const status of ["starting", "running"] as const) {
      const { container, unmount } = renderBadge({ status })
      const turning = container.querySelector(".animate-spin")
      expect(turning?.tagName).toBe("SPAN")
      expect(turning?.querySelector("svg")).not.toBeNull()
      expect(container.querySelector("svg.animate-spin")).toBeNull()
      unmount()
    }
  })

  it("says of one that has replied that its command still runs", () => {
    const { container } = renderBadge({ status: "replied" })
    expect(container).toHaveTextContent("replied, command still running")
    expect(container.querySelector(".animate-spin")).not.toBeNull()
  })

  it("shows when one at its usage limit goes on, and why in the tooltip", () => {
    const { container } = renderBadge({ status: "running", pausedUntil: UNTIL })
    const words = `usage limit, continues ${clock()}`
    expect(container.querySelector("[title]")).toHaveAttribute("title", words)
    expect(container.querySelector("[title] > span")?.textContent).toBe(clock())
    // It stands still.
    expect(container.querySelector(".animate-spin")).toBeNull()
  })
})

describe("DelegationStatusWord", () => {
  function renderWord(props: Parameters<typeof DelegationStatusWord>[0]) {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <p data-testid="word">
          <DelegationStatusWord {...props} />
        </p>
      </NextIntlClientProvider>
    )
  }

  it("says a finished one quietly, with how long it took", () => {
    renderWord({ status: "ok", durationMs: 94_000 })
    expect(screen.getByTestId("word")).toHaveTextContent("done · 1m 34s")
    expect(screen.getByTestId("word").querySelector("span")).toBeNull()
  })

  it("words a failure by its code, in the failure colour", () => {
    renderWord({ status: "err", errorCode: "timeout" })
    expect(screen.getByText("timeout")).toHaveClass("text-tone-danger")
  })

  it("says one waiting on the user in amber", () => {
    renderWord({ status: "waiting" })
    expect(screen.getByText("awaiting approval")).toHaveClass(
      "text-tone-warning"
    )
  })

  it("follows a running one with its clock, or with nothing", () => {
    const { unmount } = renderWord({ status: "running", clock: "1:05" })
    expect(screen.getByTestId("word")).toHaveTextContent("running 1:05")
    unmount()
    renderWord({ status: "running" })
    expect(screen.getByTestId("word")).toHaveTextContent(/^running$/)
  })

  it("keeps the clock of one that has replied: its command still runs", () => {
    renderWord({ status: "replied", clock: "1:05" })
    expect(screen.getByTestId("word")).toHaveTextContent(
      "replied, command still running 1:05"
    )
  })

  it("says until when a usage limit holds it, and no clock", () => {
    renderWord({ status: "running", clock: "1:05", pausedUntil: UNTIL })
    expect(screen.getByTestId("word").textContent).toBe(
      `usage limit, continues ${clock()}`
    )
  })
})

describe("delegationStepStatus", () => {
  it("reads a delegation's status as its ring shows a step's", () => {
    expect(delegationStepStatus("starting")).toBe("running")
    expect(delegationStepStatus("running")).toBe("running")
    expect(delegationStepStatus("replied")).toBe("running")
    expect(delegationStepStatus("waiting")).toBe("awaiting")
    expect(delegationStepStatus("ok")).toBe("succeeded")
    expect(delegationStepStatus("err")).toBe("failed")
  })
})
