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

## Use it · 使用

It needs Codeg 0.61.0 or later. Install it, then choose "Winter Fairytale"
under "From extensions" in Settings → Appearance; the terminal colors are
chosen there too.

需要 Codeg 0.61.0 或更高版本。安装后，在「设置 → 外观」的「来自扩展」里选「冰雪奇境」，终端配色也在这一页选。

Another theme, or the extension switched off, puts everything back. Your own
background image takes the place of the scene. With "reduce motion" on in the
system, the snow stands still and the snowman is there from the start.

换主题或停用扩展就全部还原。开着自己的背景图时不显示雪景，组件外观仍在。系统开了「减弱动态效果」时雪是静止的，雪人一开始就堆好了。

## Change it · 修改

This part is about Codeg's repository, where the theme is made
(`extensions/theme-winter`). To see a change, load that folder in Harness →
Extensions → Install → Load a local folder. A folder loaded this way is gone
when Codeg restarts.

主题在 Codeg 仓库的 `extensions/theme-winter` 里制作。要看改动的效果，在「驾驭工程 → 扩展 → 安装扩展 → 加载本地文件夹（开发）」里选这个目录；这样加载的文件夹在 Codeg 重启后要重新加载。

`codeg-extension.json` and `drawings/` are generated. Edit
`../scripts/theme-winter.mjs` (the new conversation page:
`theme-winter-welcome.mjs`), then run `node extensions/scripts/theme-winter.mjs`
from the repository root. A test fails while the files are not what the script
makes (`--check`).

How a decor is written, seen and checked: `docs/theme-decor.md`; a small one to
start from: `../theme-sample`.
