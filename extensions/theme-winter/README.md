# Winter Fairytale · 冰雪奇境 (`codeg.theme-winter`)

An ice-palace theme for light and dark mode: falling snow and aurora behind
the islands, frost growing in their corners, snow lying on the islands' upper
edge, the selected tab and the message input, glossy ice on buttons, menus,
switches and dialogs, and matching terminal colors. All drawings are original
and made by a script.

The page of a new conversation is a valley with an ice palace and a cabin, in
morning mist or under northern lights. Snow piles up on the ground, the
message input and the letters of the title for about a minute, and a snowman
is rolled together, dressed and handed a lantern. It blinks, breathes and
looks at the pointer. The first message shakes the snow off.

一套冰雪宫殿主题，明暗两种模式都有：岛屿身后飘雪、极光和冰晶，岛屿角上结霜，岛屿上沿、选中的标签和输入框上积雪，按钮、菜单、对话框、开关、选项卡都是冰面质感，附带配套的终端配色。图案全部由脚本生成，都是原创。

新会话页是一处山谷，有冰宫和亮着灯的小木屋，浅色是晨雾，深色有极光。雪落在地面、输入框沿和标题的笔画上，一分钟左右慢慢积厚；雪人先滚雪球，再戴上围巾和帽子、提起灯笼，会眨眼、呼气，也会看向指针。发出第一条消息时，积雪抖落。

## Try it · 试用

It needs a Codeg that knows `themes[].decor` (built from this repository; the
published 0.60.0 refuses the manifest).

需要认识 `themes[].decor` 的 Codeg（用本仓库的代码构建；已发布的 0.60.0 会拒绝这份清单）。

1. Extensions are on by default (Settings → General → Experimental).
   扩展默认是开着的（设置 → 常规 → 实验性 → 扩展）。
2. Harness → Extensions → Install → Load a local folder, pick this one, then
   Continue → Trust and load.
   驾驭工程 → 扩展 → 安装扩展 → 加载本地文件夹（开发），选这个目录，再点「继续」→「信任并加载」。
   A folder loaded this way is gone when Codeg restarts; load it again, or keep
   it with `codeg-cli extension install <this folder>`.
   这样加载的文件夹在 Codeg 重启后要重新加载；想一直留着，用
   `codeg-cli extension install <这个目录>` 安装。
3. Settings → Appearance: choose "Winter Fairytale" under "From extensions";
   the terminal colors are chosen there too.
   设置 → 外观：在「来自扩展」里选「冰雪奇境」，终端配色也在这一页选。

Another theme, or the extension switched off, puts everything back. Your own
background image takes the place of the scene. With "reduce motion" on in the
system, the snow stands still and the snowman is there from the start.

换主题或停用扩展就全部还原。开着自己的背景图时不显示雪景，组件外观仍在。系统开了「减弱动态效果」时雪是静止的，雪人一开始就堆好了。

## Change it · 修改

`codeg-extension.json` and `drawings/` are generated. Edit
`../scripts/theme-winter.mjs` (the new conversation page:
`theme-winter-welcome.mjs`), then run `node extensions/scripts/theme-winter.mjs`
from the repository root. A test fails while the files are not what the script
makes (`--check`).

How a decor is written, seen and checked: `docs/theme-decor.md`; a small one to
start from: `../theme-sample`.
