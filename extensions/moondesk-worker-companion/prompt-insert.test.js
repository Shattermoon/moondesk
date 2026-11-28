const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, 'chatgpt-dom.js'), 'utf8');
const start = source.indexOf('  function authoredComposerText(');
const end = source.indexOf('  function workerEvidence(', start);
assert.ok(start >= 0 && end > start);

function fixture({ shell = true, expected = 'First <tag> & text\nSecond line', alreadyTyped = '', backgroundLayout = false, focusLost = false, remount = false } = {}) {
  let html = '';
  const encode = (value) => String(value).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.attrs = {}; }
    append(node) { this.children.push(node); }
    setAttribute(k, v) { this.attrs[k] = v; }
    get innerHTML() { return this.children.map((c) => typeof c === 'string' ? encode(c) : c.outerHTML).join(''); }
    get outerHTML() {
      const attrs = Object.entries(this.attrs).map(([k, v]) => ' ' + k + '="' + v + '"').join('');
      return '<' + this.tag + attrs + '>' + this.innerHTML + '</' + this.tag + '>';
    }
  }
  const box = {
    innerText: alreadyTyped,
    isConnected: true,
    contains: (node) => node === box,
    matches: (selector) => shell && selector === '[data-composer-markdown]',
    closest: (selector) => shell && selector === 'form[data-chatgpt-composer]' ? {} : null,
    focus() {},
    dispatchEvent() {}
  };
  const ctx = {
    composer: () => box,
    visible: () => true,
    generating: () => false,
    composerText: (node) => node.innerText.trim(),
    compact: (value) => String(value || '').replace(/\s+/g, ' ').trim(),
    InputEvent: class {},
    document: {
      activeElement: focusLost ? {} : box,
      getSelection: () => ({ selectAllChildren() {}, rangeCount: 1, anchorNode: box, focusNode: box }),
      createElement: (tag) => new Element(tag),
      createTextNode: (value) => value,
      execCommand(command, _ui, value) {
        assert.equal(command, 'insertHTML');
        html = value;
        box.innerText = backgroundLayout ? expected.replace(/\n/g, '') : expected;
        if (backgroundLayout) {
          box.childNodes = expected.split('\n').flatMap((line, index) => [
            ...(index ? [{ nodeName: 'BR' }] : []), { nodeType: 3, nodeValue: line }
          ]);
          box.childNodes.push({ nodeName: 'STYLE', childNodes: [{ nodeType: 3, nodeValue: 'injected css' }] });
        }
        if (remount) box.isConnected = false;
        return true;
      }
    }
  };
  vm.runInNewContext(source.slice(start, end) + '\nthis.insert = insertPrompt;', ctx);
  return { insert: ctx.insert, get html() { return html; } };
}

test('shell Markdown composer wraps multiline literal HTML in native literal-paste mark', () => {
  const value = 'First <tag> & text\nSecond line';
  const f = fixture({ expected: value });
  assert.equal(f.insert(value), true);
  assert.match(f.html, /^<span data-prompt-literal-paste="">/);
  assert.match(f.html, /First &lt;tag&gt; &amp; text<br><\/br>Second line/);
});

test('legacy composer inserts text without shell-only literal-paste mark', () => {
  const value = 'One\nTwo';
  const f = fixture({ shell: false, expected: value });
  assert.equal(f.insert(value), true);
  assert.doesNotMatch(f.html, /data-prompt-literal-paste/);
});

test('background-tab layout does not turn hard breaks into a false insertion failure', () => {
  const value = 'First line\nSecond line';
  const f = fixture({ expected: value, backgroundLayout: true });
  assert.equal(f.insert(value), true);
});

test('focus lost before native edit refuses to write', () => {
  const f = fixture({ focusLost: true });
  assert.equal(f.insert('hello'), false);
  assert.equal(f.html, '');
});

test('editor replaced during native edit is not reported prepared', () => {
  const f = fixture({ remount: true });
  assert.equal(f.insert('First <tag> & text\nSecond line'), false);
});

test('existing user draft is never overwritten by worker prompt insertion', () => {
  const f = fixture({ alreadyTyped: 'Do not overwrite' });
  assert.equal(f.insert('A different prompt'), false);
  assert.equal(f.html, '');
});
