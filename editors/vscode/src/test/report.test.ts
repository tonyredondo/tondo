// What tondo says, as the extension reads it: the list, the events and
// the report of `tondo test`, `tondo graph`, `tondo check`, `tondo
// doc-test` and `tondo version`.

import * as assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  NEEDED,
  exploredOrders,
  modelSteps,
  apiMatches,
  dependencyArgs,
  splitArgs,
  unreachedMarks,
  benchLine,
  checked,
  counterRows,
  covered,
  duration,
  examples,
  failures,
  graphed,
  hotLines,
  incompatible,
  optimizedLines,
  listed,
  outcomes,
  place,
  dumpPage,
  apiMarks,
  apiSummary,
  failureMarks,
  logpointArgs,
  lineValues,
  needsLive,
  heldPlace,
  liveHover,
  requestRow,
  stepRow,
  warningPlace,
  programOf,
  recordedRun,
  reloadShown,
  reloaded,
  rendered,
  kindMark,
  debugFlags,
  internalModule,
  layoutBadge,
  systemBadge,
  systemOfTarget,
  searchLine,
  tableHtml,
  mermaid,
  timelineHtml,
  originsMarkdown,
  comparedMarkdown,
  diffMarkdown,
  running,
  served,
  share,
  tagLine,
  testEvent,
  traced,
  verdict,
} from '../report';

const source = (line: number) => ({ file: 'src/main_test.to', line, column: 6 });

test('a list gives suites first, with their tests under them', () => {
  const list = JSON.stringify({
    format: 'tondo-test-list-0.1/1',
    suites: [{ id: 'p::unit::p::group', parent: null, name: 'group', source: source(9) }],
    tests: [
      { id: 'p::unit::p::adds', parent: null, name: 'adds', source: source(1) },
      { id: 'p::unit::p::group::inner', parent: 'p::unit::p::group', name: 'inner', source: source(10) },
    ],
  });
  assert.deepEqual(
    listed(list).map((n) => [n.id, n.parent, n.suite, n.line]),
    [
      ['p::unit::p::group', null, true, 9],
      ['p::unit::p::adds', null, false, 1],
      ['p::unit::p::group::inner', 'p::unit::p::group', false, 10],
    ],
  );
});

test('a report says how each test ended, why and where', () => {
  const stream = (data: string) => ({ encoding: 'utf8', data });
  const report = JSON.stringify({
    format: 'tondo-test-report-0.1/1',
    suites: [],
    tests: [
      {
        id: 'p::unit::p::adds',
        name: 'adds',
        status: 'passed',
        decisive_attempt: 1,
        attempts: [
          { failure: null, skip: null, logs: ['logged'], stdout: stream('out\n'), stderr: stream(''), tags: { component: 'users', kind: 'unit' } },
        ],
      },
      {
        id: 'p::unit::p::fails',
        name: 'fails',
        status: 'failed-panic',
        decisive_attempt: 1,
        attempts: [
          {
            failure: { kind: 'panic', message: 'assertion-failed: wrong sum', source: { file: 'src/main_test.to', line: 7, column: 5 } },
            skip: null,
            logs: [],
            stdout: { encoding: 'base64', data: Buffer.from('bytes').toString('base64') },
            stderr: stream(''),
          },
        ],
      },
      {
        id: 'p::unit::p::later',
        name: 'later',
        status: 'skipped',
        decisive_attempt: 1,
        attempts: [{ failure: null, skip: { reason: 'not yet', source: source(12) }, logs: [], stdout: stream(''), stderr: stream('') }],
      },
    ],
  });
  const [passed, failed, skipped] = outcomes(report);
  assert.equal(passed.verdict, 'passed');
  assert.equal(passed.output, 'out\nlogged\n');
  assert.equal(tagLine(passed.tags), 'component=users, kind=unit');
  assert.equal(tagLine(failed.tags), '');
  assert.equal(failed.verdict, 'failed');
  assert.equal(failed.message, 'assertion-failed: wrong sum');
  assert.deepEqual([failed.file, failed.line, failed.column], ['src/main_test.to', 7, 5]);
  assert.equal(failed.output, 'bytes');
  assert.equal(skipped.verdict, 'skipped');
  assert.equal(skipped.message, 'not yet');
});

test('every status of the report has a verdict', () => {
  assert.equal(verdict('flaky-pass'), 'passed');
  assert.equal(verdict('blocked-skip'), 'skipped');
  assert.equal(verdict('failed-error'), 'failed');
  for (const status of ['timeout', 'crashed', 'blocked-setup', 'resource-limit', 'infrastructure']) {
    assert.equal(verdict(status), 'errored');
  }
});

