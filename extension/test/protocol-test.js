'use strict';
// Runs extension.js against a fake Notiq server and a tiny vscode stub, then checks what went over the wire.
// Usage: node extension/test/protocol-test.js   (no dependencies; exits 0 on success)
const assert = require('assert');
const fs = require('fs');
const http = require('http');
const os = require('os');
const path = require('path');
const Module = require('module');

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'notiq-editor-test-'));
process.env.APPDATA = tmp;
fs.mkdirSync(path.join(tmp, 'Notiq'));
fs.writeFileSync(path.join(tmp, 'Notiq', 'hook-token'), '  test-token\r\n');
const sample = path.join(tmp, 'sample.js');
fs.writeFileSync(sample, 'const a = 1;\r\nconst b = 2;\r\n'); // CRLF on disk, LF in the job: checks EOL matching

// --- vscode stub: just enough surface for extension.js. Positions carry their offset. ---
class Range { constructor(start, end) { this.start = start; this.end = end; } }
class Selection extends Range { constructor(anchor, active) { super(anchor, active); this.anchor = anchor; this.active = active; } }
const docs = new Map();
function getDoc(file) {
  if (docs.has(file)) return docs.get(file);
  let text = fs.readFileSync(file, 'utf8');
  const doc = {
    uri: { scheme: 'file', fsPath: file },
    languageId: 'javascript',
    eol: text.includes('\r\n') ? 2 : 1,
    getText: r => (r ? text.slice(r.start.offset, r.end.offset) : text),
    positionAt: o => ({ offset: o, line: text.slice(0, o).split('\n').length - 1 }),
    save: async () => { fs.writeFileSync(file, text); return true; },
    replace: (r, s) => { text = text.slice(0, r.start.offset) + s + text.slice(r.end.offset); },
  };
  docs.set(file, doc);
  return doc;
}
const makeEditor = doc => ({ document: doc, selection: null, revealRange() {}, setDecorations() {} });
const active = makeEditor(getDoc(sample));
active.selection = new Selection(active.document.positionAt(6), active.document.positionAt(11)); // "a = 1"
const noop = () => ({ dispose() {} });
const item = {};
const statusMessages = [];
const vscode = {
  StatusBarAlignment: { Left: 1, Right: 2 },
  DiagnosticSeverity: { Error: 0, Warning: 1, Information: 2, Hint: 3 },
  EndOfLine: { LF: 1, CRLF: 2 },
  TextEditorRevealType: { InCenterIfOutsideViewport: 2 },
  ThemeColor: class { constructor(id) { this.id = id; } },
  Range,
  Selection,
  Uri: { file: f => ({ scheme: 'file', fsPath: f }) },
  WorkspaceEdit: class { replace(uri, range, text) { this.op = { uri, range, text }; } },
  env: { appName: 'Visual Studio Code', sessionId: 'someValue.sessionId' }, // the shared placeholder when telemetry is off
  commands: { registerCommand: noop },
  languages: {
    onDidChangeDiagnostics: noop,
    getDiagnostics: () => [
      [{ scheme: 'file', fsPath: sample }, [
        { severity: 1, range: { start: { line: 4 } }, message: 'unused variable' },
        { severity: 0, range: { start: { line: 1 } }, message: 'x'.repeat(400) },
        { severity: 2, range: { start: { line: 0 } }, message: 'info is dropped' },
      ]],
      [{ scheme: 'untitled', fsPath: 'Untitled-1' }, [{ severity: 0, range: { start: { line: 0 } }, message: 'non-file is dropped' }]],
    ],
  },
  workspace: {
    workspaceFolders: [{ uri: { fsPath: path.join(tmp, 'other') } }, { uri: { fsPath: tmp } }], // multi-root: the active file is in the 2nd
    getWorkspaceFolder: uri => vscode.workspace.workspaceFolders.find(f => uri.fsPath.startsWith(f.uri.fsPath + path.sep)),
    onDidChangeWorkspaceFolders: noop,
    openTextDocument: async uri => getDoc(uri.fsPath),
    applyEdit: async e => { docs.get(e.op.uri.fsPath).replace(e.op.range, e.op.text); return true; },
  },
  window: {
    activeTextEditor: active,
    state: { focused: true },
    createStatusBarItem: () => Object.assign(item, { show() {}, dispose() {} }),
    createTextEditorDecorationType: () => ({ dispose() {} }),
    onDidChangeActiveTextEditor: noop,
    onDidChangeTextEditorSelection: noop,
    onDidChangeWindowState: noop,
    showTextDocument: async doc => makeEditor(doc),
    setStatusBarMessage: text => { statusMessages.push(text); return { dispose() {} }; },
  },
};
const load = Module._load;
Module._load = function (request, ...rest) { return request === 'vscode' ? vscode : load.call(this, request, ...rest); };

