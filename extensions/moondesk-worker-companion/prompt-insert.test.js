const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { webcrypto } = require('node:crypto');

const source = fs.readFileSync(path.join(__dirname, 'chatgpt-dom.js'), 'utf8');
const start = source.indexOf('  function authoredComposerText(');
const end = source.indexOf('  function context()', start);
assert.ok(start >= 0 && end > start);
const ACCOUNT = 'a'.repeat(64);
const KEY = 'moondesk-owned-drafts-v1';
const PROMPT = 'First <tag> & text\nSecond line';
const STALE = 'Synthetic MoonDesk worker bootstrap\nTask marker: old-uuid';
const defaultStorage = () => ({});

function fixture({
  shell = true, alreadyTyped = '', backgroundLayout = false, focusLost = false,
  remount = false, attachments = false, nativeRejected = false, storage = defaultStorage(),
  account = ACCOUNT, route = '/', onFocus, onRead, onRecord, onDigest, nativeText, storageError = false,
  recordResponse = null, recordTransportError = false, revokeTransportError = false
} = {}) {
  let html = '', expected = '', failure = '', sends = 0;
  let hasAttachment = attachments;
  const events = new Map();
  const encode = (value) => String(value).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.attrs = {}; }
    append(node) { this.children.push(node); }
    setAttribute(k, v) { this.attrs[k] = v; }
    get innerHTML() { return this.children.map(c => typeof c === 'string' ? encode(c) : c.outerHTML).join(''); }
    get outerHTML() {
      const attrs = Object.entries(this.attrs).map(([k, v]) => ' ' + k + '="' + v + '"').join('');
      return '<' + this.tag + attrs + '>' + this.innerHTML + '</' + this.tag + '>';
    }
  }
  const attachmentNode = { matches: () => false };
  const form = {
    querySelectorAll: selector => hasAttachment && !selector.includes('input[type') ? [attachmentNode] : [],
    contains: () => false
  };
  function createBox(text) {
    const node = {
      innerText: text,
      isConnected: true,
      contains: candidate => candidate === node,
      matches: selector => shell && selector === '[data-composer-markdown]',
      closest: selector => selector === 'form' || (shell && selector === 'form[data-chatgpt-composer]') ? form : null,
      querySelector: () => null,
      focus() { onFocus?.(api); },
      dispatchEvent() {}
    };
    return node;
  }
  let box = createBox(alreadyTyped);
  const button = { disabled: false, getAttribute: () => null, click: () => { sends++; } };
  const location = { pathname: route, href: 'https://chatgpt.com' + route };
  const ctx = {
    composer: () => box,
    composerWritable: () => true,
    visible: node => Boolean(node?.isConnected),
    generating: () => false,
    composerText: node => (node || box).innerText.trim(),
    compact: value => String(value || '').replace(/\s+/g, ' ').trim(),
    renderedComposerNode: () => true,
    conversationIdFromPath: () => /\/c\/([a-f0-9-]+)/.exec(location.pathname)?.[1] || null,
    projectIdFromPath: () => null,
    taskMarkerPresent: () => false,
    userMessages: () => [],
    assistantMessages: () => [],
    sendButton: () => button,
    waitFor: async read => read(),
    location,
    localStorage: {
      getItem(key) { return storage.pageEpochs?.[key] ?? null; },
      setItem(key, value) { (storage.pageEpochs ||= {})[key] = value; }
    },
    crypto: { randomUUID: () => webcrypto.randomUUID(), subtle: { async digest(...args) {
      await onDigest?.(api);
      return webcrypto.subtle.digest(...args);
    } } },
    TextEncoder,
    chrome: {
      storage: { local: { async get(key) {
        if (storageError) throw Error('storage unavailable');
        await onRead?.(api);
        return { [key]: structuredClone(storage[key]) };
      } } },
      runtime: { async sendMessage(message) {
        if (message.type === 'MOONDESK_REVOKE_DRAFT_ROUTE') {
          assert.deepEqual(Object.keys(message).sort(), ['route', 'type']);
          if (revokeTransportError) throw Error('revocation transport unavailable');
          storage[KEY] = (storage[KEY] || []).filter(entry => entry.scope.slice(65) !== message.route);
          return { ok: true, result: true };
        }
        assert.deepEqual(Object.keys(message).sort(), message.type === 'MOONDESK_RECORD_OWNED_DRAFT'
          ? ['digest', 'epoch', 'scope', 'type'] : ['digest', 'scope', 'type']);
        if (message.type === 'MOONDESK_FORGET_OWNED_DRAFT') {
          if (revokeTransportError) throw Error('revocation transport unavailable');
          storage[KEY] = (storage[KEY] || []).filter(entry => entry.scope !== message.scope || entry.digest !== message.digest);
          return { ok: true, result: true };
        }
        assert.equal(message.type, 'MOONDESK_RECORD_OWNED_DRAFT');
        if (recordTransportError) throw Error('transport unavailable');
        if (recordResponse && !recordResponse.ok) return recordResponse;
        storage[KEY] = [...(storage[KEY] || []), { scope: message.scope, digest: message.digest, epoch: message.epoch, at: Date.now() }];
        await onRecord?.(api);
        return recordResponse || { ok: true, result: true };
      } }
    },
    document: {
      get activeElement() { return focusLost ? {} : box; },
      addEventListener(name, handler) { events.set(name, handler); },
      getSelection: () => ({ selectAllChildren() {}, rangeCount: 1, anchorNode: box, focusNode: box }),
      createElement: tag => new Element(tag),
      createTextNode: value => value,
      execCommand(command, _ui, value) {
        assert.equal(command, 'insertHTML');
        if (nativeRejected) return false;
        html = value;
        const text = nativeText ?? expected;
        box.innerText = backgroundLayout ? text.replace(/\n/g, '') : text;
        if (backgroundLayout) {
          box.childNodes = text.split('\n').flatMap((line, index) => [
            ...(index ? [{ nodeName: 'BR' }] : []), { nodeType: 3, nodeValue: line }
          ]);
          box.childNodes.push({ nodeName: 'STYLE', childNodes: [{ nodeType: 3, nodeValue: 'injected css' }] });
        }
        // A browser's native edit itself generates trusted input, which is not user activity.
        events.get('input')?.({ isTrusted: true, target: box });
        if (remount) api.remount();
        return true;
      }
    }
  };
  vm.runInNewContext(source.slice(start, end) + '\nthis.insert = insertPrompt; this.commit = commitSendOnce;', ctx);
  const api = {
    async insert(value, options = {}) {
      expected = value;
      failure = '';
      return ctx.insert(value, { accountFingerprint: account, failure: reason => { failure = reason; }, ...options });
    },
    commit: (value) => ctx.commit(value, 'synthetic-marker'),
    touch(type = 'input') { events.get(type)?.({ isTrusted: true, target: box }); },
    rewrite(value) { box.innerText = value; delete box.childNodes; },
    edit(value) { api.rewrite(value); api.touch(); },
    remount() { box.isConnected = false; box = createBox(box.innerText); },
    attach() { hasAttachment = true; },
    navigate(pathname) { location.pathname = pathname; },
    get html() { return html; },
    get draft() { return box.innerText; },
    get failure() { return failure; },
    get sends() { return sends; }
  };
  return api;
}