test('the events of a run say what started and how each attempt ended, then the report', () => {
  const stream = (data: string) => ({ encoding: 'utf8', data });
  assert.deepEqual(testEvent('{"event":"pass","format":"tondo-test-events-0.1/1","iteration":1,"round":0,"tests":["p::a"]}'), {
    event: 'pass',
    tests: ['p::a'],
  });
  assert.deepEqual(testEvent('{"event":"start","id":"p::a","suite":false,"iteration":1,"round":0}'), { event: 'start', id: 'p::a' });
  const end = testEvent(
    JSON.stringify({
      event: 'end',
      id: 'p::a',
      status: 'failed-error',
      duration_ms: 12,
      failure: { kind: 'error', message: 'bad input', source: { file: 'src/a_test.to', line: 3, column: 5 } },
      skip: null,
      logs: [],
      stdout: stream('printed\n'),
      stderr: stream(''),
    }),
  );
  assert.equal(end?.event, 'end');
  if (end?.event === 'end') {
    assert.equal(end.duration, 12);
    assert.deepEqual([end.outcome.verdict, end.outcome.message, end.outcome.line, end.outcome.output], ['failed', 'bad input', 3, 'printed\n']);
  }
  assert.deepEqual(testEvent('{"event":"output","id":"p::a","suite":false,"iteration":1,"round":0,"stdout":{"encoding":"utf8","data":"half"}}'), {
    event: 'output',
    id: 'p::a',
    text: 'half',
  });
  const compared = testEvent(
    JSON.stringify({
      event: 'end',
      id: 'p::b',
      status: 'failed-panic',
      failure: {
        kind: 'panic',
        message: 'assertion-failed: sum\n  condition: sum == 5\n  left:  4\n  right: 5',
        source: { file: 'src/a_test.to', line: 7, column: 5 },
        comparison: { left: '4', right: '5' },
        stack: [
          { function: 'add', source: { file: 'src/a.to', line: 2, column: 5 }, task: 0, times: 1 },
          { function: 'test b', source: { file: 'src/a_test.to', line: 7, column: 5 }, task: 0, times: 1 },
          { function: 'main', source: null, task: 1, times: 1 },
        ],
      },
      logs: ['noted'],
      stdout: stream('x'),
      stderr: stream(''),
    }),
  );
  assert.equal(compared?.event, 'end');
  if (compared?.event === 'end') {
    assert.deepEqual(compared.outcome.comparison, { left: '4', right: '5' });
    assert.deepEqual(
      compared.outcome.stack.map((f) => [f.function, f.file, f.line]),
      [
        ['add', 'src/a.to', 2],
        ['test b', 'src/a_test.to', 7],
      ],
    );
    assert.equal(compared.outcome.logs, 'noted\n');
    assert.equal(compared.outcome.output, 'xnoted\n');
  }
  const report = testEvent(JSON.stringify({ event: 'report', report: { compiled: true, suites: [], tests: [{ id: 'p::a', status: 'flaky-pass', attempts: [] }] } }));
  assert.deepEqual(report?.event === 'report' && [report.compiled, report.outcomes.map((o) => o.verdict)], [true, ['passed']]);
  const uncompiled = testEvent('{"event":"report","report":{"compiled":false,"suites":[],"tests":[]}}');
  assert.equal(uncompiled?.event === 'report' && uncompiled.compiled, false);
  assert.equal(testEvent('warning: not json'), undefined);
});

test('a file runs as its project, or alone, as tondo graph says', () => {
  const inProject = place('{"format":"tondo-graph-0.1/1","ok":true,"root":"/w/app","project":true,"focus":"app.models","packages":[]}');
  assert.deepEqual(inProject, { root: '/w/app', project: true, module: 'app.models' });
  assert.deepEqual(programOf(inProject, '/w/app/src/models/user.to'), { program: '/w/app', cwd: '/w/app' });
  const alone = place('{"format":"tondo-graph-0.1/1","ok":true,"root":"/w/hello.to","project":false,"focus":null,"packages":[]}');
  assert.deepEqual(programOf(alone, '/w/hello.to'), { program: '/w/hello.to', cwd: '/w' });
  assert.throws(() => place('{"format":"tondo-error-0.1/1","ok":false,"message":"no"}'));
});

test('a tondo older than the extension is told to update', () => {
  const version = (features: string[]) => JSON.stringify({ format: 'tondo-version-0.1/1', ok: true, version: '0.1.0-dev', features });
  assert.equal(incompatible(version(NEEDED)), undefined);
  assert.match(incompatible(version(['json'])) ?? '', /older than the extension/);
  assert.match(incompatible('{"format":"tondo-version-0.1/1","ok":true,"version":"0.1.0-dev"}') ?? '', /older/);
  assert.match(incompatible('tondo 0.1.0-dev (native, cranelift)\n') ?? '', /older than the extension.*install\.sh/);
});

test('the tests the language server sends are a list, with each file whole', () => {
  const sent = served({
    root: 'file:///w/app',
    tests: [
      { id: 'app::unit::app::group', parent: null, name: 'group', suite: true, location: { uri: 'file:///w/app/src/main_test.to', range: { start: { line: 4, character: 6 } } } },
      { id: 'app::unit::app::group::inner', parent: 'app::unit::app::group', name: 'inner', suite: false },
    ],
  });
  assert.equal(sent.dir, '/w/app');
  assert.deepEqual(sent.nodes[0], {
    id: 'app::unit::app::group',
    parent: null,
    name: 'group',
    suite: true,
    bench: false,
    fuzz: false,
    file: '/w/app/src/main_test.to',
    line: 5,
    column: 7,
  });
  assert.equal(sent.nodes[1].file, undefined);
});

test('a report of coverage says how many times each line, function and way ran', () => {
  const report = JSON.stringify({
    format: 'tondo-coverage-0.1/1',
    files: [
      {
        file: 'src/main.to',
        lines: [{ line: 10, count: 4 }],
        functions: [{ name: 'area', line: 9, count: 2 }],
        branches: [{ branch: { line: 10, column: 5 }, line: 11, column: 9, label: 'Shape.Circle(r)', count: 1 }],
      },
    ],
    summary: {},
  });
  const [file] = covered(report);
  assert.equal(file.file, 'src/main.to');
  assert.deepEqual(file.branches[0].branch, { line: 10, column: 5 });
  assert.throws(() => covered('{"format":"tondo-test-report-0.1/1"}'));
});

