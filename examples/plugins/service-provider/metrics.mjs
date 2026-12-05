// API v2 handlers also receive the unified frozen 4th argument `ctx` when needed (P0-3).
export function handle(method, input, settings) {
  if (method !== "summarize") {
    throw new Error(`Unknown method: ${method}`)
  }

  const { fileCount } = input
  return { fileCount, score: fileCount * settings.weight }
}
