"use strict";

const { now, measure, report } = require("./_report.cjs");

const lines = [
  "2026-12-25T15:00:01Z INFO  req=98421 method=POST path=/api/v2/items/42 status=201 dur=14.8ms",
  "2026-12-25T15:00:02Z WARN  req=98422 method=GET  path=/health/ready    status=200 dur=0.4ms",
  "2026-12-25T15:00:03Z ERROR req=98423 method=PUT  path=/api/v2/users/7  status=503 dur=201.3ms",
  "2026-12-25T15:00:04Z DEBUG req=98424 method=DEL  path=/cache/key/alpha status=204 dur=2.1ms",
];
const logRe = /^(\d{4}-\d{2}-\d{2}T[\d:]+Z)\s+(\w+)\s+req=(\d+)\s+method=(\w+)\s+path=(\S+)\s+status=(\d+)/;
const testRe = /status=([2345]\d\d)\s+dur=(\d+\.\d+)ms$/;
const replaceRe = /(\w+)=([^\s]+)/g;

const sub = {};
const start = now();
let acc = 0;

measure(sub, "exec_captures", () => {
  for (let i = 0; i < 50000; i++) {
    const m = logRe.exec(lines[i & 3]);
    acc = (acc + m[2].length + m[3].length + m[5].length + m[6].charCodeAt(0)) | 0;
  }
});

measure(sub, "test_loop", () => {
  for (let i = 0; i < 100000; i++) {
    if (testRe.test(lines[i & 3])) acc = (acc + 1) | 0;
  }
});

measure(sub, "replace_captures", () => {
  for (let i = 0; i < 20000; i++) {
    const out = lines[i & 3].replace(replaceRe, "$2:$1");
    acc = (acc + out.length) | 0;
  }
});

report(start, acc, sub);
