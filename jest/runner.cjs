const { existsSync } = require('node:fs');
const { createRequire } = require('node:module');
const { isAbsolute, relative, sep } = require('node:path');
const { fileURLToPath } = require('node:url');
const jestCore = require('./dependencies.cjs');
const configRequire = createRequire(jestCore.resolve('jest-config/package.json'));
const circus = configRequire('jest-circus/runner').default;
const { shouldInstrument } = jestCore('@jest/transform');
const session = require('./session.cjs');

module.exports = async function run(globalConfig, project, environment, runtime, ...args) {
  if (globalConfig.collectCoverage) throw new Error('Disable Jest collectCoverage when using the affected Jest collector.');
  if (!runtime.affectedCoverage) throw new Error('Configure both affected Jest project options (runtime and testRunner).');
  const { sources, options } = runtime.affectedCoverage;
  await session.begin();
  const result = await circus(globalConfig, project, environment, runtime, ...args);
  const snapshot = await session.take();
  const root = options.globalRootDir ?? project.rootDir;
  const selected = new Map();
  result.v8Coverage = [];
  for (const script of snapshot.result) {
    if (!script.url.startsWith('file:')) continue;
    const filename = fileURLToPath(script.url);
    let include = selected.get(filename);
    if (include === undefined) {
      const path = relative(root, filename);
      const inRoot = !isAbsolute(path) && path !== '..' && !path.startsWith(`..${sep}`);
      // shouldInstrument also supports forceCoverageMatch and collectCoverageFrom for files
      // outside this runtime's transform list. It only needs to know if this filename is in it.
      include = inRoot && shouldInstrument(filename, options, project, sources.has(filename) ? [filename] : []);
      const source = sources.get(filename);
      if (include && source && source.code !== source.originalCode && (!source.sourceMapPath || !existsSync(source.sourceMapPath))) {
        throw new Error(`Jest transformed ${filename} without a source map. Enable source maps in its transformer to measure the original file.`);
      }
      selected.set(filename, include);
    }
    if (include) result.v8Coverage.push({ result: { ...script, url: filename }, codeTransformResult: sources.get(filename) });
  }
  return result;
};
