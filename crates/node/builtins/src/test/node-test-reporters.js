// Copyright Joyent, Inc. and other Node contributors. All rights reserved.
// Adapted from Node.js v26.13.1 lib/test/reporters.js and
// lib/internal/test_runner/reporter/{utils,tap,spec,dot,junit}.js (MIT).
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

'use strict';

const assert = require('node:assert');
const { relative } = require('node:path');
const { Transform } = require('node:stream');
const colorsModule = require('node:thinpack/internal/util/colors');
const { inspect } = require('node:thinpack/internal/util/inspect');
const { isError } = require('node:thinpack/internal/util');
const { isDate } = require('node:thinpack/internal/binding/types');
const { codes } = require('node:thinpack/internal/errors');

const kDefaultIndent = '    '; // 4 spaces
const kFrameStartRegExp = /^ {4}at /;
const kLineBreakRegExp = /\n|\r\n/;
const kDefaultTAPVersion = 13;
const kSubtestsFailed = 'subtestsFailed';
const kUnwrapErrors = new Set([
  'testCodeFailure',
  'hookFailed',
  'uncaughtException',
  'unhandledRejection',
]);
const inspectOptions = { __proto__: null, colors: false, breakLength: Infinity };

const colorize = colorsModule.shouldColorize(process.stdout);
const colors = colorize
  ? colorsModule
  : {
      white: '',
      red: '',
      green: '',
      yellow: '',
      blue: '',
      gray: '',
      reset: '',
    };
const indentMemo = new Map();

const reporterUnicodeSymbolMap = {
  __proto__: null,
  'test:fail': '\u2716 ',
  'test:pass': '\u2714 ',
  'test:diagnostic': '\u2139 ',
  'test:log': '\u2139 ',
  'test:coverage': '\u2139 ',
  'arrow:right': '\u25B6 ',
  'hyphen:minus': '\uFE63 ',
  'warning:alert': '\u26A0 ',
};

const reporterColorMap = {
  __proto__: null,
  get 'test:fail'() { return colors.red; },
  get 'test:pass'() { return colors.green; },
  get 'test:diagnostic'() { return colors.blue; },
  get 'test:log'() { return colors.blue; },
  get info() { return colors.blue; },
  get warn() { return colors.yellow; },
  get error() { return colors.red; },
};

function inspectWithNoCustomRetry(value, options) {
  try {
    return inspect(value, options);
  } catch {
    return inspect(value, { ...options, customInspect: false });
  }
}

function indent(nesting) {
  let value = indentMemo.get(nesting);
  if (value === undefined) {
    value = String.prototype.repeat.call('  ', nesting);
    indentMemo.set(nesting, value);
  }
  return value;
}

function tapIndent(nesting) {
  return String.prototype.repeat.call(kDefaultIndent, nesting);
}

function formatError(error, indentation) {
  const err = error.code === 'ERR_TEST_FAILURE' ? (error.cause ?? error) : error;
  const message = inspectWithNoCustomRetry(err, inspectOptions)
    .split(/\r?\n/)
    .join(`\n${indentation}  `);
  return `\n${indentation}  ${message}\n`;
}

function formatTestReport(type, data, showErrorDetails = true, prefix = '', indentation = '') {
  let color = reporterColorMap[type] ?? colors.white;
  let symbol = reporterUnicodeSymbolMap[type] ?? ' ';
  const { skip, todo, expectFailure } = data;
  const duration_ms = data.details?.duration_ms
    ? ` ${colors.gray}(${data.details.duration_ms}ms)${colors.white}`
    : '';
  const replayed = data.details?.passed_on_attempt !== undefined
    ? ` ${colors.gray}(passed on attempt ${data.details.passed_on_attempt})${colors.white}`
    : '';
  let title = `${data.name}${duration_ms}${replayed}`;

  if (skip !== undefined) {
    title += ` # ${typeof skip === 'string' && skip.length ? skip : 'SKIP'}`;
    color = colors.gray;
    symbol = reporterUnicodeSymbolMap['hyphen:minus'];
  } else if (todo !== undefined) {
    title += ` # ${typeof todo === 'string' && todo.length ? todo : 'TODO'}`;
    if (type === 'test:fail') {
      color = colors.yellow;
      symbol = reporterUnicodeSymbolMap['warning:alert'];
    }
  } else if (expectFailure !== undefined) {
    title += ' # EXPECTED FAILURE';
  }

  const err = showErrorDetails && data.details?.error
    ? formatError(data.details.error, indentation)
    : '';
  return `${prefix}${indentation}${color}${symbol}${title}${colors.white}${err}`;
}

