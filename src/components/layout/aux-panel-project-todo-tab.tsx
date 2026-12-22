"use client"

import { useEffect, useState } from "react"
import {
  ListTodo,
  Lock,
  Plus,
  SquareArrowOutUpRight,
  Trash2,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { getTransport } from "@/lib/transport"
import { openTaskFromMessage } from "@/lib/task-from-message"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"

import { AuxPanelSearchToolbar } from "./aux-panel-search-toolbar"
import { GIT_TOOLBAR_ICON_BUTTON_CLASS } from "./git-toolbar-controls"

type TodoItem = {
  id: number
  text: string
  done: boolean
  sortOrder: number
  planId: string | null
  blockedBy: number[]
  blocked: boolean
}

type ListPage = { entries: TodoItem[] }

function todo<T>(folderId: number, request: Record<string, unknown>) {
  return getTransport().call<T>("project_todo", { folderId, request })
}

export function ProjectTodoTab({ projectKey }: { projectKey: string }) {
  return <ProjectTodoPanel key={projectKey} folderId={Number(projectKey)} />
}

function ProjectTodoPanel({ folderId }: { folderId: number }) {
  const t = useTranslations("ProjectTodo")
  const [items, setItems] = useState<TodoItem[]>([])
  const [query, setQuery] = useState("")
  const [draft, setDraft] = useState("")
  const [error, setError] = useState(false)
  const keyword = query.trim().toLowerCase()

  async function mutate(request: Record<string, unknown>) {
    setError(false)
    try {
      await todo<Record<string, unknown>>(folderId, request)
      await reload()
    } catch {
      setError(true)
    }
  }

  async function reload() {
    const page = await todo<ListPage>(folderId, { action: "list" })
    setItems(page.entries)
  }

  useEffect(() => {
    let cancelled = false
    void reload().catch(() => {
      if (!cancelled) setError(true)
    })
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [folderId])

  function addItem() {
    const text = draft.trim()
    if (!text) return
    setDraft("")
    void mutate({ action: "add", text })
  }

  const visible = items.filter(
    (item) => !keyword || item.text.toLowerCase().includes(keyword)
  )
  const open = visible.filter((item) => !item.done)
  const done = visible.filter((item) => item.done)

  return (
    <div className="flex h-full w-full min-h-0 min-w-0 flex-col text-sm">
      <AuxPanelSearchToolbar
        query={query}
        onQueryChange={setQuery}
        placeholder={t("search")}
      >
        <div className="flex shrink-0 items-center gap-1">
          <Input
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => event.key === "Enter" && addItem()}
            placeholder={t("addPlaceholder")}
            className="h-7 w-36 text-xs"
            aria-label={t("addPlaceholder")}
          />
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className={GIT_TOOLBAR_ICON_BUTTON_CLASS}
            title={t("add")}
            aria-label={t("add")}
            disabled={!draft.trim()}
            onClick={addItem}
          >
            <Plus className="size-3.5" aria-hidden />
          </Button>
        </div>
      </AuxPanelSearchToolbar>
      <div className="min-h-0 flex-1 overflow-auto px-2 py-1">
        {visible.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center gap-2 text-center text-sm text-muted-foreground">
            <ListTodo className="size-5" />
            {keyword ? t("noResults") : t("empty")}
          </div>
        ) : (
          <>
            <ul className="divide-y divide-border/50">
              {[...open, ...done].map((item) => (
                <li
                  key={item.id}
                  className="flex min-w-0 items-center gap-1 rounded-md py-1.5 pe-1 hover:bg-accent/40"
                >
                  <input
                    type="checkbox"
                    checked={item.done}
                    aria-label={item.text}
                    className="size-3.5 shrink-0 accent-primary"
                    onChange={() =>
                      void mutate({
                        action: "update",
                        id: item.id,
                        done: !item.done,
                      })
                    }
                  />
                  <span
                    className={
                      "min-w-0 flex-1 truncate text-[0.8125rem]" +
                      (item.done ? " text-muted-foreground line-through" : "")
                    }
                    title={item.text}
                  >
                    {item.text}
                  </span>
                  {item.blocked && !item.done && (
                    <span
                      className="shrink-0 text-muted-foreground"
                      title={t("blockedHint", {
                        ids: item.blockedBy.join(", "),
                      })}
                    >
                      <Lock className="size-3" aria-hidden />
                    </span>
                  )}
                  <Button
                    variant="ghost"
                    size="icon"
                    className={GIT_TOOLBAR_ICON_BUTTON_CLASS}
                    title={t("createTask")}
                    aria-label={t("createTask") + " · " + item.text}
                    onClick={() =>
                      openTaskFromMessage({ text: item.text, folderId })
                    }
                  >
                    <SquareArrowOutUpRight className="size-3" aria-hidden />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon"
                    className={GIT_TOOLBAR_ICON_BUTTON_CLASS}
                    title={t("delete")}
                    aria-label={t("delete") + " · " + item.text}
                    onClick={() =>
                      void mutate({ action: "delete", id: item.id })
                    }
                  >
                    <Trash2 className="size-3" aria-hidden />
                  </Button>
                </li>
              ))}
            </ul>
            {done.length > 0 && (
              <p className="px-2 pb-2 pt-1 text-xs text-muted-foreground">
                {t("doneCount", { count: done.length })}
              </p>
            )}
          </>
        )}
      </div>
      {error && (
        <p role="alert" className="px-3 pb-2 text-xs text-destructive">
          {t("storageError")}
        </p>
      )}
    </div>
  )
}
