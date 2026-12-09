/**
 * Reading a failed extension command.
 *
 * A command that never reached an extension fails with the backend's
 * `AppCommandError` (`{code, message, detail?}`); `detail` then carries the
 * extension error `ExtError` as JSON text (`contract-draft/commands.md` §1).
 * Once a request reached the extension its failure is a `CallOutcome` in a
 * successful answer instead, never a rejection.
 */

import { extractAppCommandError } from "@/lib/app-error"
import { isUnsupportedCommandError } from "@/lib/harness/errors"

import type { CallOutcome, ExtError } from "./types.gen"

/** `codeg_extension::error::ExtErrorCode`'s numbers. */
export const EXT_ERROR_CODES = {
  parseError: -32700,
  invalidRequest: -32600,
  methodNotFound: -32601,
  invalidParams: -32602,
  internalError: -32603,
  capabilityDenied: -32001,
  notFound: -32002,
  conflict: -32003,
  unavailable: -32004,
  timeout: -32005,
  rateLimited: -32006,
  invalidState: -32007,
} as const

export type ExtErrorName = keyof typeof EXT_ERROR_CODES

function asExtError(value: unknown): ExtError | null {
  if (!value || typeof value !== "object") return null
  const { code, message } = value as { code?: unknown; message?: unknown }
  if (typeof code !== "number" || typeof message !== "string") return null
  return value as ExtError
}

/**
 * The extension error inside a rejected extension command, or `null` when
 * the rejection carries none (a transport failure, an old backend).
 */
export function extErrorOf(error: unknown): ExtError | null {
  const direct = asExtError(error)
  if (direct) return direct
  const app = extractAppCommandError(error)
  if (!app?.detail) return null
  try {
    return asExtError(JSON.parse(app.detail))
  } catch {
    return null
  }
}

/** Whether `error` is the extension error named `name`. */
export function isExtError(error: unknown, name: ExtErrorName): boolean {
  return extErrorOf(error)?.code === EXT_ERROR_CODES[name]
}

function dataField(error: ExtError | null, field: string): unknown {
  const data = error?.data
  if (!data || typeof data !== "object") return undefined
  return (data as Record<string, unknown>)[field]
}

/**
 * The "Experimental: Extensions" switch is off on the backend: every
 * `extensions_*` command answers this (`configuration_missing`, `detail`
 * `{code: -32004, data: {extensionsDisabled: true}}`).
 */
export function isExtensionsDisabledError(error: unknown): boolean {
  return dataField(extErrorOf(error), "extensionsDisabled") === true
}

/**
 * The backend has no extension commands at all (an older codeg-server): the
 * three transports' "no such command" (see `isUnsupportedCommandError`).
 */
export function isExtensionsUnsupportedError(error: unknown): boolean {
  return isUnsupportedCommandError(error)
}

/**
 * `ExtError.data.reason`: why `extensions_confirm_install` refused
 * (`previewExpired`, `consentMismatch`, `recordChanged`, `selectorMoved`,
 * `busy`), or `null`.
 */
export function extErrorReason(error: unknown): string | null {
  const reason = dataField(extErrorOf(error), "reason")
  return typeof reason === "string" ? reason : null
}

/** The value of a successful `CallOutcome`; throws the extension's error. */
export function unwrapCallOutcome(outcome: CallOutcome): unknown {
  if (outcome.kind === "ok") return outcome.value
  throw new ExtensionCallError(outcome.error)
}

/** An extension answered a request with an error (`CallOutcome.error`). */
export class ExtensionCallError extends Error {
  readonly error: ExtError

  constructor(error: ExtError) {
    super(error.message)
    this.name = "ExtensionCallError"
    this.error = error
  }
}