// Ported from lib/internal/test_runner/reporter/tap.js.
function tapEscape(input) {
  let result = String.prototype.replaceAll.call(input, '\b', '\\b');
  result = result.replaceAll('\f', '\\f');
  result = result.replaceAll('\t', '\\t');
  result = result.replaceAll('\n', '\\n');
  result = result.replaceAll('\r', '\\r');
  result = result.replaceAll('\v', '\\v');
  result = result.replaceAll('\\', '\\\\');
  result = result.replaceAll('#', '\\#');
  return result;
}

function jsToYaml(indentation, name, value, seen) {
  if (value === undefined) return '';
  const prefix = `${indentation}  ${name}:`;
  if (value === null) return `${prefix} ~\n`;
  if (typeof value !== 'object') {
    if (typeof value !== 'string') {
      return `${prefix} ${inspectWithNoCustomRetry(value, inspectOptions)}\n`;
    }
    const lines = value.split(kLineBreakRegExp);
    if (lines.length === 1) {
      return `${prefix} ${inspectWithNoCustomRetry(value, inspectOptions)}\n`;
    }
    let str = `${prefix} |-\n`;
    for (let i = 0; i < lines.length; i++) str += `${indentation}    ${lines[i]}\n`;
    return str;
  }

  seen.add(value);
  const entries = Object.entries(value);
  const isErrorObj = isError(value);
  let propsIndent = indentation;
  let result = '';
  if (name != null) {
    result += prefix;
    if (isDate(value)) result += ` ${value.toISOString()}`;
    result += '\n';
    propsIndent += '  ';
  }
  for (let i = 0; i < entries.length; i++) {
    const [key, entryValue] = entries[i];
    if (isErrorObj && (key === 'cause' || key === 'code')) continue;
    if (seen.has(entryValue)) {
      result += `${propsIndent}  ${key}: <Circular>\n`;
      continue;
    }
    result += jsToYaml(propsIndent, key, entryValue, seen);
  }

  if (isErrorObj) {
    const {
      cause,
      code,
      failureType,
      message,
      expected,
      actual,
      operator,
      stack,
      name: errNameValue,
    } = value;
    let errMsg = message ?? '<unknown error>';
    let errName = errNameValue;
    let errStack = stack;
    let errCode = code;
    let errExpected = expected;
    let errActual = actual;
    let errOperator = operator;
    let errIsAssertion = value && typeof value === 'object' &&
      'expected' in value && 'actual' in value;
    if (code === 'ERR_TEST_FAILURE' && kUnwrapErrors.has(failureType)) {
      errStack = cause?.stack ?? errStack;
      errCode = cause?.code ?? errCode;
      errName = cause?.name ?? errName;
      errMsg = cause?.message ?? errMsg;
      if (cause && typeof cause === 'object' && 'expected' in cause && 'actual' in cause) {
        errExpected = cause.expected;
        errActual = cause.actual;
        errOperator = cause.operator ?? errOperator;
        errIsAssertion = true;
      }
    }
    result += jsToYaml(indentation, 'error', errMsg, seen);
    if (errCode) result += jsToYaml(indentation, 'code', errCode, seen);
    if (errName && errName !== 'Error') result += jsToYaml(indentation, 'name', errName, seen);
    if (errIsAssertion) {
      result += jsToYaml(indentation, 'expected', errExpected, new Set(seen));
      result += jsToYaml(indentation, 'actual', errActual, new Set(seen));
      if (errOperator) result += jsToYaml(indentation, 'operator', errOperator, seen);
    }
    if (typeof errStack === 'string') {
      const frames = [];
      for (const frame of errStack.split(kLineBreakRegExp)) {
        if (kFrameStartRegExp.test(frame)) frames.push(frame.replace(kFrameStartRegExp, ''));
      }
      if (frames.length > 0) {
        const frameDelimiter = `\n${indentation}    `;
        result += `${indentation}  stack: |-${frameDelimiter}`;
        result += `${frames.join(frameDelimiter)}\n`;
      }
    }
  }
  return result;
}

