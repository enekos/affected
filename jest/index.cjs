// runtime and testRunner belong to each Jest project; reporters belongs to the root config.
exports.project = {
  runtime: require.resolve('./runtime.cjs'),
  testRunner: require.resolve('./runner.cjs'),
};
exports.reporter = require.resolve('./reporter.cjs');