async function ownedStorage(value = STALE, options = {}) {
  const storage = {};
  assert.equal(await fixture({ ...options, storage }).insert(value), true);
  assert.equal(storage[KEY].length, 1);
  assert.match(storage[KEY][0].digest, /^[a-f0-9]{64}$/);
  assert.ok(!JSON.stringify(storage).includes(value));
  return storage;
}

test('shell Markdown composer wraps multiline literal HTML in native literal-paste mark', async () => {
  const f = fixture();
  assert.equal(await f.insert(PROMPT), true);
  assert.match(f.html, /^<span data-prompt-literal-paste="">/);
  assert.match(f.html, /First &lt;tag&gt; &amp; text<br><\/br>Second line/);
});

test('legacy composer inserts text without shell-only literal-paste mark', async () => {
  const f = fixture({ shell: false });
  assert.equal(await f.insert('One\nTwo'), true);
  assert.doesNotMatch(f.html, /data-prompt-literal-paste/);
});

test('background-tab layout does not turn hard breaks into a false insertion failure', async () => {
  const f = fixture({ backgroundLayout: true });
  assert.equal(await f.insert('First line\nSecond line'), true);
});

test('focus lost before native edit refuses to write', async () => {
  const f = fixture({ focusLost: true });
  assert.equal(await f.insert('hello'), false);
  assert.equal(f.html, '');
});

