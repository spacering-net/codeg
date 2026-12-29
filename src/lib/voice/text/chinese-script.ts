// Writes Chinese in the characters the user reads: recognizers mix simplified
// and traditional ones. Characters only, never the words (文件 stays 文件).

import { HAN_RE, KANA_RE } from "./letters"

export type Convert = (text: string) => string
type ChineseScript = "simplified" | "traditional"

// Characters traditional text also uses as they are ("皇后", "公里", "不准",
// "范" the surname), though simplified text writes other ones with them too.
const SHARED = new Set(
  "后里干于台范征斗丑准采占凶云余郁朴划几岳杰伙熏仆佣霉辟岩游咸"
)
// The reverse: simplified text has them in "乾隆", "慰藉", "瞭望"…
const TRADITIONAL_IN_SIMPLIFIED = new Set("乾藉徵瞭覆夥拚")

const CLAUSE_RE = /([，。！？；：、,!?;:\n]+)/

// 著 for the particle 着 is how Taiwan writes it; the dictionary leaves it
// because simplified text has 著 too, in the words below.
const PARTICLE_ZHE_RE =
  /(?<![合巨昭名显原专论编译土卓遗拙])著(?!作(?!业)|[名称者述]|录(?![音像屏制])|书立说)/g

function targetScript(
  settingLanguage: string | null,
  uiLocale: string
): ChineseScript | null {
  for (const tag of [settingLanguage ?? "", uiLocale]) {
    if (/^(?:zh|yue)[-_](?:.*[-_])?(?:hant|tw|hk|mo)(?:[-_]|$)/i.test(tag)) {
      return "traditional"
    }
    if (/^zh[-_]/i.test(tag)) return "simplified"
  }
  // A bare `zh` is Mandarin to the recognizers, which mostly write it
  // simplified. `yue` says nothing about the characters.
  return settingLanguage === "zh" ? "simplified" : null
}

async function loadSimplified(): Promise<Convert> {
  const { Converter } = await import("opencc-js/t2cn")
  const convert = Converter({ from: "t", to: "cn" })
  return (text) =>
    convert(text)
      .replace(PARTICLE_ZHE_RE, "着")
      // The dictionary's own simplified 嗰 is in hardly any font.
      .replace(/𠮶/gu, "嗰")
}

async function loadTraditional(): Promise<Convert> {
  const [{ Converter }, simplify] = await Promise.all([
    import("opencc-js/cn2t"),
    loaded("simplified"),
  ])
  const convert = Converter({ from: "cn", to: "tw" })
  const isTraditional = (char: string): boolean =>
    !TRADITIONAL_IN_SIMPLIFIED.has(char) && simplify(char) !== char
  const convertClause = (clause: string): string => {
    const chars = Array.from(clause)
    if (!chars.some(isTraditional)) return convert(clause)
    // The dictionary takes its input for simplified and would turn the 里 of
    // "萬里" into 裡. Here only what is certainly simplified changes.
    return chars
      .map((char) => (SHARED.has(char) ? char : convert(char)))
      .join("")
  }
  return (text) => text.split(CLAUSE_RE).map(convertClause).join("")
}

const converters = new Map<ChineseScript, Promise<Convert>>()

function loaded(script: ChineseScript): Promise<Convert> {
  let converter = converters.get(script)
  if (!converter) {
    converter = script === "simplified" ? loadSimplified() : loadTraditional()
    converters.set(script, converter)
    // A chunk that did not load may the next time.
    converter.catch(() => converters.delete(script))
  }
  return converter
}

/** How to write the Chinese of `text`; `null`: leave it as it is. Chinese in
 *  a text heard as another language counts too, except in Japanese and
 *  Korean, whose Han characters are their own. */
export async function chineseConverterFor(
  text: string,
  options: {
    language: string | null
    settingLanguage: string | null
    uiLocale: string
  }
): Promise<Convert | null> {
  if (!HAN_RE.test(text) || KANA_RE.test(text)) return null
  if (options.language === "ja" || options.language === "ko") return null
  const script = targetScript(options.settingLanguage, options.uiLocale)
  return script ? loaded(script) : null
}
