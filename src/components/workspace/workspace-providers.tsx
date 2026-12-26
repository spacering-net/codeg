"use client"

import { Suspense, useEffect, useMemo } from "react"
import { BrowserEvalConfirm } from "@/components/browser/browser-eval-confirm"
import { BrowserEventsBridge } from "@/components/browser/browser-events-bridge"
import { BrowserScreenshotMarkupHost } from "@/components/browser/browser-screenshot-markup"
import { BrowserServiceBridge } from "@/components/browser/browser-service-bridge"
import { BrowserTabsPersistence } from "@/components/browser/browser-tabs-persistence"
import { BrowserTabsSuspender } from "@/components/browser/browser-tabs-suspender"
import { WorkspaceDocumentTitle } from "@/components/layout/workspace-document-title"
import {
  AppWorkspaceProvider,
  ConversationStatusEventBridge,
} from "@/contexts/app-workspace-context"
import { AssistantsSync } from "@/stores/assistants-store"
import { ExtensionsSync } from "@/stores/extensions-store"
import { ConversationTagsSync } from "@/stores/conversation-tags-store"
import { ConversationTagsManagerHost } from "@/components/conversations/conversation-tags-manager"
import { TaskProvider } from "@/contexts/task-context"
import { AlertProvider } from "@/contexts/alert-context"
import {
  AcpConnectionsProvider,
  useAcpActions,
} from "@/contexts/acp-connections-context"
import { StopNotices } from "@/components/chat/stop-card"
import { DelegationProvider } from "@/contexts/delegation-context"
import { ConversationRuntimeProvider } from "@/contexts/conversation-runtime-context"
import { TabProvider, useTabStore } from "@/contexts/tab-context"
import { SidebarProvider } from "@/contexts/sidebar-context"
import { SearchDialogProvider } from "@/contexts/search-dialog-context"
import { AutomationsViewProvider } from "@/contexts/automations-view-context"
import { HarnessViewHost } from "@/components/harness/harness-view-host"
import { HarnessUpdatesSync } from "@/lib/harness/use-harness-updates"
import { TasksViewProvider } from "@/contexts/tasks-view-context"
import { GuideDraftRescue } from "@/components/tasks/task-guide-draft-rescue"
import { PersonalAgentProvider } from "@/contexts/personal-agent-context"
import { PersonalAgentViewScope } from "@/components/personal-agent/view-scope"
import { TaskFromMessageHost } from "@/components/tasks/task-from-message-host"
import { WorkbenchRouteProvider } from "@/contexts/workbench-route-context"
import { AuxPanelProvider } from "@/contexts/aux-panel-context"
import { TerminalProvider } from "@/contexts/terminal-context"
import { GitCredentialProvider } from "@/contexts/git-credential-context"
import { WorkspaceProvider } from "@/contexts/workspace-context"
import { RemoteConnectionGate } from "@/contexts/remote-connection-context"
import { UpdateProvider } from "@/components/providers/update-provider"
import { ExternalConflictDialog } from "@/components/files/external-conflict-dialog"
import {
  DeepLinkBootstrap,
  PetFocusBridge,
} from "@/components/workspace/deep-link-bootstrap"
import { HarnessLinkBootstrap } from "@/components/workspace/harness-link-bootstrap"
import { ExtensionUiEvents } from "@/components/extensions/ui-events"
import { CommandPaletteHost } from "@/components/extensions/command-palette"
import { WorkspaceOpenFolderListener } from "@/components/workspace/workspace-open-folder-listener"
import { NewConversationBridge } from "@/components/workspace/new-conversation-bridge"
import { WorkbenchRouteConversationSync } from "@/components/workspace/workbench-route-conversation-sync"
import { PersonalAgentOpenBridge } from "@/components/personal-agent/open-bridge"
import { WorkspaceRestoreNotices } from "@/components/workspace/workspace-restore-notices"
import { HeavyPluginsWarmup } from "@/components/ai-elements/heavy-plugins-warmup"

/*
 * Every provider and always-mounted host a workspace page needs, moved here
 * verbatim from app/workspace/layout.tsx so that more than one shell (the
 * desktop workspace, the phone UI at /mobile) can sit inside the same tree.
 * The transcript, the composer, the assistants page and the task pages all
 * read from contexts spread across this whole tree, so it is shared whole
 * rather than trimmed per shell.
 */

function TabKeysSync() {
  const tabs = useTabStore((s) => s.tabs)
  const { registerOpenTabKeys } = useAcpActions()
  const keys = useMemo(() => new Set(tabs.map((t) => t.id)), [tabs])
  useEffect(() => {
    registerOpenTabKeys(keys)
  }, [keys, registerOpenTabKeys])
  return null
}

export type TabSync = "server" | "local"

