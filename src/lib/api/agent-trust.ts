// Calls for `commands::agent_trust` (task B9b): the workspace trust an
// agent's CLI has saved, in the CLI's own files. New calls go here, not in
// `@/lib/api`; contract types come from `@/lib/agent-contract`.
import type { AgentInstanceId, TrustRecord } from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"

/** Clearing a Codex entry starts its app-server first when none runs. */
const REVOKE_TIMEOUT_MS = 120_000

/**
 * The entries `instance`'s CLI has saved, with their values as stored; none
 * for an agent without native trust.
 */
export async function listTrustRecords(
  instance: AgentInstanceId
): Promise<TrustRecord[]> {
  return getTransport().call<TrustRecord[]>("agent_trust_list", { instance })
}

/** Clear one entry of {@link listTrustRecords}. */
export async function revokeTrustRecord(
  instance: AgentInstanceId,
  record: TrustRecord
): Promise<void> {
  await getTransport().call<void>(
    "agent_trust_revoke",
    { instance, record },
    { timeoutMs: REVOKE_TIMEOUT_MS }
  )
}
