const jestCore = require('./dependencies.cjs');
const Runtime = jestCore('jest-runtime').default;

// The runtime can clear its transform cache during jest.resetModules(). Keep the exact
// generated text and source-map path through the end of this suite, including cache hits.
module.exports = class CoverageRuntime extends Runtime {
  constructor(config, environment, resolver, transformer, cacheFS, coverageOptions, ...rest) {
    const sources = new Map();
    const record = (filename, transformed) => {
      sources.set(filename, transformed);
      return transformed;
    };
    const transform = (filename, ...args) => record(filename, transformer.transform(filename, ...args));
    const transformAsync = async (filename, ...args) => record(filename, await transformer.transformAsync(filename, ...args));
    const trackingTransformer = new Proxy(transformer, {
      get(target, key) {
        if (key === 'transform') return transform;
        if (key === 'transformAsync') return transformAsync;
        const value = Reflect.get(target, key, target);
        return typeof value === 'function' ? value.bind(target) : value;
      },
    });
    super(config, environment, resolver, trackingTransformer, cacheFS, coverageOptions, ...rest);
    this.affectedCoverage = { sources, options: { ...coverageOptions, collectCoverage: true, coverageProvider: 'v8' } };
  }
};
