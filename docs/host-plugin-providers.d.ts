export type AcpProviderDistributionKind = "npx" | "uvx" | "binary"

interface AcpProviderLaunchOptions {
  args?: string[]
  /**
   * Environment overrides restricted to the safe `CODEG_PLUGIN_` prefix.
   * Dangerous linker, runtime, proxy, and API BaseURL variables are rejected.
   */
  env?: Record<string, string>
}

export interface AcpProviderNpxSpec extends AcpProviderLaunchOptions {
  /** Exact pinned npm package version (e.g. `@scope/adapter@1.2.3`); floating ranges are rejected. */
  package: string
  cmd?: string
  node_required?: string
}

export interface AcpProviderUvxSpec extends AcpProviderLaunchOptions {
  /** Exact pinned Python package requirement (e.g. `example-acp==1.2.3`); floating ranges are rejected. */
  package: string
  cmd?: string
  uv_required?: string
  python?: string
}

export type AcpProviderPlatform =
  | "darwin-aarch64"
  | "darwin-x86_64"
  | "linux-aarch64"
  | "linux-x86_64"
  | "windows-aarch64"
  | "windows-x86_64"

export type AcpProviderBinaryPlatformSpec = AcpProviderLaunchOptions & {
  cmd: string
  /** Mandatory 64-character hexadecimal SHA-256 digest verified on download. */
  sha256: string
} & ({ archive: string; url?: never } | { url: string; archive?: never })

export interface AcpProviderSpec {
  npx?: AcpProviderNpxSpec
  uvx?: AcpProviderUvxSpec
  binary?: Partial<Record<AcpProviderPlatform, AcpProviderBinaryPlatformSpec>>
}

interface AcpProviderLabel {
  id: string
  name: string
  nameTranslations?: Record<string, string>
}

export type AcpProvider = AcpProviderLabel &
  (
    | { description?: never; descriptionTranslations?: never }
    | { description: string; descriptionTranslations?: Record<string, string> }
  ) &
  (
    | {
        distributionKind: "npx"
        spec: AcpProviderSpec & { npx: AcpProviderNpxSpec }
      }
    | {
        distributionKind: "uvx"
        spec: AcpProviderSpec & { uvx: AcpProviderUvxSpec }
      }
    | {
        distributionKind: "binary"
        spec: AcpProviderSpec & {
          binary: NonNullable<AcpProviderSpec["binary"]>
        }
      }
  )