function reportTest(nesting, testNumber, status, name, skip, todo, expectFailure) {
  let line = `${tapIndent(nesting)}${status} ${testNumber}`;
  if (name) line += ` ${tapEscape(`- ${name}`)}`;
  if (skip !== undefined) {
    line += ` # SKIP${typeof skip === 'string' && skip.length ? ` ${tapEscape(skip)}` : ''}`;
  } else if (todo !== undefined) {
    line += ` # TODO${typeof todo === 'string' && todo.length ? ` ${tapEscape(todo)}` : ''}`;
  } else if (expectFailure !== undefined) {
    line += ` # EXPECTED FAILURE${typeof expectFailure === 'string' ? ` ${tapEscape(expectFailure)}` : ''}`;
  }
  return `${line}\n`;
}

function reportDetails(nesting, data = {}, location) {
  const { error, duration_ms } = data;
  const _indent = tapIndent(nesting);
  let details = `${_indent}  ---\n`;
  details += jsToYaml(_indent, 'duration_ms', duration_ms);
  details += jsToYaml(_indent, 'type', data.type);
  if (location) details += jsToYaml(_indent, 'location', location);
  details += jsToYaml(_indent, null, error, new Set());
  details += `${_indent}  ...\n`;
  return details;
}

class TapFormatter {
  constructor(version = true) {
    this.version = version;
  }

  start() {
    return this.version ? `TAP version ${kDefaultTAPVersion}\n` : '';
  }

  handle(type, data) {
    switch (type) {
      case 'test:fail': {
        const location = data.file
          ? `${data.file}:${data.line}:${data.column}`
          : null;
        return reportTest(
          data.nesting,
          data.testNumber,
          'not ok',
          data.name,
          data.skip,
          data.todo,
          data.expectFailure,
        ) + reportDetails(data.nesting, data.details, location);
      }
      case 'test:pass':
        return reportTest(
          data.nesting,
          data.testNumber,
          'ok',
          data.name,
          data.skip,
          data.todo,
          data.expectFailure,
        ) + reportDetails(data.nesting, data.details, null);
      case 'test:plan':
        return `${tapIndent(data.nesting)}1..${data.count}\n`;
      case 'test:start':
        return `${tapIndent(data.nesting)}# Subtest: ${tapEscape(data.name)}\n`;
      case 'test:stderr':
      case 'test:stdout': {
        let output = '';
        for (const line of String(data.message).split(kLineBreakRegExp)) {
          if (line.length === 0) continue;
          output += `# ${tapEscape(line)}\n`;
        }
        return output;
      }
      case 'test:diagnostic':
      case 'test:log':
        return `${tapIndent(data.nesting)}# ${tapEscape(data.message)}\n`;
      default:
        return '';
    }
  }

  flush() { return ''; }
}

async function* tap(source) {
  yield `TAP version ${kDefaultTAPVersion}\n`;
  const formatter = new TapFormatter(false);
  for await (const event of source) {
    const chunk = formatter.handle(event.type, event.data);
    if (chunk) yield chunk;
  }
}

// Ported from lib/internal/test_runner/reporter/spec.js.
class SpecFormatter {
  #stack = [];
  #reported = [];
  #failedTests = [];
  #cwd = process.cwd();

