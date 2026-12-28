// Calls for `commands::onboarding` (task B13). New calls go here, not in
// `@/lib/api`; contract types come from `@/lib/agent-contract`.
import type { AgentInstanceId, OnboardingState } from "@/lib/agent-contract"
import { getCurrentEffectiveAppLocale } from "@/lib/i18n"
import { openAppPath } from "@/lib/relay/open-app-path"
import {
  getActiveRemoteConnectionId,
  getShellTransport,
  getTransport,
  isDesktop,
} from "@/lib/transport"
import type { AgentType } from "@/lib/types"

/**
 * Where onboarding stands. A new install starts at `welcome`; an install from
 * before onboarding reads as done and never shows it.
 */
export async function getOnboardingState(): Promise<OnboardingState> {
  return getTransport().call<OnboardingState>("onboarding_state")
}

/** Save the section to resume at. Leaves `done` as it is. */
export async function setOnboardingStep(
  step: OnboardingState["step"]
): Promise<OnboardingState> {
  return getTransport().call<OnboardingState>("onboarding_set_step", { step })
}

/** Finish onboarding (also "Start without an agent"). */
export async function finishOnboarding(): Promise<OnboardingState> {
  return getTransport().call<OnboardingState>("onboarding_finish")
}

/**
 * Whether the new-conversation area may show the agent guide: no agent is
 * ready. Never a reason to reopen onboarding.
 */
export async function shouldOfferAgentGuide(): Promise<boolean> {
  return getTransport().call<boolean>("onboarding_should_offer_guide")
}

/** The agents an upgraded install was already using; none on a new install. */
export async function getUpgradedAgents(): Promise<AgentType[]> {
  return getTransport().call<AgentType[]>("onboarding_upgraded_agents")
}

/**
 * Open the welcome page beside the workspace, at a section or at one agent's
 * row: in a window of its own on the desktop, in a tab on the web.
 */
export async function openWelcomePage(
  target: { section: OnboardingState["step"] } | { agent: AgentInstanceId }
): Promise<void> {
  if (isDesktop()) {
    return getShellTransport().call<void>("open_welcome_window", {
      ...target,
      locale: getCurrentEffectiveAppLocale(),
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  openAppPath(`/welcome?${new URLSearchParams(target)}`, "welcome")
}
