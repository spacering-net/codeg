import { Suspense } from "react"
import { SettingsShell } from "@/components/settings/settings-shell"
import { RemoteConnectionGate } from "@/contexts/remote-connection-context"
import { UpdateProvider } from "@/components/providers/update-provider"
import { ExtensionsSync } from "@/stores/extensions-store"

export default function SettingsLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <Suspense>
      <RemoteConnectionGate>
        <UpdateProvider>
          {/* Inside the remote-connection gate: reads this window's backend.
              The appearance settings list the extensions' themes and
              terminal colors from the store; does nothing while
              "Experimental: Extensions" is off. */}
          <ExtensionsSync />
          <SettingsShell>{children}</SettingsShell>
        </UpdateProvider>
      </RemoteConnectionGate>
    </Suspense>
  )
}
