# {{title}}

A Codeg extension (`{{id}}`).

## Develop

```sh
npm install
npm run build                     # builds the installable package into dist/
codeg-cli extension dev dist      # loads dist/ into the running Codeg and follows its log
```

Edit `codeg-extension.json` and `src/`, then run `npm run build` again:
Codeg reloads a linked folder when its files change.

`dist/` is the package. It holds `codeg-extension.json`, and every path in
the manifest is a path inside `dist/` (`runtime.main` `dist/index.js` is
`dist/dist/index.js` here). Codeg never runs `npm install` for an extension,
so the build bundles every dependency in.

## Check and pack

```sh
codeg-cli extension validate dist   # the manifest, its files, grants and fingerprints
codeg-cli extension pack dist       # the zip to upload to SRN
```