test('running programs, counters, traces and graphs read as the views show them', () => {
  const programs = running('{"format":"tondo-ps-0.1/1","ok":true,"programs":[{"pid":7,"program":"/w/app","arguments":["-v"],"uptime_ms":10}]}');
  assert.deepEqual(programs.map((p) => [p.pid, p.program]), [[7, '/w/app']]);
  assert.throws(() => running('[]'));
  const rows = counterRows(
    '{"pid":7,"uptime_ms":10,"counters":[{"name":"tasks","unit":"","value":3},{"name":"heap","unit":"bytes","value":100,"rate":2.5},{"name":"gc","unit":"us","value":4}]}',
  );
  assert.deepEqual(rows, [
    { name: 'tasks', value: '3' },
    { name: 'heap', value: '100 bytes, 2.5 bytes/s' },
    { name: 'gc', value: '4 µs' },
  ]);
  assert.equal(counterRows('not json'), undefined);
  assert.deepEqual(traced('{"format":"tondo-trace-0.1/1","ok":true,"timeline":"/t/a.json","profile":"/t/a.folded"}'), {
    timeline: '/t/a.json',
    profile: '/t/a.folded',
  });
  assert.throws(() => traced('{"format":"tondo-error-0.1/1","ok":false,"message":"no program app"}'), /no program app/);
  const packages = graphed(
    JSON.stringify({
      format: 'tondo-graph-0.1/1',
      packages: [{ name: 'app', dir: '/w/app' }],
      modules: [
        { name: 'app', package: 'app', files: ['/w/app/src/main.to'], imports: [{ module: 'std.json', file: '/w/app/src/main.to', line: 1 }] },
        { name: 'std.json', package: 'std', files: [], imports: [] },
      ],
    }),
  );
  assert.deepEqual(packages.map((p) => [p.name, p.modules.map((m) => m.name)]), [
    ['app', ['app']],
    ['std', ['std.json']],
  ]);
});

test('a check gives its diagnostics, counted from 0, and the terminal shows them from 1', () => {
  const report = checked(
    JSON.stringify({
      format: 'tondo-check-0.1/1',
      ok: false,
      diagnostics: [
        {
          code: 'E1001',
          file: 'src/main.to',
          message: 'unknown name `foo`',
          range: { start: { byte: 16, line: 1, column: 4 }, end: { byte: 19, line: 1, column: 7 } },
          severity: 'error',
        },
      ],
    }),
  );
  assert.equal(report.ok, false);
  assert.deepEqual(report.problems[0].start, { line: 1, column: 4 });
  assert.deepEqual(report.problems[0].end, { line: 1, column: 7 });
  assert.equal(rendered(report.problems[0]), 'error[E1001]: unknown name `foo`\n  --> src/main.to:2:5');
  // A build says what it built; an error that is no diagnostic is one.
  assert.equal(checked('{"format":"tondo-build-0.1/1","ok":true,"output":"app","diagnostics":[]}').output, 'app');
  const broken = checked('{"format":"tondo-error-0.1/1","ok":false,"message":"tondo.toml: line 1: expected `key = value`"}');
  assert.equal(rendered(broken.problems[0]), 'error: tondo.toml: line 1: expected `key = value`');
  assert.throws(() => checked('{}'));
});

test("a document's examples, and what doc-test says of those that fail", () => {
  const text = '# Doc\n\n~~~tondo\nfn main() {}\n~~~\n\n~~~tondo compile-fail E1102\nfn main() {}\r\n~~~\n';
  assert.deepEqual(examples(text), [
    { line: 2, header: 'tondo' },
    { line: 6, header: 'tondo compile-fail E1102' },
  ]);
  const failed = failures('doc.md:7: this example should fail with E1102, and it compiles\n  more\n/w/b.md:3: does not parse\n');
  assert.deepEqual([...failed], [
    [7, 'this example should fail with E1102, and it compiles\n  more'],
    [3, 'does not parse'],
  ]);
});

test('benchmarks are marked, and what they measured reads as tondo shows it', () => {
  const list = JSON.stringify({
    format: 'tondo-test-list-0.1/1',
    suites: [],
    tests: [
      { id: 'p::unit::p::adds', parent: null, name: 'adds', bench: false },
      { id: 'p::unit::p::parsing', parent: null, name: 'parsing', bench: true },
    ],
  });
  assert.deepEqual(
    listed(list).map((n) => [n.name, n.bench]),
    [
      ['adds', false],
      ['parsing', true],
    ],
  );
  const benchmark = {
    name: 'parse 10',
    ns_per_op: { median: 1973.4, deviation: 9.9 },
    allocations_per_op: 51,
    bytes_per_op: 1685,
    baseline: { change_percent: 7.443, verdict: 'slower', regressed: '7.4% slower' },
  };
  const ended = testEvent(JSON.stringify({ event: 'end', id: 'p::unit::p::parsing', status: 'passed', benchmarks: [benchmark] }));
  assert.ok(ended?.event === 'end');
  const [measured] = ended.outcome.benchmarks;
  assert.equal(benchLine(measured), 'parse 10  1.973 µs/op  ±0.5%  51 allocs/op  1685 B/op  +7.4% slower, regressed: 7.4% slower');
  assert.equal(benchLine({ ...measured, change: undefined, allocations: 0.5 }), 'parse 10  1.973 µs/op  ±0.5%  0.50 allocs/op  1685 B/op');
  assert.equal(duration(152.24), '152.2 ns');
  assert.equal(duration(2.5e9), '2.500 s');
});