  #formatFailedTestResults() {
    if (this.#failedTests.length === 0) return '';
    const results = [
      `\n${reporterColorMap['test:fail']}${reporterUnicodeSymbolMap['test:fail']}failing tests:${colors.white}\n`,
    ];
    for (let i = 0; i < this.#failedTests.length; i++) {
      const test = this.#failedTests[i];
      const formattedErr = formatTestReport('test:fail', test);
      if (test.file) {
        const relPath = relative(this.#cwd, test.file);
        results.push(`test at ${relPath}:${test.line}:${test.column}`);
      }
      results.push(formattedErr);
    }
    this.#failedTests = [];
    return results.join('\n');
  }

  #handleTestReportEvent(type, data) {
    const subtest = this.#stack.shift();
    if (subtest) {
      assert(subtest.type === 'test:start');
      assert(subtest.data.nesting === data.nesting);
      assert(subtest.data.name === data.name);
    }
    let prefix = '';
    while (this.#stack.length > 0) {
      const parent = this.#stack.pop();
      assert(parent.type === 'test:start');
      const msg = parent.data;
      this.#reported.unshift(msg);
      prefix += `${indent(msg.nesting)}${reporterUnicodeSymbolMap['arrow:right']}${msg.name}\n`;
    }
    const indentation = indent(data.nesting);
    return `${formatTestReport(type, data, false, prefix, indentation)}\n`;
  }

  handleEvent({ type, data }) {
    switch (type) {
      case 'test:fail':
        if (data.details?.error?.failureType !== kSubtestsFailed) {
          this.#failedTests.push(data);
        }
        return this.#handleTestReportEvent(type, data);
      case 'test:pass':
        return this.#handleTestReportEvent(type, data);
      case 'test:start':
        this.#stack.unshift({ __proto__: null, data, type });
        break;
      case 'test:stderr':
      case 'test:stdout':
        return data.message;
      case 'test:diagnostic':
      case 'test:log': {
        const diagnosticColor = reporterColorMap[data.level] || reporterColorMap[type];
        return `${diagnosticColor}${indent(data.nesting)}${reporterUnicodeSymbolMap[type]}${data.message}${colors.white}\n`;
      }
      case 'test:summary':
        if (data.file === undefined) return this.#formatFailedTestResults();
        break;
      default:
        break;
    }
    return undefined;
  }

  start() { return ''; }
  handle(type, data) { return this.handleEvent({ type, data }) ?? ''; }
  flush() { return this.#formatFailedTestResults(); }
}

class SpecReporter extends Transform {
  #formatter = new SpecFormatter();

  constructor() {
    super({ __proto__: null, writableObjectMode: true });
  }

  _transform(chunk, _encoding, callback) {
    const output = this.#formatter.handleEvent(chunk);
    if (output === undefined) callback();
    else callback(null, output);
  }

  _flush(callback) {
    const output = this.#formatter.flush();
    if (output === '') callback();
    else callback(null, output);
  }
}

// Ported from lib/internal/test_runner/reporter/dot.js.
class DotFormatter {
  #count = 0;
  #columns = getLineLength();
  #failedTests = [];
  #diagnostics = [];

  start() { return ''; }

  handle(type, data) {
    let output = '';
    if (type === 'test:pass') {
      output += `${colors.green}.${colors.reset}`;
    }
    if (type === 'test:fail') {
      output += `${colors.red}X${colors.reset}`;
      this.#failedTests.push(data);
    }
    if ((type === 'test:fail' || type === 'test:pass') && ++this.#count === this.#columns) {
      output += '\n';
      this.#columns = getLineLength();
      this.#count = 0;
    }
    if (type === 'test:diagnostic' && data.level === 'error') {
      this.#diagnostics.push(data);
    }
    return output;
  }

