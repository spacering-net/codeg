// The diagnostics panel (`./agent-binary-diagnostics`) is imported from its
// own file: it brings the terminal view, which the dialogs' users don't need.
export {
  AgentInstallDialog,
  type AgentInstallDialogProps,
} from "./agent-install-dialog"
export {
  ChooseBinaryDialog,
  type ChooseBinaryDialogProps,
} from "./choose-binary-dialog"
export {
  useAgentFixDialogs,
  type AgentFixDialogs,
  type AgentFixDialogsOptions,
} from "./use-agent-fix-dialogs"