test("a profile's hot lines, and how much each took at its end", () => {
  const shown = JSON.stringify({
    format: 'tondo-profile-show-0.1/1',
    type: 'cpu',
    unit: 'nanoseconds',
    total: 146_000_000,
    lines: [
      {
        file: 'busy.to',
        line: 14,
        flat: 94_000_000,
        cum: 94_000_000,
        remarks: [{ kind: 'call', text: 'stays a call of `fib`: the function calls itself', source: 'fib(n - 1)', functions: ['fib'] }],
      },
      { file: 'busy.to', line: 23, flat: 2_000_000, cum: 141_000_000, remarks: [] },
    ],
    no_remarks: null,
  });
  const hot = hotLines(shown);
  assert.equal(hot.lines.length, 2);
  assert.deepEqual(hot.lines[0].said, ['`fib(n - 1)` stays a call of `fib`: the function calls itself (in fib)']);
  assert.equal(hot.noRemarks, undefined);
  assert.equal(share(139_000_000, 139_000_000, 139_000_000, 'count'), '🔥 100.0% (139M)');
  assert.equal(share(hot.lines[0].flat, hot.lines[0].cum, hot.total, hot.unit), '🔥 64.4% (94ms)');
  assert.equal(share(hot.lines[1].flat, hot.lines[1].cum, hot.total, hot.unit), '🔥 1.4% (2ms), 96.6% with what it calls');
  assert.equal(share(100, 100, hot.total, hot.unit), undefined);
  assert.equal(share(3 << 20, 3 << 20, 4 << 20, 'bytes'), '🔥 75.0% (3.0MiB)');
  assert.throws(() => hotLines('{"format":"tondo-error-0.1/1"}'));
  assert.throws(() => hotLines('{"format":"tondo-error-0.1/1","message":"bad.pprof is not a profile"}'), /bad.pprof is not a profile/);
  const report = testEvent(JSON.stringify({ event: 'report', report: { compiled: true, profiles: [{ test: 'p::unit::p::slow', bench: null, profile: 'target/profiles/p.unit.p.slow.cpu.pprof' }] } }));
  assert.ok(report?.event === 'report');
  assert.deepEqual(report.profiles, [{ test: 'p::unit::p::slow', bench: undefined, file: 'target/profiles/p.unit.p.slow.cpu.pprof' }]);
});

test('a reload says whether the program runs the new code, or why not', () => {
  const applied = reloadShown(reloaded('{"format":"tondo-reload-0.1/1","ok":true,"changed":["main","reply"],"added":[],"moves":2,"stays":[],"converted":[]}'));
  assert.equal(applied.state, 'applied');
  assert.equal(applied.text, 'applied main, reply');
  assert.deepEqual(applied.details, ['Changed: main, reply.', 'Frames on the old code move to the new at their next statement.']);
  const partly = reloadShown({ changed: ['a', 'b'], added: ['c'], stays: ['frames of `a` finish on the old code: its parameters or result changed'] });
  assert.equal(partly.state, 'partly');
  assert.equal(partly.text, 'applied 3 functions, but some frames keep the old code');
  assert.equal(reloadShown({ changed: [], added: [], moves: 0, stays: [], converted: [] }).state, 'same');
  const restart = reloadShown(
    reloaded('{"format":"tondo-reload-0.1/1","ok":false,"message":"not reloaded: `Mode` changed what it is made of: start the program again","restart":true}'),
  );
  assert.equal(restart.state, 'restart');
  assert.deepEqual(restart.details, ['`Mode` changed what it is made of: start the program again']);
  const errors = reloadShown({ message: "error[E1001]: ...\nnot reloaded: the program goes on as it was", restart: false });
  assert.equal(errors.state, 'errors');
  assert.throws(() => reloaded('{"format":"tondo-error-0.1/1","ok":false,"message":"no program 42 runs"}'), /no program 42 runs/);
});

test('a call of testing.fuzz says what it searched and the input it failed with', () => {
  const end = testEvent(
    JSON.stringify({
      event: 'end',
      id: 'p::unit::p::parses',
      status: 'failed-panic',
      fuzz: [
        {
          name: 'parse',
          inputs: 480122,
          search: { elapsed_ms: 12034, corpus: 312, coverage: { reached: 186, total: 214 } },
          input: {
            json: '"[[[["',
            file: 'fuzz/unit/p/parses/parse/3f2a9c4e81d07b55.json',
            seed: null,
            reduced_from: 214,
            reduction_timed_out: true,
          },
        },
      ],
    }),
  );
  assert.ok(end?.event === 'end');
  const [call] = end.outcome.fuzz;
  assert.deepEqual(call.input, {
    json: '"[[[["',
    file: 'fuzz/unit/p/parses/parse/3f2a9c4e81d07b55.json',
    seed: undefined,
    reducedFrom: 214,
    reductionTimedOut: true,
  });
  assert.equal(call.search?.corpus, 312);
  const progress = testEvent('{"event":"fuzz","id":"p::unit::p::parses","name":"parse","inputs":1700000,"elapsed_ms":42000,"corpus":312,"coverage":{"reached":87,"total":100},"new_ms":3000}');
  assert.ok(progress?.event === 'fuzz');
  assert.equal(searchLine(progress.name, progress.search), 'parse  0:42  1.7M inputs  40k/s  corpus 312  coverage 87%');
  assert.equal(kindMark({ fuzz: true }), '🔎 fuzz');
  assert.equal(kindMark({ bench: true }), '⏱ benchmark');
  assert.equal(kindMark({}), '');
  assert.equal(kindMark({ bench: true, system: 'macOS' }), 'runs on macOS');
});

