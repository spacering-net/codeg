"use client"

import { useEffect } from "react"
import { useRouter } from "next/navigation"
import { AppBootLoading } from "@/components/layout/app-boot-loading"
import { welcomeAddress } from "@/components/onboarding/onboarding-steps"
import { getOnboardingState } from "@/lib/api/onboarding"
import { homeRoute, isMobileUiPath, replaceInto } from "@/lib/mobile-ui"
import { isDesktop } from "@/lib/platform"
import {
  codegAuthHeaders,
  probeProxyAuthentication,
  unauthorizedSource,
} from "@/lib/transport/web-auth"

// A full page load, not `router.replace`. By the time this page knows the
// token is missing or rejected, the root layout's components (the presence
// heartbeat, for one) have already called the server from here, been refused,
// and marked the shared web transport unauthorized. A client-side move keeps
// that state, so the session-expired dialog would come up over the login form,
// and its "Go to login" does nothing on /login. `redirectToCodegLogin` loads
// the page in full for the same reason.
function goToLogin() {
  window.location.replace("/login")
}

export default function Page() {
  const router = useRouter()
  useEffect(() => {
    // Into the UI this visit gets, the address's query kept: a sign-in that
    // came back lands here with `?srn=<result>` for the app to show. A first
    // run goes to onboarding instead, never on the phone UI (it has none);
    // when that state can't be read, the app opens as usual.
    const enter = () => {
      const home = homeRoute()
      const goHome = () =>
        replaceInto(home + window.location.search, router.replace)
      if (isMobileUiPath(home)) {
        goHome()
        return
      }
      void getOnboardingState().then(
        (state) =>
          state.done
            ? goHome()
            : router.replace(welcomeAddress(window.location.search)),
        () => goHome()
      )
    }
    if (isDesktop()) {
      enter()
      return
    }
    // Web mode: validate token before entering app
    const token = localStorage.getItem("codeg_token")
    if (!token) {
      // A proxy in front of Codeg may have signed the user in already
      // (CODEG_AUTH=proxy-jwt); an unreachable server leaves that to the
      // in-app connection dialog, as with a token.
      void probeProxyAuthentication().then((result) => {
        if (result === "unauthorized") goToLogin()
        else enter()
      })
      return
    }
    // Verify token is still valid
    fetch("/api/health", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...codegAuthHeaders(token),
      },
      body: "{}",
    })
      .then((res) => {
        if (res.ok) {
          enter()
          return
        }
        if (
          res.status === 401 &&
          unauthorizedSource(res.headers.get("www-authenticate")) === "codeg"
        ) {
          // Token genuinely rejected → clear it and re-authenticate.
          localStorage.removeItem("codeg_token")
          goToLogin()
          return
        }
        // Server reachable but unhealthy (5xx / proxy error), or a proxy in
        // front of Codeg refused (its own session expired). Keep the token
        // and enter the app; the in-app connection dialog handles recovery
        // instead of bouncing a valid session to /login.
        enter()
      })
      .catch(() => {
        // Server unreachable (restart, network blip, sleep/wake). The token is
        // almost certainly still valid — don't discard it. Enter the workspace
        // and let WebConnectionGuard surface the offline state and recover.
        enter()
      })
  }, [router])
  // Shown until the next page is there: the move to it can take a while
  // (its code loads first, through a relay too), and an empty page in the
  // meantime looks like nothing is happening.
  return <AppBootLoading />
}