test('editor replaced during a successful native edit can be rebound once with exact text', async () => {
  const storage = {};
  const f = fixture({ remount: true, storage });
  assert.equal(await f.insert(PROMPT), true);
  assert.equal(storage[KEY].length, 1);
  assert.equal((await f.commit(PROMPT)).state, 'committed');
});

test('editor replaced during native edit with different text is never journaled', async () => {
  const storage = {};
  const f = fixture({ remount: true, storage, nativeText: 'A different prompt' });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(storage[KEY], undefined);
});

test('existing user draft is never overwritten by worker prompt insertion', async () => {
  const f = fixture({ alreadyTyped: 'Do not overwrite' });
  assert.equal(await f.insert('A different prompt'), false);
  assert.equal(f.failure, 'existing_draft');
  assert.equal(f.html, '');
  assert.equal(f.draft, 'Do not overwrite');
});

test('exact owned residue survives a new document; same prompt is not reinserted', async () => {
  const storage = await ownedStorage();
  const f = fixture({ alreadyTyped: STALE, storage });
  assert.equal(await f.insert(STALE), true);
  assert.equal(f.html, '');
  assert.equal((await f.commit(STALE)).state, 'committed');
  assert.equal(f.sends, 1);
});

test('stale owned prompt restored in a fresh tab is replaced atomically with the new prompt', async () => {
  const storage = await ownedStorage();
  const f = fixture({ alreadyTyped: STALE, storage });
  assert.equal(await f.insert(PROMPT), true);
  assert.equal(f.draft, PROMPT);
  assert.ok(f.html);
  assert.equal((await f.commit(PROMPT)).state, 'committed');
});

test('one provider Markdown escape layer can recover an exact recorded prompt, never arbitrary edits', async () => {
  const original = 'Synthetic [worker] \\path\nTask: old-uuid';
  const storage = await ownedStorage(original);
  const escaped = original.replace(/[\\[\]:-]/g, character => '\\' + character).replace('\n', '\\\n');
  const restored = fixture({ alreadyTyped: escaped, storage });
  assert.equal(await restored.insert(PROMPT), true);
  const result = await restored.commit(PROMPT);
  assert.equal(result.baseline.draftDisposition, 'owned_replaced');
  const edited = fixture({ alreadyTyped: escaped + ' user note', storage });
  assert.equal(await edited.insert(PROMPT), false);
  assert.equal(edited.failure, 'existing_draft');
  const touched = fixture({ alreadyTyped: escaped, storage });
  touched.touch();
  assert.equal(await touched.insert(PROMPT), false);
  assert.equal(touched.failure, 'composer_user_interaction');
});

test('a MoonDesk-looking prompt or even same requested text without a receipt is foreign', async () => {
  const f = fixture({ alreadyTyped: STALE });
  assert.equal(await f.insert(STALE), false);
  assert.equal(f.failure, 'existing_draft');
  assert.equal(f.html, '');
});

test('owned digest does not grant permission for another account or conversation', async () => {
  const storage = await ownedStorage();
  for (const options of [{ account: 'b'.repeat(64) }, { route: '/c/11111111-2222-3333-4444-555555555555' }]) {
    const f = fixture({ alreadyTyped: STALE, storage, ...options });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.failure, 'existing_draft');
    assert.equal(f.html, '');
  }
});