test('a file of a system has its badge, and a target its system', () => {
  assert.deepEqual(systemBadge('/w/app/src/watch_linux.to'), { badge: 'L', tooltip: 'Linux only: tondo checks it, and builds it for Linux' });
  assert.equal(systemBadge('/w/app/src/watch_macos_test.to')?.badge, 'M');
  assert.equal(systemBadge('/w/app/src/signals_unix.to')?.badge, 'LM');
  assert.equal(systemBadge('/w/app/src/crc_arm64.to')?.badge, 'A');
  assert.equal(systemBadge('/w/app/src/crc_x64_test.to')?.badge, 'X');
  assert.deepEqual(systemBadge('/w/app/src/poll_linux_arm64.to'), {
    badge: 'La',
    tooltip: 'Linux on arm64 only: tondo checks it, and builds it for Linux on arm64',
  });
  assert.equal(systemBadge('/w/app/src/poll_unix_x64_test.to')?.badge, 'Ux');
  assert.equal(systemBadge('/w/app/src/poll.to'), undefined);
  assert.equal(systemBadge('/w/app/src/linux.to'), undefined);
  assert.equal(systemBadge('/w/app/src/main.to'), undefined);
  assert.equal(systemOfTarget('aarch64-macos'), 'macOS');
  assert.equal(systemOfTarget('x86_64-linux-gnu'), 'Linux');
});

test("a value's table holds its parts, which its page's script reads and no value can end", () => {
  const table = {
    columns: ['name', 'age'],
    rows: [{ name: '[0]', cells: { name: '"</script><b>Ada"', age: '36' } }],
    start: 0,
    total: 1,
    stop: 3,
  };
  const html = tableHtml('users', table, 'n0nce');
  assert.ok(html.includes("script-src 'nonce-n0nce'"));
  assert.ok(html.includes('<script nonce="n0nce">'));
  assert.ok(!html.includes('</script><b>'));
  const data = /const table = (.*);\n/.exec(html)?.[1] ?? '';
  assert.deepEqual(JSON.parse(data), { title: 'users', ...table });
});

test('the tasks show as a graph, each pointing at the tasks that hold what it waits for', () => {
  const graph = mermaid([
    { task: 1, at: '/w/app/main.to:12 in main', why: 'breakpoint 1' },
    { task: 3, at: '/w/app/main.to:30 in worker', why: 'waits', for: 'a std.sync lock task 2 holds, taken at main.to:20', on: [2] },
    { task: 2, at: '/w/app/main.to:21 in "quoted"', why: 'held' },
  ]);
  assert.equal(
    graph,
    [
      'flowchart LR',
      '  t1["task 1<br/>main.to:12 in main<br/>breakpoint 1"]',
      '  t3["task 3<br/>main.to:30 in worker<br/>waits for a std.sync lock task 2 holds, taken at main.to:20"]',
      '  t2["task 2<br/>main.to:21 in #quot;quoted#quot;<br/>held"]',
      '  t3 -->|waits for| t2',
      '',
    ].join('\n'),
  );
});

test("a value's timeline holds its changes, which its page's script reads and no value can end", () => {
  const timeline = {
    changes: [
      { value: '0', at: 'main.to:4 in main', tick: 3 },
      { value: '"</script><b>"', at: 'main.to:6 in main', tick: 9 },
    ],
    tick: 12,
    checkpoints: [5],
  };
  const html = timelineHtml('total', timeline, 'n0nce');
  assert.ok(html.includes("script-src 'nonce-n0nce'"));
  assert.ok(!html.includes('</script><b>'));
  const data = /const timeline = (.*);\n/.exec(html)?.[1] ?? '';
  assert.deepEqual(JSON.parse(data), { title: 'total', ...timeline });
});

test("a value's origins show as a list under the line that gave it, each cause under what it explains", () => {
  const markdown = originsMarkdown('total', {
    why: '`total` became 15 on this line',
    at: 'rolled.to:9 in main',
    causes: [
      { name: 'total', value: '12', at: 'rolled.to:9 in main', causes: [{ name: 'roll', value: '3', at: 'rolled.to:8 in main', above: true }] },
      { name: 'roll', value: '3', at: 'rolled.to:8 in main' },
      { name: 'dice', unknown: '`dice` goes on past what is shown of it' },
      { name: 'dice', unknown: '`dice` goes on past what is shown of it', above: true },
    ],
  });
  assert.equal(
    markdown,
    [
      '# Where total comes from',
      '',
      '`total` became 15 on this line, at `rolled.to:9 in main`',
      '',
      '- `total` was `12`, from `rolled.to:9 in main`',
      '  - `roll` was `3`, from `rolled.to:8 in main`, as above',
      '- `roll` was `3`, from `rolled.to:8 in main`',
      '- `dice` goes on past what is shown of it',
      '- `dice` is not known, as above',
      '',
    ].join('\n'),
  );
});

