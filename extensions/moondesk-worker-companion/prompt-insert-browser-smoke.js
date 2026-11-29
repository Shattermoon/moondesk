// Opt-in native Chromium smoke. Uses an isolated profile and a synthetic local composer,
// never a signed-in ChatGPT page. Usage: node prompt-insert-browser-smoke.js <chrome.exe>
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { spawn } = require('node:child_process');
const { once } = require('node:events');

const source = fs.readFileSync(path.join(__dirname, 'chatgpt-dom.js'), 'utf8');
const chromium = process.argv[2];
assert.ok(chromium && fs.existsSync(chromium), 'pass the path to a Chromium executable');
const STALE = 'Synthetic bootstrap <old>\nTask marker: old-uuid';
const NEXT = 'Synthetic bootstrap <new>\nTask marker: new-uuid';
const JOURNAL = 'moondesk-owned-drafts-v1';
const ACCOUNT = 'a'.repeat(64);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

const setup = `
const STALE = ${JSON.stringify(STALE)}, NEXT = ${JSON.stringify(NEXT)};
const JOURNAL = ${JSON.stringify(JOURNAL)}, ACCOUNT = ${JSON.stringify(ACCOUNT)};
let sends = 0;
const box = document.getElementById('prompt-textarea');
document.querySelector('[data-testid="send-button"]').addEventListener('click', () => sends++);
const read = () => JSON.parse(localStorage.getItem(JOURNAL) || '[]');
const save = value => localStorage.setItem(JOURNAL, JSON.stringify(value));
window.chrome.storage = { local: { async get(key) { return { [key]: read() }; } } };
window.chrome.runtime = { async sendMessage(message) {
  const records = read().filter(entry => message.type === 'MOONDESK_REVOKE_DRAFT_ROUTE'
    ? entry.scope.slice(65) !== message.route
    : entry.scope !== message.scope || entry.digest !== message.digest);
  if (message.type === 'MOONDESK_RECORD_OWNED_DRAFT') records.push({
    scope: message.scope, digest: message.digest, epoch: message.epoch, at: Date.now()
  });
  save(records);
  return { ok: true, result: true };
} };
const stage = new URLSearchParams(location.search).get('stage') || 'initial';
const setDraft = value => {
  box.replaceChildren(...value.split('\\n').map(line => {
    const p = document.createElement('p'); p.textContent = line; return p;
  }));
};
if (stage !== 'initial') setDraft(stage === 'foreign' ? 'User-authored text' : STALE);
if (stage === 'attachment') {
  const attachment = document.createElement('div');
  attachment.setAttribute('data-composer-attachments', '');
  attachment.append(document.createElement('span'));
  box.closest('form').prepend(attachment);
}
`;
const run = `
(async () => {
  const DOM = window.MOONDESK_CHATGPT_DOM;
  let reason;
  const options = { accountFingerprint: ACCOUNT, failure: value => { reason = value; } };
  const check = (condition, message) => { if (!condition) throw Error(message + (reason ? ': ' + reason : '')); };
  if (stage === 'initial') {
    check(await DOM.insertPrompt(STALE, options), 'initial native insertion');
    check(read().length === 1, 'initial receipt persisted');
    location.replace('/?stage=restore'); return;
  }
  if (stage === 'restore') {
    check(await DOM.insertPrompt(NEXT, options), 'native replacement after document reload');
    const result = await DOM.commitSendOnce(NEXT, 'synthetic-next');
    check(result.state === 'committed' && result.baseline.draftDisposition === 'owned_replaced' && sends === 1,
      'one accepted native click after owned draft replacement');
    location.replace('/?stage=foreign'); return;
  }
  if (stage === 'foreign') {
    check(!(await DOM.insertPrompt(NEXT, options)) && reason === 'existing_draft' &&
      box.innerText === 'User-authored text', 'foreign draft remains unchanged');
    location.replace('/?stage=attachment'); return;
  }
  if (stage === 'attachment') {
    check(!(await DOM.insertPrompt(NEXT, options)) && reason === 'composer_attachments' &&
      Boolean(document.querySelector('[data-composer-attachments]')), 'owned draft with attachment protected');
    location.replace('/?stage=useredit'); return;
  }
  check(await DOM.insertPrompt(NEXT, options), 'prepare for native user-edit simulation');
  box.focus();
  document.getSelection().selectAllChildren(box);
  check(document.execCommand('insertText', false, 'User took over'), 'native user edit');
  check((await DOM.commitSendOnce(NEXT, 'synthetic-next')).state === 'failed' &&
    box.innerText === 'User took over' && sends === 0, 'trusted native edit revoked Send');
  window.fixtureResult = { ok: true, cases: 5 };
})().catch(error => { window.fixtureResult = { ok: false, error: error.message }; });
`;

