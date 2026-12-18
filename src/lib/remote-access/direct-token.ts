import type { WebServerInfo } from "@/lib/api"

/**
 * The shared access token in a direct-access status read, `null` when the
 * backend left it out: the caller signed in with its own device token, and
 * the token that adds devices is only to be seen on the computer.
 */
export function sharedTokenOf(info: WebServerInfo): string | null {
  const token = (info as Partial<WebServerInfo>).token
  return typeof token === "string" ? token : null
}
