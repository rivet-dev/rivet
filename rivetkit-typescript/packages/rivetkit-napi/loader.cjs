// On Linux the generated libc check calls process.report.getReport(), which
// can block on reverse DNS for open sockets. Keep the override synchronous
// so overlapping imports cannot save and restore each other's settings.
const report = process.platform === "linux" && process.report;
const suppress = report?.excludeNetwork === false;
if (suppress) report.excludeNetwork = true;
try {
	// Keep this direct re-export so Node can find the named ESM exports.
	module.exports = require("./index.js");
} finally {
	if (suppress) report.excludeNetwork = false;
}
