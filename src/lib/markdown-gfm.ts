import remarkGfm, { type Options } from "remark-gfm"

/**
 * GFM with `~~text~~` struck out but not `~text~`: in prose a single `~` is a
 * range, and two of them in a paragraph ("180~500 days with 50~100") struck out
 * the text between. `@streamdown/cjk` parses `~` too and needs the same setting
 * (ai-elements/streamdown-plugins).
 */
export const markdownGfm: [typeof remarkGfm, Options] = [
  remarkGfm,
  { singleTilde: false },
]