async function main() {
  const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'moondesk-draft-smoke-'));
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://localhost');
    if (url.pathname === '/dom.js') {
      res.writeHead(200, { 'Content-Type': 'application/javascript' }); res.end(source); return;
    }
    if (url.pathname !== '/') { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    res.end(`<!doctype html><meta charset="utf-8"><title>MoonDesk isolated draft smoke</title>
      <form data-chatgpt-composer>
        <div id="prompt-textarea" data-composer-markdown contenteditable="true" role="textbox"
          style="min-height: 80px; border: 1px solid black; white-space: pre-wrap"><p><br></p></div>
        <button type="button" data-testid="send-button">Send</button>
      </form>
      <script>${setup}</script><script src="/dom.js"></script><script>${run}</script>`);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const base = 'http://127.0.0.1:' + server.address().port;
  const child = spawn(chromium, [
    '--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check',
    '--disable-background-networking', '--disable-sync', '--disable-extensions',
    '--disable-breakpad', '--disable-crash-reporter',
    '--remote-debugging-address=127.0.0.1', '--remote-debugging-port=0',
    '--user-data-dir=' + profile, base + '/'
  ], { stdio: 'ignore', windowsHide: true });
  child.on('error', error => { console.error(error.message); });
  let socket;
  try {
    const deadline = Date.now() + 30000;
    let port;
    while (!port && Date.now() < deadline) {
      try { port = Number(fs.readFileSync(path.join(profile, 'DevToolsActivePort'), 'utf8').split(/\r?\n/)[0]); }
      catch { await sleep(100); }
    }
    assert.ok(port, 'isolated Chromium did not start');
    let target;
    while (!target && Date.now() < deadline) {
      const targets = await fetch('http://127.0.0.1:' + port + '/json/list').then(r => r.json());
      target = targets.find(item => item.type === 'page' && item.url.startsWith(base + '/'));
      if (!target) await sleep(100);
    }
    assert.ok(target?.webSocketDebuggerUrl, 'isolated fixture target unavailable');
    socket = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise((resolve, reject) => {
      socket.addEventListener('open', resolve, { once: true });
      socket.addEventListener('error', reject, { once: true });
    });
    let id = 0;
    const pending = new Map();
    socket.addEventListener('message', event => {
      const msg = JSON.parse(event.data);
      if (pending.has(msg.id)) {
        const resolve = pending.get(msg.id); pending.delete(msg.id); resolve(msg);
      }
    });
    const send = (method, params = {}) => new Promise(resolve => {
      const next = ++id; pending.set(next, resolve); socket.send(JSON.stringify({ id: next, method, params }));
    });
    let result;
    while (!result && Date.now() < deadline) {
      const message = await Promise.race([
        send('Runtime.evaluate', { expression: 'JSON.stringify(window.fixtureResult || null)', returnByValue: true }),
        sleep(1500).then(() => null)
      ]);
      const value = message?.result?.result?.value;
      if (typeof value === 'string') result = JSON.parse(value);
      if (!result) await sleep(100);
    }
    assert.ok(result, 'fixture did not finish');
    assert.equal(result.ok, true, result.error);
    console.log('PASS: five native Chromium fixture stages; verified owned draft replacement and one Send.');
    await Promise.race([send('Browser.close'), sleep(1000)]);
  } finally {
    socket?.close();
    if (child.exitCode === null) {
      await Promise.race([once(child, 'exit').catch(() => {}), sleep(5000)]);
    }
    if (child.exitCode === null) {
      child.kill();
      await Promise.race([once(child, 'exit').catch(() => {}), sleep(3000)]);
    }
    server.close();
    // Windows Crashpad may briefly keep a file in this exact test-owned profile
    // locked after Chromium exits. Retry only the directory we created.
    for (let attempt = 0; ; attempt++) {
      try { fs.rmSync(profile, { recursive: true, force: true }); break; }
      catch (error) {
        if (attempt >= 30 || !['EBUSY', 'EPERM', 'ENOTEMPTY'].includes(error.code)) throw error;
        await sleep(500);
      }
    }
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
