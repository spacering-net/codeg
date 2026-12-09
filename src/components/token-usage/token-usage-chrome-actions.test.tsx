import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it } from "vitest"

import {
  WorkbenchRouteProvider,
  useWorkbenchRoute,
} from "@/contexts/workbench-route-context"
import en from "@/i18n/messages/en.json"
import { UsageLimitsChromeActions } from "@/components/usage-limits/usage-limits-page"
import { TokenUsageChromeActions } from "./token-usage-chrome-actions"

function Route() {
  return <span data-testid="route">{useWorkbenchRoute().routeId}</span>
}

describe("TokenUsageChromeActions", () => {
  it("opens the Subscription limits page", () => {
    render(
      <NextIntlClientProvider locale="en" messages={en}>
        <WorkbenchRouteProvider>
          <TokenUsageChromeActions buttonClassName="" iconClassName="" />
          <Route />
        </WorkbenchRouteProvider>
      </NextIntlClientProvider>
    )

    fireEvent.click(screen.getByRole("button", { name: "Subscription limits" }))
    expect(screen.getByTestId("route").textContent).toBe("usageLimits")
  })

  it("leads back from the limits page to the dashboard", () => {
    render(
      <NextIntlClientProvider locale="en" messages={en}>
        <WorkbenchRouteProvider>
          <TokenUsageChromeActions buttonClassName="" iconClassName="" />
          <UsageLimitsChromeActions buttonClassName="" iconClassName="" />
          <Route />
        </WorkbenchRouteProvider>
      </NextIntlClientProvider>
    )

    fireEvent.click(screen.getByRole("button", { name: "Subscription limits" }))
    fireEvent.click(screen.getByRole("button", { name: "Token Usage" }))
    expect(screen.getByTestId("route").textContent).toBe("tokenUsage")
  })
})
