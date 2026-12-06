export function handle(method, input, _settings, ctx) {
  if (method !== "record-review" || !ctx?.timeline) {
    throw new Error("Record a review in a saved conversation")
  }

  ctx.timeline.append({
    id: "review-result",
    kind: "review-result",
    version: 1,
    data: { summary: input?.summary, status: input?.status },
  })
  return { saved: true }
}
