import { describe, expect, it } from "vitest"

import type { VoiceTerm } from "../types"
import { spellTerms, type TermOptions } from "./terms"

const term = (word: string, ...heard: string[]): VoiceTerm => ({ word, heard })

/** Cleans twice: the second time must change nothing. */
async function spell(
  text: string,
  terms: VoiceTerm[],
  options: Partial<TermOptions> = {}
): Promise<string> {
  const all = { language: null, convert: null, ...options, terms }
  const spelled = await spellTerms(text, all)
  expect(await spellTerms(spelled, all)).toBe(spelled)
  return spelled
}

describe("spellTerms", () => {
  it("sets case and joins words", async () => {
    const terms = [term("WebSocket"), term("useEffect"), term("GitHub")]
    expect(await spell("open a web socket in use effect", terms)).toBe(
      "open a WebSocket in useEffect"
    )
    expect(await spell("(git hub), git (hub). GIT-HUB", terms)).toBe(
      "(GitHub), git (hub). GitHub"
    )
  })

  it("takes the longest term", async () => {
    // From t3code.
    const actions = [term("GitHub"), term("GitHub Actions")]
    expect(await spell("git hub actions", actions)).toBe("GitHub Actions")
    const t3 = [term("T3"), term("T3 Code")]
    expect(await spell("t 3 codex", t3)).toBe("T3 codex")
  })

  it("writes a term over what it was heard as", async () => {
    const terms = [term("AI", "ay eye"), term("Bob", "Robert"), term("Roberts")]
    expect(await spell("ay eye for Robert, Roberts", terms)).toBe(
      "AI for Bob, Roberts"
    )
  })

  it("matches either apostrophe, and only for terms that have one", async () => {
    const terms = [
      term("O'Reilly"),
      term("McDonald’s", "mac donald’s"),
      term("King’s Cross"),
      term("GitHub"),
      term("ID"),
    ]
    expect(
      await spell(
        "Read o’reilly at mac donald's near king's cross. I'd use git hub's id",
        terms
      )
    ).toBe("Read O'Reilly at McDonald’s near King’s Cross. I'd use GitHub's ID")
  })

  it("keeps the marks of a name", async () => {
    expect(await spell("use c# not vitamin c", [term("C#")])).toBe(
      "use C# not vitamin c"
    )
    expect(await spell("the net result of .net", [term(".NET")])).toBe(
      "the net result of .NET"
    )
    expect(await spell("run /Compact, a compact one", [term("/compact")])).toBe(
      "run /compact, a compact one"
    )
    expect(await spell("yahoo！是", [term("Yahoo!")])).toBe("Yahoo!是")
  })

  it("leaves addresses and file names", async () => {
    const terms = [term("GitHub"), term("Next.js"), term("WebSocket")]
    expect(
      await spell("see github.com, https://github.com/a and next.js", terms)
    ).toBe("see github.com, https://github.com/a and Next.js")
    expect(await spell("edit web-socket.ts", terms)).toBe("edit web-socket.ts")
  })

  it("leaves what an agent marked as code", async () => {
    expect(
      await spell("Rename `const json` in json. 保留`json`变量", [term("JSON")])
    ).toBe("Rename `const json` in JSON. 保留`json`变量")
  })

  describe("Chinese and Japanese", () => {
    it("finds terms inside a run of letters", async () => {
      const terms = [
        term("GitHub"),
        term("React", "瑞安特"),
        term("Bob", "罗伯"),
      ]
      expect(await spell("我用github和瑞安特写，罗伯用git hub。", terms)).toBe(
        "我用GitHub和React写，Bob用GitHub。"
      )
      expect(await spell("githubで管理する", terms)).toBe("GitHubで管理する")
    })

    it("does not find a heard form inside its own term", async () => {
      expect(await spell("打开工作树里的作树", [term("工作树", "作树")])).toBe(
        "打开工作树里的工作树"
      )
    })

    it("ignores a heard form of one character", async () => {
      expect(await spell("树林", [term("Tree", "树")])).toBe("树林")
    })

    it("matches the full Japanese form before a shorter prefix", async () => {
      expect(
        await spell("ギットでコミットしてギットハブにプッシュ", [
          term("Git", "ギット"),
          term("GitHub", "ギットハブ"),
        ])
      ).toBe("GitでコミットしてGitHubにプッシュ")
    })

    it("does not rewrite a term it just wrote", async () => {
      const terms = [term("中国", "中华人民共和国"), term("China", "中国")]
      expect(await spell("中华人民共和国和中国", terms)).toBe("中国和中国")
    })

    it("knows a term in the other script and writes it the user's way", async () => {
      const convert = (text: string) => text.replace(/树/g, "樹")
      expect(await spell("工作樹", [term("工作树")], { convert })).toBe(
        "工作树"
      )
    })
  })

  it.each([
    ["수파베이스를 연결해", "Supabase를 연결해"],
    ["수파 베이스란", "Supabase란"],
    ["깃허브에서는 깃 허브로", "GitHub에서는 GitHub로"],
    ["리액트 쿼리랑", "React Query랑"],
    ["app.닷넷은", "app.NET은"],
    ["노드엔 자바", "Node엔 Java"],
    // A word the heard form only starts or ends, or a one-letter stem before
    // a particle, stays as it is.
    ["슈퍼수파베이스", "슈퍼수파베이스"],
    ["고 고가 고마워", "Go 고가 고마워"],
    ["자 바로 시작하자", "자 바로 시작하자"],
    ["노 드가", "노 드가"],
  ])("keeps Korean particles: %s", async (text, expected) => {
    const terms = [
      term("Supabase", "수파베이스"),
      term("Git", "깃"),
      term("GitHub", "깃 허브"),
      term("React Query", "리액트쿼리"),
      term(".NET", "닷넷"),
      term("Go", "고"),
      term("Java", "자바"),
      term("Node", "노드"),
    ]
    expect(await spell(text, terms, { language: "ko" })).toBe(expected)
  })

  describe("near misses, with the real common words", () => {
    const terms = [term("Supabase"), term("Vercel"), term("Kubernetes")]

    it("corrects them in English", async () => {
      expect(
        await spell("Deploy superbase with versal to kubernetis.", terms)
      ).toBe("Deploy Supabase with Vercel to Kubernetes.")
    })

    it("corrects them among Chinese", async () => {
      expect(
        await spell("我把 kubernetis 升级了", terms, { language: "zh" })
      ).toBe("我把 Kubernetes 升级了")
    })

    it("leaves ordinary words, other languages and résumés", async () => {
      expect(await spell("The vessel arrived", terms)).toBe(
        "The vessel arrived"
      )
      expect(await spell("Das superbase Teil", terms, { language: "de" })).toBe(
        "Das superbase Teil"
      )
      expect(await spell("My Résumé.", [term("resume")])).toBe("My Résumé.")
    })

    it("still writes exact terms when the common words do not load", async () => {
      expect(
        await spell("superbase and supabase", terms, {
          language: "en",
          loadCommonWords: () => Promise.reject(new Error("offline")),
        })
      ).toBe("superbase and Supabase")
    })
  })
})
