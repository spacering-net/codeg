# {{title}}

A Codeg extension (`{{id}}`).

## Develop

```sh
npm install
npm run build                     # builds the installable package into dist/
codeg-cli extension dev dist      # loads dist/ into the running Codeg and follows its log
```

`dev` links the folder as `dev:{{id}}`; while the link lasts, an installed
`{{id}}` is paused. Ctrl-C ends `dev` and removes the link. With
`--no-follow` it returns at once and the link stays: remove it with
`codeg-cli extension unlink {{id}}`.

Edit `codeg-extension.json` and `src/`, then run `npm run build` again:
Codeg reloads a linked folder when its files change.

`dist/` is the package. It holds `codeg-extension.json`, and every path in
the manifest is a path inside `dist/` (`runtime.main` `dist/index.js` is
`dist/dist/index.js` here). Codeg never runs `npm install` for an extension,
so the build bundles every dependency in.

An iframe panel (`"ui": "frame"`, `"entry": "ui/board.html"`) is built too:
write the page as `src/ui/board.html` (with a `</body>`) and its script as
`src/ui/board.tsx` (or `.ts`); the build bundles the script for the browser
and inlines it, and the CSS it imports, into `dist/ui/board.html`.

## Check and pack

```sh
codeg-cli extension validate dist   # the manifest, its files, grants and fingerprints
codeg-cli extension pack dist       # the zip to upload to SRN
```

## Publish to npm

The build also writes `dist/package.json` (the `name` and `version` of this
project's `package.json`, and `files` listing everything in `dist/`), so
publish `dist/`, not the project root. The `version` in `package.json` and
in `codeg-extension.json` must be the same (the build stops otherwise): bump
both for every release.

```sh
npm run build
npm pack ./dist                            # optional: check the tarball first,
codeg-cli extension pack dist --npm <tgz>  # <tgz> is the file npm pack printed
npm publish ./dist                         # add --access public for a scoped name
```

The tarball's `package/` is then exactly the package in `dist/`. The
project's own `package.json` stays `private`, so `npm publish` in the
project root is refused.
