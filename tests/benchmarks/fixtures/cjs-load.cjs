const { now, report } = require("./report.cjs");

const start = now();
const result = require("./modules/1.cjs");
report(start, result);