function WorkspaceProviderTree({
  children,
  tabSync,
}: {
  children: React.ReactNode
  tabSync: TabSync
}) {
  return (
    <AppWorkspaceProvider>
      <AlertProvider>
        <GitCredentialProvider>
          <TaskProvider>
            <AcpConnectionsProvider>
              <DelegationProvider>
                <ConversationStatusEventBridge />
                <StopNotices />
                {/* Tag definitions (names, colours) for every chip in this
                    window; which tags a conversation carries rides on its
                    summary instead. */}
                <ConversationTagsSync />
                <AssistantsSync />
                {/* Extension contributions (plan §8.1); does nothing while
                    "Experimental: Extensions" is off. */}
                <ExtensionsSync />
                {/* The tag manager, opened from tag pickers, folder menus and
                    the sidebar's tag filter — all popovers or menus that
                    unmount as they close, so none can host it. */}
                <ConversationTagsManagerHost />
                <ConversationRuntimeProvider>
                  <WorkspaceProvider>
                    <TabProvider sync={tabSync}>
                      <TabKeysSync />
                      <BrowserEventsBridge />
                      {/* Beside the events bridge and not inside it: that one
                          stops where no built-in browser exists, and a local
                          server is worth hearing about in web mode too (the
                          port bridge can show it). */}
                      <BrowserServiceBridge />
                      {/* Mounted beside the bridge, not inside a tab: the tab
                          an agent asks to run code on is usually not the one
                          the person is looking at. */}
                      <BrowserEvalConfirm />
                      {/* Here and not in the browser tab it is opened from:
                          only the tab on screen is mounted, and a tab opening
                          on its own would take the marks with it. */}
                      <BrowserScreenshotMarkupHost />
                      <BrowserTabsPersistence />
                      <BrowserTabsSuspender />
                      <HeavyPluginsWarmup />
                      <WorkspaceRestoreNotices />
                      {/* Always mounted: external-change conflicts must be
                            resolvable even with the aux file tree closed. */}
                      <ExternalConflictDialog />
                      <SidebarProvider>
                        <AuxPanelProvider>
                          <TerminalProvider>
                            <SearchDialogProvider>
                              <AutomationsViewProvider>
                                <TasksViewProvider>
                                  {/* Hands back unsent guidance of a task
                                        deleted meanwhile, whichever page is
                                        open. */}
                                  <GuideDraftRescue />
                                  {/* Always mounted, like the two view
                                        providers around it: the Harness page
                                        unmounts whenever its route is left,
                                        so the section it was on, what it was
                                        asked to open and its sections' state
                                        are kept here. The host is the provider
                                        plus the backend's answer on whether
                                        the catalog is offered (the
                                        CODEG_HARNESS switch). */}
                                  <HarnessViewHost>
                                    {/* The host's update check of what it
                                          installed from Harness: the
                                          sidebar's badge count, kept current
                                          with the page closed. */}
                                    <HarnessUpdatesSync />
                                    <PersonalAgentProvider>
                                      <PersonalAgentViewScope>
                                        {/* The phone UI (local tabs) keeps no
                                            home view for the workspace. */}
                                        <WorkbenchRouteProvider
                                          keepHome={tabSync === "server"}
                                        >
                                          <WorkbenchRouteConversationSync />
                                          {/* Inside WorkbenchRouteProvider: they
                                              show the conversations for the one
                                              they open, which may be the tab
                                              already active under the view the
                                              window opened on. */}
                                          <DeepLinkBootstrap />
                                          <PetFocusBridge />
                                          {/* The task editor a message's "create
                                              task" opens over the page it is on:
                                              a transcript shows in a tab, a canvas
                                              card or a drawer on any route, and
                                              none of them keeps one of its own. */}
                                          <TaskFromMessageHost />
                                          {/* Inside WorkbenchRouteProvider: the
                                              listener calls openConversations() to
                                              surface a launcher-opened folder. */}
                                          <WorkspaceOpenFolderListener />
                                          {/* Another window's "open the
                                              assistants page's settings". */}
                                          <PersonalAgentOpenBridge />
                                          {/* Another window's "new
                                              conversation" with an agent. */}
                                          <NewConversationBridge />
                                          {/* Inside the assistants' provider:
                                              the web's title counts them. */}
                                          <WorkspaceDocumentTitle />
                                          {/* An "Open in Codeg" link for a Harness
                                              item opens it here, inside the route
                                              and the Harness view it needs: the
                                              page's own ?harness=, or the address
                                              PetFocusBridge claimed. */}
                                          <HarnessLinkBootstrap />
                                          {/* Inside WorkbenchRouteProvider and
                                              the aux panel's provider: an
                                              extension's "open panel" and a
                                              notification's "open" act through
                                              both. Both do nothing while
                                              "Experimental: Extensions" is off. */}
                                          <ExtensionUiEvents />
                                          <CommandPaletteHost />
                                          {children}
                                        </WorkbenchRouteProvider>
                                      </PersonalAgentViewScope>
                                    </PersonalAgentProvider>
                                  </HarnessViewHost>
                                </TasksViewProvider>
                              </AutomationsViewProvider>
                            </SearchDialogProvider>
                          </TerminalProvider>
                        </AuxPanelProvider>
                      </SidebarProvider>
                    </TabProvider>
                  </WorkspaceProvider>
                </ConversationRuntimeProvider>
              </DelegationProvider>
            </AcpConnectionsProvider>
          </TaskProvider>
        </GitCredentialProvider>
      </AlertProvider>
    </AppWorkspaceProvider>
  )
}

export function WorkspaceProviders({
  children,
  tabSync = "server",
}: {
  children: React.ReactNode
  /** See `TabProvider`'s `sync`: the phone UI keeps its tabs local. */
  tabSync?: TabSync
}) {
  return (
    <Suspense>
      <RemoteConnectionGate>
        <UpdateProvider>
          <WorkspaceProviderTree tabSync={tabSync}>
            {children}
          </WorkspaceProviderTree>
        </UpdateProvider>
      </RemoteConnectionGate>
    </Suspense>
  )
}
