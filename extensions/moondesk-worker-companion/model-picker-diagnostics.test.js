const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, 'chatgpt-dom.js'), 'utf8');
const start = source.indexOf('  async function selectModelSettings(');
const end = source.indexOf('  function composerText(', start);
assert.ok(start >= 0 && end > start);

test('unavailable requested effort is reported when the authorized High fallback is also unavailable', async () => {
  const choices = [
    { bucket: 1, id: 'gpt-6-2-thinking', familyId: 'gpt-6-2', effort: 'medium', available: true },
    { bucket: 2, id: 'gpt-6-2-thinking', familyId: 'gpt-6-2', effort: 'xhigh', available: false }
  ];
  const original = { version: 'gpt-6-2', currentBucket: 1, choices, versions: [{ id: 'gpt-6-2' }] };
  const clicks = [];
  const ctx = {
    providerEfforts: () => ['xhigh', 'max'],
    selectedModelAndEffortWithoutPicker: async () => null,
    modelRank: (choice, profile) => choice.id === profile.modelKey ? 2 : 0,
    resolveWantedEffort: (wanted, offered) => wanted.find(effort => offered.includes(effort)),
    modelPickerAccess: () => ({
      open: async () => original,
      version: async () => original,
      bucket: async (bucket) => { clicks.push(bucket); return original; },
      close: async () => true
    })
  };
  vm.runInNewContext(source.slice(start, end) + '\nthis.select = selectModelSettings;', ctx);
  const failures = [];
  const selected = await ctx.select({ modelKey: 'gpt-6-2-thinking', reasoningEffort: 'extra_high' },
    (code, detail) => failures.push(JSON.parse(JSON.stringify({ code, detail }))));
  assert.equal(selected, false);
  assert.deepEqual(failures, [{ code: 'effort_unavailable', detail: { availableEfforts: ['medium'], unavailableEfforts: ['xhigh'] } }]);
  assert.ok(clicks.every(bucket => bucket === original.currentBucket), 'only original lane may be restored');
});

function runPickerCase({ original, versions = {}, profile, afterClose, currentGuard = () => true }) {
  const calls = [];
  const failures = [];
  const fallbacks = [];
  let current = original;
  let open = false;
  let reads = 0;
  const ctx = {
    providerEfforts: (effort) => effort === 'extra_high' ? ['xhigh', 'max'] : [effort],
    selectedModelAndEffortWithoutPicker: async () => {
      reads += 1;
      if (reads === 1) return null;
      return afterClose === undefined
        ? (() => { const choice = current.choices.find((entry) => entry.bucket === current.currentBucket); return { model: choice.id, reasoningEffort: choice.effort }; })()
        : afterClose;
    },
    modelRank: (choice, profile) => choice.id === profile.modelKey || choice.familyId === profile.modelKey ? 2 : choice.familyLabel === profile.modelLabel ? 1 : 0,
    resolveWantedEffort: (wanted, offered) => wanted.find(effort => offered.includes(effort)),
    modelPickerAccess: () => ({
      open: async () => { open = true; calls.push(['open']); return original; },
      version: async (id, home) => {
        calls.push(['version', id, home]);
        if (id === original.version) current = original;
        else if (versions[id]) current = versions[id];
        else return null;
        return current;
      },
      bucket: async (bucket) => {
        calls.push(['bucket', bucket]);
        current = { ...current, currentBucket: bucket };
        return current;
      },
      close: async () => { open = false; calls.push(['close']); return true; }
    })
  };
  vm.runInNewContext(source.slice(start, end) + '\nthis.select = selectModelSettings;', ctx);
  return ctx.select(profile, (code, detail) => failures.push({ code, detail }), currentGuard, selection => fallbacks.push(JSON.parse(JSON.stringify(selection))))
    .then(selected => ({ selected, calls, failures, open, fallbacks }));
}

const pair = (bucket, effort, id = 'gpt-6-2-thinking', familyLabel = 'GPT-6.2') =>
  ({ bucket, effort, id, familyId: id, familyLabel, available: true });
const requested = { modelKey: 'gpt-6-2-thinking', modelLabel: 'GPT-6.2', reasoningEffort: 'extra_high' };
const choices = [pair(1, 'high'), pair(2, 'xhigh')];
const state = (version, choices, currentBucket = choices[0].bucket) =>
  ({ version, choices, currentBucket, versions: [{ id: 'current' }, { id: 'older' }] });

test('exact available lane on opening version avoids unreadable older versions', async () => {
  const result = await runPickerCase({ original: state('current', choices), profile: requested });
  assert.equal(result.selected, true);
  assert.equal(result.open, false);
  assert.equal(result.calls.some(call => call[1] === 'older'), false);
  assert.deepEqual(result.calls.filter(call => call[0] === 'bucket'), [['bucket', 2]]);
});

