const { CoverageReporter } = require('./dependencies.cjs')('@jest/reporters');
const session = require('./session.cjs');

// Use Jest's normal V8-to-Istanbul conversion, including the transform's source map,
// coverage thresholds and collectCoverageFrom. Only the collection lifecycle changes.
module.exports = class AffectedCoverageReporter extends CoverageReporter {
  constructor(globalConfig, _options, context) {
    if (globalConfig.collectCoverage) throw new Error('Disable Jest collectCoverage when using the affected Jest collector.');
    super({ ...globalConfig, collectCoverage: true, coverageProvider: 'v8' }, context);
  }
  async onRunComplete(...args) {
    session.close(); // The reporter and the worker share a process with --runInBand.
    return super.onRunComplete(...args);
  }
};
