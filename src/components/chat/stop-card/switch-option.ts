import type { AgentInstanceId, SwitchOption } from "@/lib/agent-contract"
import { getSwitchOptions } from "@/lib/api/conversation-source"

/** How the conversation would go on with `to`, which may have been added a
 *  moment ago. Where nothing says it, the switch itself tells what is
 *  wrong. */
export async function switchOptionOf(
  conversationId: number,
  to: AgentInstanceId
): Promise<SwitchOption> {
  const options = await getSwitchOptions(conversationId).catch(() => [])
  const option = options.find(({ instance }) => instance === to)
  return option?.carried ? option : { instance: to, same_model: true }
}
