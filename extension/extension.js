'use strict';
// Notiq editor bridge: tells Notiq what you are looking at and applies the edits Nova sends back.
const vscode = require('vscode');
const http = require('http');
const fs = require('fs');
const path = require('path');
const os = require('os');

const PORT = Number(process.env.NOTIQ_PORT) || 47823; // NOTIQ_PORT only exists for test/protocol-test.js
const DIR = path.join(process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming'), 'Notiq');
// hook-token is the agreed name; claude-code-hook-token is what earlier Notiq builds write.
const TOKEN_FILES = ['hook-token', 'claude-code-hook-token'];
const NOT_FOUND = "The text to change wasn't found exactly once.";
// One id per window (each window runs its own extension host): Notiq hands an edit only to the window it was
// proposed from. Made here because vscode.env.sessionId is one shared placeholder when telemetry is off.
const WINDOW = require('crypto').randomUUID();

let item, highlight, connected;
let polling = false, disposed = false;
let stateTimer, retryTimer, heartbeat, unhighlight, unhighlightTimer;
const live = new Set();

// Read fresh for every request (a 48-byte file, a few requests a minute), so a new token or a 401/403 heals on the next try.
function token() {
  for (const name of TOKEN_FILES) {
    try { return fs.readFileSync(path.join(DIR, name), 'utf8').trim(); } catch (_) { /* try the next name */ }
  }
  return '';
}

function request(method, route, body, timeout) {
  return new Promise((resolve, reject) => {
    const data = body ? JSON.stringify(body) : '';
    const req = http.request({
      host: '127.0.0.1', port: PORT, method, path: route, agent: false, timeout,
      // Content-Length, never chunked: Notiq's server drops chunked bodies.
      headers: { 'X-Notiq-Token': token(), 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(data) },
    }, res => {
      const chunks = [];
      res.on('data', c => chunks.push(c));
      res.on('end', () => {
        if (res.statusCode !== 200) return reject(new Error('HTTP ' + res.statusCode));
        try { resolve(JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}')); } catch (e) { reject(e); }
      });
      res.on('error', reject);
      res.on('close', () => reject(new Error('Connection closed.'))); // no-op after resolve
    });
    live.add(req);
    req.on('close', () => live.delete(req));
    req.on('timeout', () => req.destroy(new Error('Timed out.')));
    req.on('error', reject);
    req.end(data);
  });
}

function setConnected(v) {
  if (v === connected) return;
  connected = v;
  item.tooltip = v ? 'Connected to Notiq' : "Notiq isn't running";
  item.color = v ? undefined : new vscode.ThemeColor('disabledForeground');
  if (v) poll(); // Notiq just came back: listen for jobs now, not at the next retry
}

function appName() {
  const n = (vscode.env.appName || '').toLowerCase();
  if (n.includes('antigravity')) return 'antigravity';
  if (n.includes('visual studio code')) return 'vscode';
  return n;
}

function diagnostics() {
  const { Error: E, Warning: W } = vscode.DiagnosticSeverity;
  const errors = [], warnings = [];
  for (const [uri, list] of vscode.languages.getDiagnostics()) {
    if (uri.scheme !== 'file') continue;
    for (const d of list) {
      const bucket = d.severity === E ? errors : d.severity === W ? warnings : null;
      if (!bucket || bucket.length >= 20) continue;
      bucket.push({ file: uri.fsPath, line: d.range.start.line + 1, severity: bucket === errors ? 'error' : 'warning', message: String(d.message).slice(0, 300) });
    }
  }
  return errors.concat(warnings).slice(0, 20);
}

function state() {
  const ed = vscode.window.activeTextEditor;
  const doc = ed && ed.document;
  const folders = vscode.workspace.workspaceFolders;
  const wf = doc && vscode.workspace.getWorkspaceFolder(doc.uri); // multi-root: the active file's folder
  return {
    app: appName(),
    window: WINDOW,
    focused: vscode.window.state.focused, // Notiq keeps the state of the window you were in last
    workspace: wf ? wf.uri.fsPath : folders && folders.length ? folders[0].uri.fsPath : '',
    file: doc && doc.uri.scheme === 'file' ? doc.uri.fsPath : '',
    language: doc ? doc.languageId : '',
    line: ed ? ed.selection.active.line + 1 : 0,
    selection: ed ? doc.getText(ed.selection).slice(0, 2000) : '',
    diagnostics: diagnostics(),
  };
}

// Every window posts; Notiq only lets a background window replace the state of the window you were in last
// once that window has gone quiet (closed).
function sendState() {
  clearTimeout(stateTimer);
  if (disposed) return;
  request('POST', '/notiq-editor/state', state(), 5000).then(() => setConnected(true), () => setConnected(false));
}

function scheduleState() {
  clearTimeout(stateTimer);
  stateTimer = setTimeout(sendState, 800);
}

function retry() {
  sendState();
  poll();
}

async function poll() {
  clearTimeout(retryTimer);
  if (polling || disposed) return;
  polling = true;
  const started = Date.now();
  let next = retry, delay = 10000;
  try {
    const { jobs } = await request('GET', '/notiq-editor/jobs?wait=25&w=' + WINDOW, null, 35000);
    setConnected(true);
    for (const job of Array.isArray(jobs) ? jobs : []) await runJob(job);
    next = poll;
    delay = Math.max(0, 1000 - (Date.now() - started)); // never spin if Notiq answers without waiting
  } catch (_) {
    setConnected(false); // quiet: no popups for connection trouble, just retry in 10 s
  }
  polling = false;
  if (!disposed) retryTimer = setTimeout(next, delay);
}

async function runJob(job) {
  const id = job && job.id;
  let result;
  try {
    if (!job || job.kind !== 'edit') throw new Error('Unknown job kind.');
    await applyEdit(job);
    vscode.window.setStatusBarMessage(`Nova changed ${path.basename(job.file)}${job.why ? ': ' + job.why : ''}`, 5000);
    result = { id, ok: true };
  } catch (e) {
    result = { id, ok: false, error: (e && e.message) || String(e) };
  }
  await request('POST', '/notiq-editor/result', result, 5000).catch(() => {});
}

async function applyEdit({ file, find, replace }) {
  if (typeof file !== 'string' || !path.isAbsolute(file) || typeof find !== 'string' || !find || typeof replace !== 'string') {
    throw new Error('The edit request was incomplete.');
  }
  const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(file));
  const editor = await vscode.window.showTextDocument(doc, { preview: false });
  // Nova may send \n for a CRLF file; match and insert using the document's own line endings.
  const eol = doc.eol === vscode.EndOfLine.CRLF ? '\r\n' : '\n';
  const [from, to] = [find, replace].map(s => s.replace(/\r?\n/g, eol));
  const text = doc.getText();
  const at = text.indexOf(from);
  if (at < 0 || text.indexOf(from, at + 1) >= 0) throw new Error(NOT_FOUND);
  const range = new vscode.Range(doc.positionAt(at), doc.positionAt(at + from.length));
  editor.selection = new vscode.Selection(range.start, range.end);
  editor.revealRange(range, vscode.TextEditorRevealType.InCenterIfOutsideViewport);
  const wasDirty = doc.isDirty; // your own unsaved changes stay unsaved: save only a file that was clean
  const edit = new vscode.WorkspaceEdit();
  edit.replace(doc.uri, range, to);
  if (!(await vscode.workspace.applyEdit(edit))) throw new Error("The editor didn't accept the change.");
  flash(editor, new vscode.Range(range.start, doc.positionAt(at + to.length)));
  if (!wasDirty && !(await doc.save())) throw new Error('The change was made but the file could not be saved.');
}

function flash(editor, range) {
  if (unhighlight) unhighlight();
  editor.setDecorations(highlight, [range]);
  unhighlight = () => {
    clearTimeout(unhighlightTimer);
    unhighlight = null;
    try { editor.setDecorations(highlight, []); } catch (_) { /* editor already closed */ }
  };
  unhighlightTimer = setTimeout(unhighlight, 2000);
}

function activate(context) {
  item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 100);
  item.text = '$(eye) Nova';
  item.command = 'notiq.reconnect';
  setConnected(false);
  item.show();
  highlight = vscode.window.createTextEditorDecorationType({ backgroundColor: 'rgba(60, 200, 110, 0.28)' });
  context.subscriptions.push(
    item,
    highlight,
    vscode.commands.registerCommand('notiq.reconnect', retry),
    vscode.window.onDidChangeActiveTextEditor(scheduleState),
    vscode.window.onDidChangeTextEditorSelection(scheduleState),
    vscode.languages.onDidChangeDiagnostics(scheduleState),
    vscode.workspace.onDidChangeWorkspaceFolders(scheduleState),
    vscode.window.onDidChangeWindowState(s => { if (s.focused) scheduleState(); }), // the window you switch to takes over
  );
  heartbeat = setInterval(sendState, 30000);
  retry();
}

function deactivate() {
  disposed = true;
  clearTimeout(stateTimer);
  clearTimeout(retryTimer);
  clearTimeout(unhighlightTimer);
  clearInterval(heartbeat);
  for (const req of live) req.destroy();
}

module.exports = { activate, deactivate };
