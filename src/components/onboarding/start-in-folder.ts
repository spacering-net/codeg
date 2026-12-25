import {
  openFolder,
  openFolderInWorkspace,
  updateFolderDefaultAgent,
} from "@/lib/api"
import { isWelcomeWindow } from "@/lib/browser/window-label"
import { saveLastActiveContext } from "@/lib/last-active-context-storage"
import type { AgentType } from "@/lib/types"

/**
 * Done's Start with a folder (DESIGN §8A): opens `path` as a workspace folder
 * and leaves the hint the workspace's first load follows to open a new
 * conversation there (`recoverActiveContext`), the same one an unsent draft
 * leaves behind. A folder with its own default agent keeps it; one without
 * gets `agent`, so the conversation starts with the agent the page named.
 * In the desktop's welcome window the workspace is already up beside it and is
 * told to open the folder instead, once that agent is set.
 * Throws when the folder can't be opened; the agent is best effort.
 */
export async function startInFolder(
  path: string,
  agent: AgentType | null
): Promise<void> {
  const folder = await openFolder(path)
  if (agent && !folder.default_agent_type) {
    try {
      await updateFolderDefaultAgent(folder.id, agent)
    } catch (err) {
      console.warn("[Onboarding] folder default agent not set:", err)
    }
  }
  if (isWelcomeWindow()) {
    await openFolderInWorkspace(path)
    return
  }
  saveLastActiveContext({ folderId: folder.id, isChat: false })
}
