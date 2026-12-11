const { createRequire } = require('node:module');

// Use the runtime, file filters and reporter from the same Jest installation as the tests.
const jest = createRequire(require.resolve('jest/package.json', { paths: [process.cwd(), __dirname] }));
module.exports = createRequire(jest.resolve('@jest/core/package.json'));