test('two recordings show where they part, what differs and where it came from', () => {
  const markdown = comparedMarkdown(
    {
      parted: true,
      task: 1,
      after: 'flaky.to:12 in main',
      first: { at: 'flaky.to:15 in main', tick: 83 },
      second: { at: 'flaky.to:13 in main', tick: 83 },
      bindings: [
        { frame: 'task 1, main (0 from the bottom)', name: 'sum', before: '6', after: '18', read: true },
        { frame: 'task 1, main (0 from the bottom)', name: 'began', before: '1', after: '2', read: false },
        { frame: 'task 1, main (0 from the bottom)', name: 'held', before: '[0, <more>', after: '[0, <more>', past: true, read: false },
      ],
      origins: [
        {
          name: 'sum',
          why: 'rate * 6',
          at: 'flaky.to:7 in total',
          causes: [{ name: 'rate', value: '3', at: 'flaky.to:6 in total', causes: [{ name: 'dice', value: 'a', at: 'flaky.to:5 in total' }] }],
        },
      ],
    },
    'good',
    'bad',
  );
  assert.equal(
    markdown,
    [
      '# good and bad part in task 1',
      '',
      'After `flaky.to:12 in main`:',
      '',
      '- good goes on at `flaky.to:15 in main` (probe 83)',
      '- bad goes on at `flaky.to:13 in main` (probe 83)',
      '',
      '## What that line reads differs',
      '',
      '- `sum`: `6` → `18`',
      '',
      '## What also differs, which that line does not read',
      '',
      '- `began`: `1` → `2`',
      '- `held` changed past the start that is shown of it, `[0, <more>`',
      '',
      '## Where the `sum` of bad came from',
      '',
      'rate * 6, at `flaky.to:7 in total`',
      '',
      '- `rate` was `3`, from `flaky.to:6 in total`',
      '  - `dice` was `a`, from `flaky.to:5 in total`',
      '',
    ].join('\n'),
  );
  assert.equal(comparedMarkdown({ parted: false }, 'a', 'b'), '# a and b\n\nThe two runs went through the same lines.\n');
});

test('what changed between two moments shows frame by frame, then the tasks and the memory', () => {
  const markdown = diffMarkdown({
    from: 11,
    to: 47,
    bindings: [
      { frame: 'task 1, main (0 from the bottom)', name: 'total', before: '0', after: '47' },
      { frame: 'task 1, main (0 from the bottom)', name: 'got', before: null, after: '28' },
      { frame: 'task 1, main (0 from the bottom)', name: 'held', before: '[0, <more>', after: '[0, <more>', past: true },
      { frame: 'task 1, main (0 from the bottom)', name: 'deep', before: 'Link(<more>)', after: 'Link(<more>)', unknown: true },
    ],
    started: [{ task: 3, at: '', why: 'not begun: it waits for a worker' }],
    ended: [{ task: 2, at: 'chan.to:7 in produce', why: 'waits' }],
    memory: [{ at: 'chan.to:20 in main', objects: -3, bytes: -336 }],
  });
  assert.equal(
    markdown,
    [
      '# From probe 11 to probe 47',
      '',
      '## task 1, main (0 from the bottom)',
      '',
      '- `total`: `0` → `47`',
      '- `got`: `nothing` → `28`',
      '- `held` changed past the start that is shown of it, `[0, <more>`',
      '- `deep` may have changed past what is shown of it, `Link(<more>)`',
      '',
      '## Tasks and memory',
      '',
      '- task 3 spawned, not begun: it waits for a worker',
      '- task 2 ended, last at `chan.to:7 in produce`',
      '- memory made at `chan.to:20 in main`: -3 objects, -336 bytes',
      '',
    ].join('\n'),
  );
});

test('a launch with `last` runs the program recorded, with its arguments after it', () => {
  assert.deepEqual(recordedRun({ program: 'app.to', last: '5m' }), [
    'run', '--record', '.tondo/recording', '--last', '5m', 'app.to', '--',
  ]);
  assert.deepEqual(recordedRun({ program: '.', last: '1h', hold: '2h', recording: 'rec', args: ['a', 3] }), [
    'run', '--record', 'rec', '--last', '1h', '--hold', '2h', '.', '--', 'a', '3',
  ]);
});

