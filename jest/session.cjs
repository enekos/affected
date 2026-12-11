const { Session } = require('node:inspector');
const { promisify } = require('node:util');
let session;
let post;

// A Jest worker runs one suite at a time. Taking precise coverage resets the counters.
exports.begin = async function begin() {
  if (session) {
    await post('Profiler.takePreciseCoverage'); // Discard the interval between suites, including setupFiles.
    return;
  }
  session = new Session();
  try {
    session.connect();
    post = promisify(session.post.bind(session));
    await post('Profiler.enable');
    await post('Profiler.startPreciseCoverage', { callCount: true, detailed: true });
  } catch (error) {
    exports.close();
    throw error;
  }
};
exports.take = () => post('Profiler.takePreciseCoverage');
exports.close = function close() {
  session?.disconnect();
  session = undefined;
  post = undefined;
};
