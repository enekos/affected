`compiled/` is `src/main.js` bundled by `esbuild --bundle --sourcemap --platform=node --format=esm`
(0.28) to `dist/main.mjs`. Regenerate both files together. The test copies it to `dist/`, the
path its source map names.
