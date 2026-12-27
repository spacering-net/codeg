"use client"

/**
 * The cards for the two requests no older card covers: an elicitation form
 * (`form`, with the field types of `FormField`) and a page the agent asks the
 * user to open (`url`). Both answer through the same responder as every other
 * card and both can be declined; neither goes on its own click — it goes when
 * the request is resolved or withdrawn.
 */

import { useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { ClipboardList, ExternalLink, Link2 } from "lucide-react"

import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import { MessageResponse } from "@/components/ai-elements/message"
import {
  BlockingCardCollapseButton,
  useBlockingCardCollapse,
} from "@/components/chat/blocking-card-collapse"
import {
  useRequestAnswer,
  type RequestResponder,
} from "@/components/chat/permission-dialog"
import type { FormField } from "@/lib/agent-contract"
import { openInSystemBrowser } from "@/lib/link-open"
import {
  acceptAnswer,
  declineAnswer,
  formAnswer,
  formDraftOf,
  type FormDraft,
  type FormDraftValue,
  type FormFieldError,
  type FormRequest,
  type UrlRequest,
} from "@/lib/permission-request"
import { cn } from "@/lib/utils"

interface RequestFormCardProps {
  request: FormRequest | UrlRequest
  onRespond: RequestResponder
}

export function RequestFormCard({ request, onRespond }: RequestFormCardProps) {
  return request.type === "form" ? (
    <FormCard request={request} onRespond={onRespond} />
  ) : (
    <UrlCard request={request} onRespond={onRespond} />
  )
}

const CARD_CLASS =
  "mb-2 w-full rounded-xl border border-primary/30 bg-card p-3 shadow-sm"

/** Only a web page is opened from a card; anything else is shown, not run. */
function isWebUrl(url: string): boolean {
  return /^https?:\/\//i.test(url.trim())
}

function UrlCard({
  request,
  onRespond,
}: {
  request: UrlRequest
  onRespond: RequestResponder
}) {
  const t = useTranslations("AgentRequests")
  const answer = useRequestAnswer(request.request_id, onRespond)
  const collapse = useBlockingCardCollapse(request.request_id, {
    locked: answer.sending,
  })
  const [opened, setOpened] = useState(false)
  const web = isWebUrl(request.url)
  const title = request.server
    ? t("url.titleServer", { server: request.server })
    : t("url.title")

  return (
    <div
      role="group"
      aria-label={title}
      data-decor-part="notice"
      className={CARD_CLASS}
    >
      <div className="flex items-center gap-2">
        <Link2 className="size-4 shrink-0 text-primary" />
        <p className="min-w-0 flex-1 truncate text-sm font-medium">{title}</p>
        <BlockingCardCollapseButton collapse={collapse} />
      </div>
      <div
        id={collapse.bodyId}
        hidden={collapse.collapsed}
        className="mt-2 space-y-2"
      >
        {request.message.trim() && (
          <div className="text-sm text-foreground/90">
            <MessageResponse>{request.message}</MessageResponse>
          </div>
        )}
        <p
          className="break-all rounded-md border border-border/60 bg-muted/20 p-2 font-mono text-xs text-foreground/90"
          dir="ltr"
        >
          {request.url}
        </p>
        {!web && (
          <p className="text-xs text-muted-foreground">{t("url.unsafe")}</p>
        )}
        <div className="flex flex-wrap items-center gap-2">
          {web && (
            <Button
              size="sm"
              variant={opened ? "outline" : "default"}
              disabled={answer.sending}
              onClick={() => {
                setOpened(true)
                void openInSystemBrowser(request.url)
              }}
            >
              <ExternalLink className="mr-1.5 size-3.5" />
              {t("url.open")}
            </Button>
          )}
          <Button
            size="sm"
            variant={opened ? "default" : "outline"}
            disabled={answer.sending}
            onClick={() => answer.send(acceptAnswer())}
          >
            {t("url.done")}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={answer.sending}
            onClick={() => answer.send(declineAnswer())}
          >
            {t("url.cancel")}
          </Button>
        </div>
        {answer.state === "failed" && (
          <p role="alert" className="text-xs text-destructive">
            {t("submitFailed")}
          </p>
        )}
      </div>
    </div>
  )
}

/** The values an error message names, from the field it is about. */
function errorValues(field: FormField): Record<string, number> {
  switch (field.type) {
    case "text":
      return { min: field.min_length ?? 0, max: field.max_length ?? 0 }
    case "number":
      return { min: field.minimum ?? 0, max: field.maximum ?? 0 }
    case "choices":
      return { min: field.min_items ?? 0, max: field.max_items ?? 0 }
    default:
      return {}
  }
}

/** The HTML input type a text field's `format` asks for. */
function textInputType(format: string | undefined): string {
  switch (format) {
    case "email":
      return "email"
    case "uri":
      return "url"
    case "date":
      return "date"
    case "date-time":
      return "datetime-local"
    default:
      return "text"
  }
}

function FormCard({
  request,
  onRespond,
}: {
  request: FormRequest
  onRespond: RequestResponder
}) {
  const t = useTranslations("AgentRequests")
  const answer = useRequestAnswer(request.request_id, onRespond)
  const collapse = useBlockingCardCollapse(request.request_id, {
    locked: answer.sending,
  })
  const initial = useMemo(() => formDraftOf(request.fields), [request.fields])
  const [draft, setDraft] = useState<{ id: string; values: FormDraft }>({
    id: request.request_id,
    values: initial,
  })
  const [errors, setErrors] = useState<Record<string, FormFieldError>>({})
  // A different form rendered into this card starts from its own defaults.
  if (draft.id !== request.request_id) {
    setDraft({ id: request.request_id, values: initial })
    setErrors({})
  }
  const values = draft.id === request.request_id ? draft.values : initial
  const locked = answer.sending
  const title = request.server
    ? t("form.titleServer", { server: request.server })
    : t("form.title")

  const set = (key: string, value: FormDraftValue) => {
    setDraft((prev) => ({ ...prev, values: { ...prev.values, [key]: value } }))
    setErrors((prev) => {
      if (!(key in prev)) return prev
      const next = { ...prev }
      delete next[key]
      return next
    })
  }

  const submit = () => {
    const result = formAnswer(request.fields, values)
    if (result.errors) {
      setErrors(result.errors)
      return
    }
    answer.send(result.answer)
  }

  const errorText = (field: FormField, error: FormFieldError) =>
    t(`form.errors.${error}`, errorValues(field))

  const renderField = (field: FormField) => {
    const id = `${request.request_id}-${field.key}`
    const value = values[field.key]
    switch (field.type) {
      case "text":
        return (
          <Input
            id={id}
            type={textInputType(field.format)}
            value={typeof value === "string" ? value : ""}
            minLength={field.min_length}
            maxLength={field.max_length}
            disabled={locked}
            onChange={(e) => set(field.key, e.target.value)}
          />
        )
      case "number":
        return (
          <Input
            id={id}
            type="number"
            inputMode={field.integer ? "numeric" : "decimal"}
            step={field.integer ? 1 : "any"}
            min={field.minimum}
            max={field.maximum}
            value={typeof value === "string" ? value : ""}
            disabled={locked}
            onChange={(e) => set(field.key, e.target.value)}
          />
        )
      case "boolean":
        return (
          <Checkbox
            id={id}
            checked={value === true}
            disabled={locked}
            onCheckedChange={(checked) => set(field.key, checked === true)}
          />
        )
      case "choice":
        return (
          <RadioGroup
            value={typeof value === "string" ? value : ""}
            onValueChange={(next) => set(field.key, next)}
            disabled={locked}
            className="gap-1.5"
          >
            {field.choices.map((choice) => (
              <Label
                key={choice.value}
                className="flex items-center gap-2 text-sm font-normal"
              >
                <RadioGroupItem value={choice.value} />
                {choice.title ?? choice.value}
              </Label>
            ))}
          </RadioGroup>
        )
      case "choices": {
        const chosen = Array.isArray(value) ? value : []
        return (
          <div className="space-y-1.5">
            {field.choices.map((choice) => (
              <Label
                key={choice.value}
                className="flex items-center gap-2 text-sm font-normal"
              >
                <Checkbox
                  checked={chosen.includes(choice.value)}
                  disabled={locked}
                  onCheckedChange={(checked) =>
                    set(
                      field.key,
                      checked === true
                        ? [...chosen, choice.value]
                        : chosen.filter((v) => v !== choice.value)
                    )
                  }
                />
                {choice.title ?? choice.value}
              </Label>
            ))}
          </div>
        )
      }
    }
  }

  return (
    <div
      role="group"
      aria-label={title}
      data-decor-part="notice"
      className={cn(CARD_CLASS, "flex max-h-[88svh] flex-col")}
    >
      <div className="flex shrink-0 items-center gap-2">
        <ClipboardList className="size-4 shrink-0 text-primary" />
        <p className="min-w-0 flex-1 truncate text-sm font-medium">{title}</p>
        <BlockingCardCollapseButton collapse={collapse} />
      </div>
      <div
        id={collapse.bodyId}
        hidden={collapse.collapsed}
        className="mt-2 flex min-h-0 flex-col gap-3"
      >
        <div className="min-h-0 space-y-3 overflow-y-auto pr-1">
          {request.message.trim() && (
            <div className="text-sm text-foreground/90">
              <MessageResponse>{request.message}</MessageResponse>
            </div>
          )}
          {request.fields.map((field) => {
            const id = `${request.request_id}-${field.key}`
            const error = errors[field.key]
            const inline = field.type === "boolean"
            return (
              <div
                key={field.key}
                className={cn(
                  inline ? "flex items-start gap-2" : "space-y-1.5"
                )}
              >
                {inline && renderField(field)}
                <div className="min-w-0 space-y-0.5">
                  <Label htmlFor={id} className="text-sm font-medium">
                    {field.title ?? field.key}
                    {field.required && (
                      <span className="text-destructive" aria-hidden>
                        {" *"}
                      </span>
                    )}
                  </Label>
                  {field.description && (
                    <p className="text-xs text-muted-foreground">
                      {field.description}
                    </p>
                  )}
                </div>
                {!inline && renderField(field)}
                {error && (
                  <p role="alert" className="text-xs text-destructive">
                    {errorText(field, error)}
                  </p>
                )}
              </div>
            )
          })}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <Button
            variant="ghost"
            size="sm"
            disabled={locked}
            onClick={() => answer.send(declineAnswer())}
          >
            {t("decline")}
          </Button>
          <div className="ml-auto flex items-center gap-2">
            {answer.state === "failed" && (
              <span role="alert" className="text-xs text-destructive">
                {t("submitFailed")}
              </span>
            )}
            <Button size="sm" disabled={locked} onClick={submit}>
              {t("form.submit")}
            </Button>
          </div>
        </div>
      </div>
    </div>
  )
}
