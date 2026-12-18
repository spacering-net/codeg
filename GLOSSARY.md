# Codeg

A multi-agent coding workbench that unifies conversations, project workspaces, and background agent workflows across desktop and server runtimes.

## Language

### Conversation Search

**Project Folder**:
A user-visible workspace directory that groups related project conversations.
_Avoid_: Folder (when ambiguous with hidden chat folders), workspace root

**Chat Folder**:
An internal, per-conversation backing directory created for a standalone folderless chat conversation; hidden from project lists.
_Avoid_: Chat workspace, scratch folder

**Search Scope**:
The boundary applied to a conversation search: **All** (every sidebar-visible conversation), **Chat** (all standalone chat conversations across their **Chat Folder**s), or a single **Project Folder**.
_Avoid_: Folder filter, active folder

**Searchable Turn**:
The user- or assistant-authored text of a single conversation turn that participates in full-text search, excluding thinking traces, tool invocations, tool outputs, images, and system messages.
_Avoid_: Indexed message, document block

**Conversation Search Hit**:
A search result grouped at the conversation level, combining whether the conversation title or external identifier matched with up to three matching **Searchable Turn** excerpts.
_Avoid_: Search row, message result