  flush() {
    let output = '\n';
    if (this.#diagnostics.length > 0) {
      for (const diagnostic of this.#diagnostics) {
        const color = reporterColorMap[diagnostic.level] ||
          reporterColorMap['test:diagnostic'];
        output += `${color}${reporterUnicodeSymbolMap['test:diagnostic']}${diagnostic.message}${colors.white}\n`;
      }
    }
    if (this.#failedTests.length > 0) {
      output += `\n${colors.red}Failed tests:${colors.white}\n\n`;
      for (const test of this.#failedTests) {
        output += formatTestReport('test:fail', test);
      }
      this.#failedTests = [];
    }
    return output;
  }
}

function getLineLength() {
  return Math.max(process.stdout.columns ?? 20, 20);
}

async function* dot(source) {
  const formatter = new DotFormatter();
  for await (const event of source) {
    const chunk = formatter.handle(event.type, event.data);
    if (chunk) yield chunk;
  }
  yield formatter.flush();
}

// Ported from lib/internal/test_runner/reporter/junit.js.
function escapeAttribute(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&apos;');
}

function escapeContent(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;');
}

function escapeComment(value) {
  return String(value)
    .replaceAll('--', '&#45;&#45;')
    .replace(/-$/, '&#45;');
}

function formatTime(durationMs) {
  return ((durationMs ?? 0) / 1000).toFixed(6);
}

function junitErrorMessage(error) {
  if (error && error.code === 'ERR_TEST_FAILURE' && error.cause?.message) {
    return error.cause.message;
  }
  return error?.message ?? String(error);
}

class JunitFormatter {
  #root = { isRoot: true, children: [] };
  #stack = [];
  #byId = new Map();
  #flushed = false;

  constructor() {
    this.#stack.push(this.#root);
  }

  start() { return ''; }

