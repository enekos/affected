`compiled/` is `src/lib.ts` compiled by `tsc --target es2019 --module commonjs --sourceMap`.
Regenerate both files together: the tests hold the map against the source as it is here. The test copies it to `dist/`, the path its source map names.