test('missing effort with an unreadable version is not reported as definitively unavailable', async () => {
  const result = await runPickerCase({ original: state('current', [pair(1, 'high')]), profile: requested });
  assert.equal(result.selected, false);
  assert.equal(result.failures[0].code, 'version_unconfirmed');
  assert.equal(result.open, false);
});

test('a same-name alias cannot replace an exact model when other versions cannot be read', async () => {
  const result = await runPickerCase({
    original: state('current', [pair(1, 'high'), pair(2, 'xhigh', 'gpt-other-thinking')]),
    profile: requested
  });
  assert.equal(result.selected, false);
  assert.equal(result.failures[0].code, 'version_unconfirmed');
});

test('a selected effort that reverts on close fails closed', async () => {
  const result = await runPickerCase({ original: state('current', choices), profile: requested,
    afterClose: { model: requested.modelKey, reasoningEffort: 'high' } });
  assert.equal(result.selected, false);
  assert.equal(result.failures[0].code, 'selection_changed_after_close');
});

test('unreadable lane cannot justify a definitive effort-unavailable error', async () => {
  const original = { ...state('current', [pair(1, 'high')]), partial: true, nativeBuckets: [1, 2],
    versions: [{ id: 'current' }] };
  const result = await runPickerCase({ original, profile: requested });
  assert.equal(result.selected, false);
  assert.equal(result.failures[0].code, 'version_unconfirmed');
});

test('an exact model missing the requested effort cannot be replaced by a same-label model', async () => {
  const original = state('current', [pair(1, 'medium'), pair(2, 'xhigh', 'gpt-other-thinking')]);
  const result = await runPickerCase({
    original, versions: { older: state('older', [pair(1, 'medium', 'gpt-other-thinking')]) }, profile: requested
  });
  assert.equal(result.selected, false);
  assert.equal(result.failures[0].code, 'effort_unavailable');
  assert.deepEqual(Array.from(result.failures[0].detail.availableEfforts), ['medium']);
});

test('native Enter may complete exact selection without opening a menu, with verified closure', async () => {
  let reads = 0;
  const failures = [];
  const ctx = {
    providerEfforts: () => ['xhigh', 'max'],
    selectedModelAndEffortWithoutPicker: async () => ++reads === 1 ? null : { model: requested.modelKey, reasoningEffort: 'xhigh' },
    modelPickerAccess: () => ({
      open: async () => null,
      openingRefusal: () => 'changed',
      close: async () => true
    })
  };
  vm.runInNewContext(source.slice(start, end) + '\nthis.select = selectModelSettings;', ctx);
  assert.equal(await ctx.select(requested, code => failures.push(code)), true);
  assert.deepEqual(failures, []);
  assert.equal(reads, 2);
});

test('GPT-6.2 Extra High falls back to confirmed High when the account offers only High and Medium', async () => {
  const original = { ...state('current', [pair(1, 'medium'), pair(2, 'high')]), versions: [{ id: 'current' }] };
  const result = await runPickerCase({ original, profile: requested });
  assert.equal(result.selected, true);
  assert.deepEqual(result.fallbacks, [{ model: requested.modelKey, reasoningEffort: 'high' }]);
  assert.deepEqual(result.calls.filter(call => call[0] === 'bucket'), [['bucket', 2]]);
});

test('Extra High remains preferred when available on another readable version', async () => {
  const result = await runPickerCase({
    original: state('current', [pair(1, 'high')]),
    versions: { older: state('older', [pair(2, 'max')]) }, profile: requested
  });
  assert.equal(result.selected, true);
  assert.deepEqual(result.fallbacks, []);
  assert.deepEqual(result.calls.filter(call => call[0] === 'bucket'), [['bucket', 2]]);
});

test('fallback requires the actual High pair after closure, not Medium', async () => {
  const original = { ...state('current', [pair(1, 'high'), pair(2, 'medium')]), versions: [{ id: 'current' }] };
  const result = await runPickerCase({ original, profile: requested,
    afterClose: { model: requested.modelKey, reasoningEffort: 'medium' } });
  assert.equal(result.selected, false);
  assert.deepEqual(result.fallbacks, []);
  assert.equal(result.failures[0].code, 'selection_changed_after_close');
});

test('fallback never uses High on another model even when the label matches', async () => {
  const original = { ...state('current', [pair(1, 'medium'), pair(2, 'high', 'other-thinking')]), versions: [{ id: 'current' }] };
  const result = await runPickerCase({ original, profile: requested });
  assert.equal(result.selected, false);
  assert.deepEqual(result.fallbacks, []);
  assert.equal(result.failures[0].code, 'effort_unavailable');
});