test('a dump report in a webview runs its own script only, and says what is clicked', () => {
  const page = dumpPage('<html><head><title>t</title></head><body><a data-file="a.to" data-line="3">a.to:3</a></body></html>', 'n1');
  assert.match(page, /<head><meta http-equiv="Content-Security-Policy" content="default-src 'none'.*script-src 'nonce-n1'/);
  assert.match(page, /<script nonce="n1">[\s\S]*postMessage\(\{ file: link\.dataset\.file[\s\S]*<\/script><\/body>/);
});

test('a logpoint asks for its text and condition only when they are given', () => {
  assert.deepEqual(logpointArgs('7', 'a.to:3', '', 'n > 1', 1, 'd.json'), ['logpoint', '7', 'a.to:3', '--if', 'n > 1', '--dump', 'd.json', '--max', '1']);
  assert.deepEqual(logpointArgs('12', 'src/a.to:3', '', '', 100), ['logpoint', '12', 'src/a.to:3', '--max', '100']);
  assert.deepEqual(logpointArgs('12', 'a.to:3', 'at {x}', 'x > 1', 5), [
    'logpoint', '12', 'a.to:3', 'at {x}', '--if', 'x > 1', '--max', '5',
  ]);
});

test('the failures of dumps go to the lines of the program', () => {
  const marks = failureMarks([
    { count: 3, at: 'src/main.to:12 in main', message: 'panic[P0008]: boom', first_commit: 'abcdef0123456789' },
    { count: 1, at: 'src/a.to:2 in f', message: null },
    { count: 2, at: '<std>/http.to:9 in serve', message: 'in the library' },
    { count: 2, at: null },
  ]);
  assert.deepEqual(marks, [
    { file: 'src/main.to', line: 12, text: 'Fell here 3 times, first at abcdef0123: panic[P0008]: boom' },
    { file: 'src/a.to', line: 2, text: 'Fell here once: ' },
  ]);
  const was = { name: 'm.f', was: 'pub fn f()', file: 'a.to', line: 3 };
  const why = ['`C` no longer has `==`', '`C` has `Send` now'];
  assert.deepEqual(apiMarks([{ ...was, breaks: true, why }])[0].text, `\`m.f\` was \`pub fn f()\`: this breaks who uses it\n${why.join('\n')}`);
  assert.deepEqual(apiMarks([{ ...was, breaks: true }, { ...was, breaks: false }, { ...was, breaks: true, targets: 'macOS' }]), [
    { file: 'a.to', line: 3, text: '`m.f` was `pub fn f()`: this breaks who uses it', breaks: true },
    { file: 'a.to', line: 3, text: '`m.f` was `pub fn f()`: who uses it still compiles', breaks: false },
    { file: 'a.to', line: 3, text: '`m.f` was `pub fn f()` on macOS: this breaks who uses it', breaks: true },
  ]);
  const { was: _, ...added } = was;
  assert.deepEqual(apiMarks([{ ...added, breaks: true, why: ['two traits'] }]), [
    { file: 'a.to', line: 3, text: '`m.f` is new: this breaks who uses it\ntwo traits', breaks: true },
  ]);
  assert.equal(apiSummary(1, [{ name: 'm.g' }, { name: 'm.h' }], ''), '1 declarations changed. Removed: m.g, m.h.');
  assert.equal(
    apiSummary(0, [], 'the dependency `units` is not as it was\n'),
    '0 declarations changed. Nothing was removed.\nthe dependency `units` is not as it was',
  );
  const orders = failureMarks([
    { count: 1, at: null, lock_orders: ['locks taken in orders that can deadlock: here a.to:3 then b.to:9, and elsewhere <std>/x.to:1 then a.to:7'] },
  ]);
  assert.deepEqual(orders.map((mark) => `${mark.file}:${mark.line}`), ['a.to:3', 'b.to:9', 'a.to:7']);
});

test('a request and its steps as rows of the view', () => {
  const steps = [
    { ms: 0, task: 3, what: 'took', at: null },
    { ms: 1, task: 3, what: 'spawned', other: 4, at: 'api.to:12 in main' },
    { ms: 30, task: 4, what: 'waited', on: 'a lock', took_ms: 29, at: 'src/a.to:5 in fetch' },
  ];
  const request = { id: 1, method: 'GET', path: '/slow', ms: 35, task: 3, steps };
  assert.deepEqual(requestRow(request), { label: 'GET /slow', description: '35 ms, 2 tasks' });
  assert.equal(requestRow({ ...request, flying: true }).description, 'for 35 ms, in flight, 2 tasks');
  assert.equal(stepRow(steps[1]).label, '1 ms  task 3 starts task 4');
  assert.deepEqual(stepRow(steps[2]).place, { file: 'src/a.to', line: 5 });
  assert.equal(stepRow(steps[0]).place, undefined);
});

test('the write a warning of a test points at', () => {
  const warning = 'task 3 read a value at src/a.to:6 in bump and wrote it at src/a.to:7 in bump, and task 2 had written it';
  assert.deepEqual(warningPlace(warning), { file: 'src/a.to', line: 7 });
  assert.equal(warningPlace('other'), undefined);
});

test('a reload says what ran again', () => {
  const shown = reloadShown({ changed: ['main'], moves: 2, again: ['`limit` at line 4 runs again'] });
  assert.ok(shown.details.includes('`limit` at line 4 runs again'));
});

test('what a line left is what it names', () => {
  const bindings = [{ name: 'total', value: '12' }, { name: 'other', value: '1' }];
  assert.equal(lineValues(bindings, 'let total = price * 2'), 'total = 12');
  assert.equal(lineValues(bindings, 'console.println("x")'), '');
});

test('where a held panic is, and a live value on hover', () => {
  assert.deepEqual(heldPlace({ task: 1, at: 'src/a.to:5 in share', message: 'm' }), { file: 'src/a.to', line: 5 });
  const lines = { '3': [{ name: 'n', value: '1' }], '9': [{ name: 'n', value: '2' }] };
  assert.equal(liveHover(lines, 'n', 8), 'n = 2');
  assert.equal(liveHover(lines, 'other', 8), undefined);
});

test('what a session refused for not being live', () => {
  const refused = 'the program is not a live build: build it with --live: a call runs in a live build';
  assert.equal(needsLive({ type: 'response', success: false, message: refused }), true);
  assert.equal(needsLive({ type: 'response', success: false, message: 'no method `push`' }), false);
  assert.equal(needsLive({ type: 'response', success: true, message: refused }), false);
});

test('reads what the API search found and what nothing reaches', () => {
  const found = JSON.stringify({ matches: [{ name: 'table', module: 'std.cli', doc: 'A table.' }, { name: 'x', module: 'y' }] });
  assert.deepEqual(apiMatches(found), [
    { label: 'table', description: 'std.cli', detail: 'A table.' },
    { label: 'x', description: 'y', detail: '' },
  ]);
  const unreached = JSON.stringify({ unreached: [{ file: 'src/main.to', line: 11, name: 'nobody' }] });
  assert.deepEqual(unreachedMarks(unreached), [{ file: 'src/main.to', line: 11, text: 'nothing reaches `nobody`' }]);
});

test('writes command lines', () => {
  assert.deepEqual(dependencyArgs('net', 'git', 'https://x/y', '/p'), ['add', 'net', '--git', 'https://x/y', '--project', '/p']);
  assert.deepEqual(splitArgs('test --filter "a b"  --jobs 4'), ['test', '--filter', 'a b', '--jobs', '4']);
  assert.deepEqual(splitArgs("run 'x y'"), ['run', 'x y']);
  assert.deepEqual(splitArgs('   '), []);
});

test('marks what the layout of a project means', () => {
  assert.equal(layoutBadge('/w/app/src/internal')?.badge, 'In');
  assert.equal(layoutBadge('/w/app/src/models/internal')?.badge, 'In');
  assert.equal(layoutBadge('/w/app/src/main_test.to')?.badge, 'T');
  assert.equal(layoutBadge('/w/app/src/main.to'), undefined);
  assert.equal(layoutBadge('/w/internal'), undefined);
  assert.equal(internalModule('app.internal.pricing'), true);
  assert.equal(internalModule('internal.models'), false);
});

test("keeps of a build's options those a debug build takes", () => {
  const flags = ['--target', 'aarch64-linux', '--link', 'z', '--strip', '--static', '--link'];
  assert.deepEqual(debugFlags(flags), ['--link', 'z', '--static']);
});

test('the orders of a test, and the one it failed in', () => {
  const report = (orders: unknown) => JSON.stringify({ tests: [{ attempts: [{ orders }] }] });
  assert.deepEqual(exploredOrders(report({ tried: 4, complete: true, failed_at: null })), {
    tried: 4,
    complete: true,
    failedAt: undefined,
  });
  assert.equal(exploredOrders(report({ tried: 2, complete: false, failed_at: 'at:0.1' }))?.failedAt, 'at:0.1');
  assert.equal(exploredOrders(report(null)), undefined);
  assert.equal(exploredOrders('not json'), undefined);
});

test('what broke in a model, as a table of its steps', () => {
  const visit = (step: string, state: string) => ({ step, state });
  const model = {
    kind: 'check',
    broken: { what: '`safe` does not hold', path: [visit('', 'Door { open: false }'), visit('open', 'Door { open: true }')], loop: [] },
  };
  const table = modelSteps(model) ?? '';
  assert.match(table, /\*\*`safe` does not hold\*\*/);
  assert.match(table, /\| start \| `Door \{ open: false \}` \|/);
  assert.match(table, /\| open \| `Door \{ open: true \}` \|/);
  assert.equal(modelSteps({ kind: 'check', broken: null }), undefined);
});

test('what a release build makes of each line, and what costs at its end', () => {
  const told = JSON.stringify({
    format: 'tondo-optimizations-0.1/1',
    ok: true,
    optimizations: [
      { file: 'src/main.to', line: 6, column: 9, kind: 'checked', text: 'keeps its overflow check, in a loop', source: 'total += values[i]', functions: ['main', 'sum'] },
      { file: 'src/main.to', line: 6, column: 18, kind: 'unchecked', text: 'stays within its array: no bounds check', source: 'values[i]', functions: ['main', 'sum'] },
      { file: 'src/main.to', line: 9, column: 5, kind: 'inlined', text: 'is inlined: the body of `sum` is copied here', source: 'sum(values)', functions: ['main'] },
      { file: 'src/main.to', line: 12, column: 21, kind: 'heap', text: 'is made on the heap: a task takes it', source: '"{n}"', functions: ['main'] },
      { file: 'src/main.to', line: 12, column: 30, kind: 'call', text: 'stays a call of `fib`: the function calls itself', source: 'fib(n)', functions: ['main'] },
    ],
  });
  const lines = optimizedLines(told, '/work/app');
  assert.deepEqual(
    lines.map(({ file, line, end }) => [file, line, end]),
    [
      ['/work/app/src/main.to', 6, 'keeps a check'],
      ['/work/app/src/main.to', 9, ''],
      ['/work/app/src/main.to', 12, 'allocates, a call stays'],
    ],
  );
  assert.deepEqual(lines[0].said, [
    '`total += values[i]` keeps its overflow check, in a loop (in main, sum)',
    '`values[i]` stays within its array: no bounds check (in main, sum)',
  ]);
  assert.throws(() => optimizedLines('{"format":"tondo-check-0.1/1"}', '/work/app'));
});