  handle(type, data) {
    switch (type) {
      case 'test:start': {
        const node = {
          type,
          name: data?.name ?? '',
          nesting: data?.nesting ?? 0,
          testId: data?.testId,
          parentId: data?.parentId,
          children: [],
          duration_ms: 0,
          skip: undefined,
          todo: undefined,
          error: undefined,
          timestamp: new Date().toISOString(),
        };
        let parent;
        if (node.parentId !== undefined && this.#byId.has(node.parentId)) {
          parent = this.#byId.get(node.parentId);
        } else if (node.testId !== undefined && node.nesting === 0) {
          parent = this.#root;
        } else {
          // Nesting-based fallback for event streams without testId/parentId.
          while (this.#stack.length > node.nesting + 1) this.#stack.pop();
          parent = this.#stack[this.#stack.length - 1];
          this.#stack.push(node);
        }
        parent.children.push(node);
        if (node.testId !== undefined) this.#byId.set(node.testId, node);
        break;
      }
      case 'test:pass':
      case 'test:fail': {
        let node;
        if (data?.testId !== undefined && this.#byId.has(data.testId)) {
          node = this.#byId.get(data.testId);
        } else {
          const targetNesting = data?.nesting ?? 0;
          const targetName = data?.name ?? '';
          for (let i = this.#stack.length - 1; i >= 1; i--) {
            if (this.#stack[i].nesting === targetNesting &&
                this.#stack[i].name === targetName &&
                this.#stack[i].type === 'test:start') {
              node = this.#stack[i];
              this.#stack.length = i;
              break;
            }
          }
          if (!node) {
            node = {
              type,
              name: targetName,
              nesting: targetNesting,
              children: [],
              timestamp: new Date().toISOString(),
            };
            this.#root.children.push(node);
          }
        }
        node.type = type;
        node.duration_ms = data?.details?.duration_ms ?? 0;
        node.skip = data?.skip;
        node.todo = data?.todo;
        node.error = data?.details?.error;
        break;
      }
      case 'test:diagnostic':
      case 'test:log':
        if (data?.message !== undefined) {
          this.#root.children.push({ isComment: true, message: data.message });
        }
        break;
      default:
        break;
    }
    return '';
  }

  flush() {
    if (this.#flushed) return '';
    this.#flushed = true;
    const lines = [
      '<?xml version="1.0" encoding="utf-8"?>',
      '<testsuites>',
    ];
    for (let i = 0; i < this.#root.children.length; i++) {
      this.#renderNode(this.#root.children[i], 1, lines);
    }
    lines.push('</testsuites>');
    return `${lines.join('\n')}\n`;
  }

  #renderNode(node, depth, lines) {
    const pad = '\t'.repeat(depth);
    if (node.isComment) {
      lines.push(`${pad}<!-- ${escapeComment(node.message)} -->`);
      return;
    }
    const testChildren = node.children.filter((child) => !child.isComment);
    if (testChildren.length > 0) {
      let failures = 0;
      let skipped = 0;
      for (let i = 0; i < testChildren.length; i++) {
        const child = testChildren[i];
        if (child.type === 'test:fail') failures++;
        else if (child.skip !== undefined || child.todo !== undefined) skipped++;
      }
      lines.push(
        `${pad}<testsuite name="${escapeAttribute(node.name)}" ` +
        `time="${formatTime(node.duration_ms)}" disabled="0" errors="0" ` +
        `tests="${testChildren.length}" failures="${failures}" skipped="${skipped}" ` +
        `timestamp="${node.timestamp}">`,
      );
      for (let i = 0; i < node.children.length; i++) {
        this.#renderNode(node.children[i], depth + 1, lines);
      }
      lines.push(`${pad}</testsuite>`);
      return;
    }
    const hasSkip = node.skip !== undefined || node.todo !== undefined;
    const hasFailure = node.type === 'test:fail';
    const openTag = `${pad}<testcase name="${escapeAttribute(node.name)}" ` +
      `time="${formatTime(node.duration_ms)}" classname="test"`;
    if (!hasSkip && !hasFailure) {
      lines.push(`${openTag}/>`);
      return;
    }
    lines.push(`${openTag}>`);
    if (node.skip !== undefined) {
      lines.push(
        `${pad}\t<skipped type="skipped" message="${escapeAttribute(String(node.skip))}"/>`,
      );
    } else if (node.todo !== undefined) {
      lines.push(
        `${pad}\t<skipped type="todo" message="${escapeAttribute(String(node.todo))}"/>`,
      );
    }
    if (hasFailure) {
      const error = node.error;
      const errType = error?.failureType ?? error?.name ?? 'testCodeFailure';
      const errMessage = error ? junitErrorMessage(error) : 'test failed';
      if (error !== undefined && error !== null) {
        const body = escapeContent(inspectWithNoCustomRetry(error, inspectOptions));
        lines.push(
          `${pad}\t<failure type="${escapeAttribute(errType)}" ` +
          `message="${escapeAttribute(errMessage)}">`,
        );
        lines.push(body);
        lines.push(`${pad}\t</failure>`);
      } else {
        lines.push(
          `${pad}\t<failure type="${escapeAttribute(errType)}" ` +
          `message="${escapeAttribute(errMessage)}"/>`,
        );
      }
    }
    lines.push(`${pad}</testcase>`);
  }
}

async function* junit(source) {
  const formatter = new JunitFormatter();
  for await (const event of source) {
    const chunk = formatter.handle(event.type, event.data);
    if (chunk) yield chunk;
  }
  const tail = formatter.flush();
  if (tail) yield tail;
}

function spec() {
  return new SpecReporter();
}

function createFormatter(name) {
  if (name === 'tap') return new TapFormatter(true);
  if (name === 'spec') return new SpecFormatter();
  if (name === 'dot') return new DotFormatter();
  if (name === 'junit') return new JunitFormatter();
  throw new codes.ERR_INVALID_ARG_VALUE('reporter', name, 'is not a valid reporter');
}

module.exports = { dot, junit, spec, tap };
Object.defineProperty(module.exports, '_createFormatter', {
  value: createFormatter,
  enumerable: false,
});