test('ownership is scoped to exact existing worker conversation for recovery', async () => {
  const route = '/c/11111111-2222-3333-4444-555555555555';
  const storage = await ownedStorage(STALE, { route });
  assert.equal(await fixture({ storage, route, alreadyTyped: STALE }).insert(PROMPT), true);
  const other = fixture({ storage, route: '/c/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee', alreadyTyped: STALE });
  assert.equal(await other.insert(PROMPT), false);
});

test('expired ownership receipt cannot authorize deletion', async () => {
  const storage = await ownedStorage();
  storage[KEY][0].at -= 8 * 24 * 60 * 60 * 1000;
  const f = fixture({ storage, alreadyTyped: STALE });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.failure, 'existing_draft');
});

test('modified owned prompt is foreign even if only interior whitespace changes', async () => {
  const storage = await ownedStorage();
  const f = fixture({ storage, alreadyTyped: STALE.replace('worker bootstrap', 'worker  bootstrap') });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.failure, 'existing_draft');
});

test('attachments protect empty and owned composers, including before Send', async () => {
  const storage = await ownedStorage();
  for (const alreadyTyped of ['', STALE]) {
    const f = fixture({ storage, alreadyTyped, attachments: true });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.failure, 'composer_attachments');
    assert.equal(f.html, '');
  }
  const f = fixture();
  assert.equal(await f.insert(PROMPT), true);
  f.attach();
  assert.equal((await f.commit(PROMPT)).state, 'failed');
  assert.equal(f.sends, 0);
});

test('trusted edit while ownership lookup is pending blocks the native edit', async () => {
  const storage = await ownedStorage();
  const f = fixture({ storage, alreadyTyped: STALE, onRead: api => api.edit('User writing') });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.html, '');
  assert.equal(f.draft, 'User writing');
});

test('user interaction or attachment added on focus is rechecked at the edit boundary', async () => {
  const storage = await ownedStorage();
  for (const onFocus of [api => api.edit('User editing'), api => api.attach(), api => api.touch('keydown')]) {
    const f = fixture({ storage, alreadyTyped: STALE, onFocus });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.html, '');
  }
});

test('route change or editor remount during lookup refuses to write with exact diagnostics', async () => {
  const storage = await ownedStorage();
  for (const [onRead, reason] of [
    [api => api.navigate('/c/11111111-2222-3333-4444-555555555555'), 'route_changed'],
    [api => api.remount(), 'editor_replaced']
  ]) {
    const f = fixture({ storage, alreadyTyped: STALE, onRead });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.failure, 'composer_changed:before_edit:' + reason);
    assert.equal(f.html, '');
  }
});

test('editor remount after verified preparation may send only unchanged owned text', async () => {
  const f = fixture();
  assert.equal(await f.insert(PROMPT), true);
  f.remount();
  assert.equal((await f.commit(PROMPT)).state, 'committed');
  assert.equal(f.sends, 1);
  assert.equal((await f.commit(PROMPT)).state, 'failed');
});

test('trusted edits after preparation revoke Send even if text is restored exactly', async () => {
  const f = fixture();
  assert.equal(await f.insert(PROMPT), true);
  f.edit('User draft');
  f.edit(PROMPT);
  assert.equal((await f.commit(PROMPT)).state, 'failed');
  assert.equal(f.sends, 0);
});

test('native edit rejection and text mismatch do not create ownership evidence', async () => {
  for (const options of [{ nativeRejected: true }, { nativeText: 'Wrong text' }]) {
    const storage = {};
    const f = fixture({ storage, ...options });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(storage[KEY], undefined);
    assert.equal((await f.commit(PROMPT)).state, 'failed');
  }
});

test('edge whitespace changes on restored prompts are not treated as ownership', async () => {
  const storage = await ownedStorage();
  for (const alreadyTyped of [' ' + STALE, STALE + ' ']) {
    const f = fixture({ storage, alreadyTyped });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.failure, 'existing_draft');
  }
});

