/**
 * Running an extension command from a mount point (command palette, status
 * bar item, keybinding): `extensions_command_invoke`, with a failure shown as
 * a toast. The extension's own error (`CallOutcome.error`) and a call that
 * never reached it (a rejection) read the same to the user.
 */

import { toast } from "sonner"

import { toErrorMessage } from "@/lib/app-error"
import { invokeCommand } from "@/lib/extensions/api"
import {
  ExtensionCallError,
  extErrorOf,
  unwrapCallOutcome,
} from "@/lib/extensions/errors"
import type { InstanceId } from "@/lib/extensions/types.gen"

/** One command to run. */
export interface ExtensionCommandCall {
  instance: InstanceId
  /** The command's id within the extension. */
  command: string
  args?: unknown
}

/** The text to show for a failed command. */
export function extensionCommandErrorMessage(error: unknown): string {
  if (error instanceof ExtensionCallError) return error.error.message
  return extErrorOf(error)?.message ?? toErrorMessage(error)
}

/**
 * Run `call`; on failure show a toast titled `failureTitle` with the reason.
 * Resolves whether the command ran; never rejects.
 */
export async function runExtensionCommand(
  call: ExtensionCommandCall,
  failureTitle: string
): Promise<boolean> {
  try {
    unwrapCallOutcome(await invokeCommand(call))
    return true
  } catch (error) {
    console.error("[Extensions] command failed:", error)
    toast.error(failureTitle, {
      description: extensionCommandErrorMessage(error),
    })
    return false
  }
}
