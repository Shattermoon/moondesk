const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, 'chatgpt-dom.js'), 'utf8');
const start = source.indexOf('  async function selectModelSettings(');
const end = source.indexOf('  function composerText(', start);
assert.ok(start >= 0 && end > start);

test('unavailable requested effort is reported with actual available and disabled lanes, not silently downgraded', async () => {
  const choices = [
    { bucket: 1, id: 'gpt-6-2-thinking', familyId: 'gpt-6-2', effort: 'high', available: true },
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
  assert.deepEqual(failures, [{ code: 'effort_unavailable', detail: { availableEfforts: ['high'], unavailableEfforts: ['xhigh'] } }]);
  assert.ok(clicks.every(bucket => bucket === original.currentBucket), 'only original lane may be restored');
});