test('a prior interaction does not block a later authorized insertion into a truly empty composer', async () => {
  const f = fixture();
  f.touch('pointerdown');
  assert.equal(await f.insert(PROMPT), true);
  assert.equal((await f.commit(PROMPT)).state, 'committed');
});

test('user interaction during journal write revokes the stored receipt and does not authorize Send', async () => {
  const storage = {};
  const f = fixture({ storage, onRecord: api => api.edit('My draft') });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.failure, 'composer_changed:after_record:trusted_interaction');
  assert.equal(storage[KEY].length, 0);
  assert.equal((await f.commit(PROMPT)).state, 'failed');
  assert.equal(f.draft, 'My draft');
});

test('live before_record regression: provider whitespace rewrite during digest preserves the authorized prompt', async () => {
  const storage = {};
  const rendered = PROMPT.replace('\n', '\n\n');
  const f = fixture({ storage, onDigest: api => api.rewrite(rendered) });
  assert.equal(await f.insert(PROMPT), true);
  assert.equal(storage[KEY].length, 2);
  assert.equal(f.draft, rendered);
  const result = await f.commit(PROMPT);
  assert.equal(result.state, 'committed');
  assert.equal(result.baseline.draftRepresentationChanged, true);
  assert.equal(f.sends, 1);
  // Both actually observed representations are recoverable, not an invented third.
  for (const alreadyTyped of [PROMPT, rendered]) {
    assert.equal(await fixture({ storage, alreadyTyped }).insert(STALE), true);
  }
  const foreign = fixture({ storage, alreadyTyped: PROMPT.replace('\n', '   ') });
  assert.equal(await foreign.insert(STALE), false);
  assert.equal(foreign.failure, 'existing_draft');
});

test('provider whitespace rewrite during receipt recording and before Send is allowed only for the active prompt', async () => {
  const storage = {};
  const f = fixture({ storage, onRecord: api => api.rewrite(PROMPT.replace('\n', '\n\n')) });
  assert.equal(await f.insert(PROMPT), true);
  assert.equal(storage[KEY].length, 2);
  f.rewrite(PROMPT.replace('\n', '\r\n'));
  assert.equal((await f.commit(PROMPT)).state, 'committed');
  assert.equal(f.sends, 1);
});

test('substantive changes or ambiguous Markdown changes during digest are not sent or recorded', async () => {
  for (const [value, reason] of [
    [PROMPT.replace('Second', 'Different'), 'text_changed'],
    [PROMPT.replace('<tag>', '\\<tag>'), 'markdown_representation_changed']
  ]) {
    const storage = {};
    const f = fixture({ storage, onDigest: api => api.rewrite(value) });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.failure, 'composer_changed:before_record:' + reason);
    assert.equal(storage[KEY], undefined);
    assert.equal((await f.commit(PROMPT)).state, 'failed');
    assert.equal(f.sends, 0);
  }
});

test('trusted whitespace edit during digest is not treated as a provider rewrite', async () => {
  const storage = {};
  const f = fixture({ storage, onDigest: api => api.edit(PROMPT + ' ') });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.failure, 'composer_changed:before_record:trusted_interaction');
  assert.equal((storage[KEY] || []).length, 0);
  assert.equal((await f.commit(PROMPT)).state, 'failed');
});

test('user takeover revokes all observed representation receipts', async () => {
  const storage = {};
  const f = fixture({ storage, onRecord: api => api.rewrite(PROMPT + '\n') });
  assert.equal(await f.insert(PROMPT), true);
  assert.equal(storage[KEY].length, 2);
  f.edit(PROMPT + ' ');
  assert.equal(storage[KEY].length, 0);
  assert.equal((await f.commit(PROMPT)).state, 'failed');
  assert.equal(f.sends, 0);
});