// --- fake Notiq ---
const jobs = [
  { id: 'j1', kind: 'edit', file: sample, find: 'const a = 1;\nconst b = 2;', replace: 'const a = 10;\nconst b = 20;', why: 'bump values' },
  { id: 'j2', kind: 'edit', file: sample, find: 'nope', replace: 'x', why: 'missing' },
  { id: 'j3', kind: 'edit', file: sample, find: 'const', replace: 'let', why: 'ambiguous' },
];
const seen = { states: [], results: [], tokens: new Set(), chunked: false, polls: 0, pollWindows: new Set(), other: [] };
let finish;
const finished = new Promise(r => (finish = r));
const server = http.createServer((req, res) => {
  let body = '';
  req.on('data', c => (body += c));
  req.on('end', () => {
    seen.tokens.add(req.headers['x-notiq-token']);
    if (req.headers['transfer-encoding']) seen.chunked = true;
    const reply = obj => { res.writeHead(200, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(obj)); };
    const route = `${req.method} ${req.url}`;
    if (route === 'POST /notiq-editor/state') return seen.states.push(JSON.parse(body)), reply({});
    if (route.startsWith('GET /notiq-editor/jobs?wait=25&w=')) {
      seen.pollWindows.add(route.slice('GET /notiq-editor/jobs?wait=25&w='.length));
      return seen.polls++ === 0 ? reply({ jobs }) : undefined; // later polls hang like a real long-poll
    }
    if (route === 'POST /notiq-editor/result') {
      seen.results.push(JSON.parse(body));
      reply({});
      if (seen.results.length === jobs.length) finish();
      return;
    }
    seen.other.push(route);
    res.writeHead(404);
    res.end();
  });
});

server.listen(0, '127.0.0.1', async () => {
  process.env.NOTIQ_PORT = String(server.address().port);
  const ext = require('../extension.js');
  const guard = setTimeout(() => { console.error('FAIL: timed out waiting for job results', seen); process.exit(1); }, 10000);
  ext.activate({ subscriptions: [] });
  await finished;
  clearTimeout(guard);
  ext.deactivate();

  assert.deepStrictEqual([...seen.tokens], ['test-token'], 'token is the trimmed hook-token file');
  assert.strictEqual(seen.chunked, false, 'bodies use Content-Length');
  assert.deepStrictEqual(seen.other, [], 'no unexpected routes');
  const win = seen.states[0].window;
  assert.match(win, /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/, 'the window id is made per extension host, not the shared sessionId');
  assert.deepStrictEqual([...seen.pollWindows], [win], 'the poll carries the same window id as the state');
  assert.deepStrictEqual(seen.states[0], {
    app: 'vscode',
    window: win,
    focused: true,
    workspace: tmp,
    file: sample,
    language: 'javascript',
    line: 1,
    selection: 'a = 1',
    diagnostics: [
      { file: sample, line: 2, severity: 'error', message: 'x'.repeat(300) },
      { file: sample, line: 5, severity: 'warning', message: 'unused variable' },
    ],
  });
  assert.deepStrictEqual(seen.results, [
    { id: 'j1', ok: true },
    { id: 'j2', ok: false, error: "The text to change wasn't found exactly once." },
    { id: 'j3', ok: false, error: "The text to change wasn't found exactly once." },
  ]);
  assert.strictEqual(fs.readFileSync(sample, 'utf8'), 'const a = 10;\r\nconst b = 20;\r\n', 'edit saved with CRLF kept');
  assert.deepStrictEqual(statusMessages, ['Nova changed sample.js: bump values']);
  assert.strictEqual(item.text, '$(eye) Nova');
  assert.strictEqual(item.command, 'notiq.reconnect');
  assert.strictEqual(item.tooltip, 'Connected to Notiq');

  // Phase 2: Notiq not running (ECONNREFUSED) -> dimmed item, no throw, no unhandled rejection.
  await new Promise(r => server.close(r));
  process.on('unhandledRejection', e => { console.error('FAIL: unhandled rejection', e); process.exit(1); });
  delete require.cache[require.resolve('../extension.js')];
  const offline = require('../extension.js');
  offline.activate({ subscriptions: [] });
  await new Promise(r => setTimeout(r, 500));
  offline.deactivate();
  assert.strictEqual(item.tooltip, "Notiq isn't running");
  assert.strictEqual(item.color && item.color.id, 'disabledForeground');

  fs.rmSync(tmp, { recursive: true, force: true });
  // If a timer or socket survived deactivate, the process would not exit; this unref'd guard catches that.
  setTimeout(() => { console.error('FAIL: something kept running after deactivate'); process.exit(1); }, 3000).unref();
  console.log('protocol-test: all checks passed');
});
