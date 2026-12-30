// The phone UI's first moments: every provider of the workspace asks for its
// own things as it mounts, some thirty requests at once, and a browser sends
// six at a time over HTTP/1.1. What the first screen shows was among the last
// to be answered over a slow link. While the lane is open, the calls the list
// needs go ahead and the ones known to be in the background wait for them.
// A call in neither set is never held.

/** What the conversation list is made of. */
const FIRST: ReadonlySet<string> = new Set([
  "list_all_conversations",
  "list_open_folder_details",
  "list_all_folder_details",
  "list_folder_groups",
  "get_inbox_summary",
])

/** Asked by the workspace's providers as they mount, shown (if at all) on
 *  other screens or later. */
const BACKGROUND: ReadonlySet<string> = new Set([
  "acp_list_agents",
  "app_update_state",
  "app_update_status",
  "assistant_list",
  "automation_list",
  "browser_bridge_status",
  "direct_devices_list_approvals",
  "extensions_contribution_deltas",
  "extensions_contributions",
  "extensions_set_shown_locale",
  "get_conversation_branch_tag",
  "get_experimental_settings",
  "get_system_terminal_settings",
  "harness_status",
  "harness_updates",
  "personal_agent_bots",
  "personal_agent_get",
  "personal_agent_presence",
  "personal_agent_timeline",
  "relay_list_approvals",
  "work_task_list",
])

/** Asked as a conversation opens, or as the window comes back, for what is
 *  beside it: never held, but sent after what the conversation is made of. */
const BESIDE: ReadonlySet<string> = new Set([
  "check_app_update",
  "conversation_reply_stats",
  "experts_list",
  "extensions_timeline_items",
  "get_feedback_settings",
  "harness_installed",
  "science_list",
  "skills_inventory",
  "usage_limits_snapshot",
  "voice_get_settings",
  "voice_get_status",
])

/** The background waits no longer than this, whatever becomes of the list. */
const LANE_MAX_MS = 3_000

interface Lane {
  waiting: Set<string>
  over: Promise<void>
  end: () => void
}

let lane: Lane | null = null

/** Opens the lane, for the page about to mount. */
export function openStartUpLane(): void {
  if (lane) return
  let resolve = () => {}
  const over = new Promise<void>((done) => {
    resolve = done
  })
  const opened: Lane = {
    waiting: new Set(FIRST),
    over,
    end: () => {
      clearTimeout(timer)
      if (lane === opened) lane = null
      resolve()
    },
  }
  const timer = setTimeout(opened.end, LANE_MAX_MS)
  lane = opened
}

/** What `command` has to wait for, or null when it can go. */
export function startUpHold(command: string): Promise<void> | null {
  return lane && BACKGROUND.has(command) ? lane.over : null
}

/** Nothing on screen waits for it: among the calls waiting for one of the six
 *  connections, the others go first. */
export function isBackgroundCall(command: string): boolean {
  return BACKGROUND.has(command) || BESIDE.has(command)
}

/** `command` was answered (or failed): the lane is over with the last of
 *  what the list needs. */
export function startUpSettled(command: string): void {
  if (!lane?.waiting.delete(command)) return
  if (lane.waiting.size === 0) lane.end()
}

/** Test-only. */
export function closeStartUpLaneForTests(): void {
  lane?.end()
}