test('reuse ownership failures report the bounded background rejection instead of swallowing it', async () => {
  const route = '/c/11111111-2222-3333-4444-555555555555';
  for (const [options, reason] of [
    [{ recordResponse: { ok: false, error: 'draft_scope_unconfirmed' } }, 'record:draft_scope_unconfirmed'],
    [{ recordResponse: { ok: false, error: 'draft_journal_write_failed' } }, 'record:draft_journal_write_failed'],
    [{ recordResponse: { ok: false, error: 'private content must not leak' } }, 'record:unconfirmed_response'],
    [{ recordTransportError: true }, 'record_transport']
  ]) {
    const f = fixture({ route, ...options });
    assert.equal(await f.insert(PROMPT), false);
    assert.equal(f.failure, 'draft_ownership_unconfirmed:' + reason);
    assert.equal(f.draft, PROMPT);
    assert.equal((await f.commit(PROMPT)).state, 'failed');
    assert.equal(f.sends, 0);
  }
});

test('reuse route reconciliation is reported on successful Send', async () => {
  const f = fixture({
    route: '/c/11111111-2222-3333-4444-555555555555',
    recordResponse: { ok: true, result: { recorded: true, routeReconciled: true } }
  });
  assert.equal(await f.insert(PROMPT), true);
  const result = await f.commit(PROMPT);
  assert.equal(result.state, 'committed');
  assert.equal(result.baseline.draftRouteReconciled, true);
  assert.equal(f.sends, 1);
});

test('restored draft takeover, undo, and reload cannot recover old ownership', async () => {
  const storage = await ownedStorage();
  const restored = fixture({ storage, alreadyTyped: STALE });
  restored.touch('pointerdown');
  restored.edit('Human text');
  restored.edit(STALE);
  const reloaded = fixture({ storage, alreadyTyped: STALE });
  assert.equal(await reloaded.insert(PROMPT), false);
  assert.equal(reloaded.failure, 'existing_draft');
  assert.equal(reloaded.draft, STALE);
});

test('synchronous epoch fences a reload even when background revocation transport fails', async () => {
  const storage = await ownedStorage();
  const restored = fixture({ storage, alreadyTyped: STALE, revokeTransportError: true });
  restored.touch('pointerdown');
  assert.equal(storage[KEY].length, 1);
  const reloaded = fixture({ storage, alreadyTyped: STALE });
  assert.equal(await reloaded.insert(PROMPT), false);
  assert.equal(reloaded.failure, 'existing_draft');
  assert.equal(reloaded.html, '');
});

test('user takeover of a canceled launch revokes retained receipts after preparation ends', async () => {
  const storage = {};
  let authorized = true;
  const canceled = fixture({ storage, onRecord: () => { authorized = false; } });
  assert.equal(await canceled.insert(PROMPT, { stillCurrent: () => authorized }), false);
  assert.equal(storage[KEY].length, 1);
  canceled.touch('pointerdown');
  assert.equal(storage[KEY].length, 0);
  assert.equal(await fixture({ storage, alreadyTyped: PROMPT }).insert(STALE), false);
});

test('cleared page epoch or legacy receipt cannot resurrect draft ownership', async () => {
  const storage = await ownedStorage();
  const legacy = structuredClone(storage);
  for (const entry of legacy[KEY]) delete entry.epoch;
  assert.equal(await fixture({ storage: legacy, alreadyTyped: STALE }).insert(PROMPT), false);
  storage.pageEpochs = {};
  assert.equal(await fixture({ storage, alreadyTyped: STALE }).insert(PROMPT), false);
});

test('user takeover in a different fresh document fences an in-progress record', async () => {
  const storage = {};
  let changed = false;
  const f = fixture({ storage, onRecord: () => {
    if (changed) return;
    changed = true;
    fixture({ storage, alreadyTyped: 'Human draft' }).touch('pointerdown');
  } });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.failure, 'composer_changed:after_record:trusted_interaction');
  assert.equal((await f.commit(PROMPT)).state, 'failed');
});

test('storage unavailable fails closed without a native edit', async () => {
  const f = fixture({ storageError: true });
  assert.equal(await f.insert(PROMPT), false);
  assert.equal(f.failure, 'draft_ownership_unconfirmed:read');
  assert.equal(f.html, '');
});
