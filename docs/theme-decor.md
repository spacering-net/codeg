# Decorating a theme: `decor`

A theme of an extension (`contributes.themes[]` in `codeg-extension.json`)
sets colors. Its `decor` adds the rest: drawings, a scene behind the
workspace, a look for each kind of component and, still experimental, the page
of a new conversation.

It holds no CSS and no SVG files, only numbers, colors and path data. Codeg
writes the CSS with its own selectors, so a pack keeps working when Codeg's
markup changes, and cannot load anything, cover anything or take a click.

- [A sample](#a-sample)
- [What a decor holds](#what-a-decor-holds)
- [Parts](#parts)
- [Drawings](#drawings)
- [Limits](#limits)
- [Left out, or refused](#left-out-or-refused)
- [See it, and see what is wrong](#see-it-and-see-what-is-wrong)
- [What the user can turn off](#what-the-user-can-turn-off)
- [Versions](#versions)
- [In this repository](#in-this-repository)

## A sample

[`extensions/theme-sample`](../extensions/theme-sample) is a whole theme in
some 60 lines: fireflies over a dusky sky, a glow around menus and the main
button. Copy the folder, change the `id`, and load it as below.
[`extensions/theme-winter`](../extensions/theme-winter) uses everything there
is.

## What a decor holds

```jsonc
"decor": {
  "art": { "firefly": "drawings/firefly.json" }, // name → file in the package
  "light": { "scene": {}, "welcome": {}, "parts": {} },
  "dark": { "scene": {}, "welcome": {}, "parts": {} }
}
```

Every field may be left out. A mode without a decor shows the theme's colors.

| Field | What it is |
|---|---|
| `scene.layers` | up to 10 layers behind the islands, bottom to top: `paint`, `opacity`, `motion` (`sway` or `glow`) and its `period` in seconds |
| `scene.particles` | up to 4 groups of what falls: `art`, `color`, `count`, `size`, `speed`, `sway`, `spin`, `opacity` |
| `scene.islandOpacity` | how much of the island color covers the scene, 0.6 to 1 |
| `parts.<part>` | the look of a kind of component, see [Parts](#parts) |
| `welcome` | **experimental**: the page of a new conversation, with `sky`, `backdrop`, `pile`, `particles` and a `figure` put together part by part |

`paint` is a list, the first on top, of:

| `type` | Fields |
|---|---|
| `linear` | `angle`, `stops` |
| `radial` | `at`, `size` (percent of the box), `stops` |
| `art` | `art` (a name in `decor.art`), `at` (percent), `size` (pixels), `color`, `repeat`, `flip` |

A color is `#rgb`, `#rrggbb`, `#rrggbbaa`, or a complete `rgb()`, `hsl()` or
`oklch()` with spaces and an optional `/ alpha`: `rgb(96 165 226 / 40%)`. Names
such as `red`, and the older `rgb(1, 2, 3)`, are not.

The schema has every field with its range and a line on what it does:
`ThemeDecor` in
[`manifest.schema.json`](../src-tauri/crates/codeg-extension/schema/manifest.schema.json).

## Parts

Each part takes `paint` and `shadow`, and again in `hover` and `active`.
`paint` lies over the part's own color and under its content; the focus ring
always stays above `shadow`.

| Part | What it is | `active` is |
|---|---|---|
| `island`, `tab` | the large plates of the workspace, the open tab on them | – |
| `composer` | the message input | it has the focus |
| `notice` | cards over the message input: questions, permissions, hints | – |
| `message` | a message of the user's | – |
| `buttonPrimary`, `button` | the main button; outlined and secondary ones | pressed, or its menu is open |
| `field` | inputs, text areas, selects | it has the focus |
| `menu`, `menuItem` | everything that opens: menus, lists, popovers, bubbles; their rows | the row under the keyboard or pointer, or the chosen one |
| `dialog` | dialogs and side drawers | – |
| `toggle` | switches, checkboxes, radio buttons | on |
| `tabs` | segmented tabs | the chosen one |
| `row` | the chosen row of the sidebar | – |
| `card` | blocks of the settings and cards | – |
| `toast`, `tooltip` | notifications, tooltips | – |
| `scrollbar`, `progress` | scrollbar thumbs; what fills sliders and progress bars | – |

`island` and `composer` also take `edge`, an outline that may be a gradient,
and `cap`, a drawing along the top border such as snow.

The page of an extension gets them too, except `island`, `tab`, `composer`,
`message` and `row`, which are only in Codeg's own windows. They show on the
components of the SDK's UI kit (from SDK 1.7) and on what the page marks with
`data-decor-part`: `button`, `field`, `menu`, `menuItem`, `card` or `notice`.
The scene shows through a page that leaves its background to the kit.

Text keeps the theme's color tokens. Check its contrast against the paint, not
the token below it: 4.5:1 for text, 3:1 for the focus ring (`ring`).

## Drawings

A drawing is a JSON file in the package: a `box` and 1 to 48 `shapes`, each
with SVG path data in `d` and optionally `fill`, `stroke`, `strokeWidth` and
`opacity`. A shape without a color takes the `color` it is used with, so one
drawing serves both modes. `fill` may also be a gradient in the drawing's own
units.

```json
{ "box": [16, 16], "shapes": [{ "d": "M8 1L15 15H1Z" }] }
```

The path in `art` is relative to the package root, stays inside the package and
ends in `.json`. Its schema is `theme-drawing.schema.json`, for a `$schema`
line in the file. To bring in an SVG, copy the `d` of its paths; transforms,
filters and text have no counterpart.

## Limits

| What | At most |
|---|---|
| the decor with all its drawings, as compact JSON | 384 KiB |
| drawings; shapes in one; characters of a path | 128; 48; 8192 |
| paints, stops, shadows in one place | 8, 8, 5 |
| particles in a scene, all groups together | 160 |

Particles and moving layers cost work on every frame. The user's machine is
the budget: some 100 particles and two or three moving layers are plenty.

## Left out, or refused

| In the package | What happens |
|---|---|
| a field or a part this Codeg does not know | left out, with a warning; the rest of the theme shows |
| a color token (`light`, `dark`) that is no color | that token is missing, with a warning |
| a known field with a wrong value, a missing required field, a name that is not in `art`, a limit exceeded | an error: the package cannot be installed, linked or packed |
| a drawing's file that is missing, unreadable, or not a drawing | an error, as above |
| a decor that fails all the same once it is shown | the decor is taken off, the theme's colors stay, the rest of Codeg is not affected |

So a pack that uses something new still shows the rest of its look in an older
Codeg, back to the version its `codeg` range names.

## See it, and see what is wrong

```bash
codeg-cli extension validate <folder>   # offline: every error and warning, with its place
codeg-cli extension dev <folder>        # link it, reload on every save, follow its log
```

Or in the app: Harness → Extensions → Install → Load a local folder. Then
choose the theme under Settings → Appearance → From extensions. A saved change
to the manifest or a drawing reloads the theme in place; one that cannot be
loaded takes the theme off until it is mended, and the log says why.

| Where | What is there |
|---|---|
| `extension validate` | errors and warnings, each with a JSON pointer, a drawing's with its file |
| the extension's log (its page under Harness → Extensions, or `codeg-cli extension logs <id>`) | what was left out when it was loaded |
| the console of the window's developer tools, `[Theme]` | why a decor was not applied, or was taken off |

Look at both modes, a new conversation and an open one, a menu, a dialog and
the settings; at a narrow window; and with motion off.

## What the user can turn off

Settings → Appearance has two switches for a theme with a decor. **Theme
scene** takes away the scene and the new conversation page and leaves the looks
of components. **Theme motion** leaves a still picture; so does "reduce motion"
in the system. A background image of the user's own takes the scene's place.
None of this is for the theme to know or to override. A theme has to be
readable without its scene.

## Versions

| Codeg | |
|---|---|
| the first release after 0.60.0 | `decor` with everything on this page |

0.60.0 and older refuse a manifest with `decor`: name the first release that
has it in `codeg`.

- A field, part or value that is added later gets a line in the table above.
  An older Codeg leaves an unknown field out, but refuses an unknown value of a
  field it knows (a new `motion`, say): for that, raise `codeg`.
- What is stable is not removed or given another meaning within host API
  version 1. When something is better said another way, the old field is marked
  deprecated here and in the schema, `extension validate` warns about it, and
  it works for at least three more minor releases.
- `welcome` is experimental: its fields may change in any release, with a line
  in the table and no such period. When a change makes one wrong for the new
  Codeg, the pack needs an update.

## In this repository

A change to what a decor may hold touches, in this order:

1. `src-tauri/crates/codeg-extension/src/manifest/theme_decor.rs` (the rules)
   and `theme_decor.schema.json` next to it;
2. `src/lib/theme-decor/types.ts` and `sanitize.ts` (the same rules, for the
   cache and other backends), then `compile.ts`, `particles.ts` or
   `welcome.ts`;
3. cases for both in `schema/theme-decor-vectors.json`;
4. `cargo run -p codeg-extension --example export_schema` in `src-tauri`, then
   `node scripts/ext/gen-extension-types.mjs`;
5. this page.

A component that changes its DOM has to keep the marks of `PARTS` in
`compile.ts`; `parts.test.tsx` and the tests of the larger components fail when
one is lost. The UI kit of the SDK is made from the same components, so a mark
that changes has to reach it as well. The winter pack is generated: see its README.
