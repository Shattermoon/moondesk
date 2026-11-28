const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, 'model-state-main.js'), 'utf8');
const start = source.indexOf('  function shellLaneTransportEffort(');
const end = source.indexOf('  function effortOf(', start);
const shellStart = source.indexOf('  function readShellPickerSnapshot(');
const shellEnd = source.indexOf('  function pickerSnapshot(', shellStart);
assert.ok(start >= 0 && shellStart >= 0);

function snapshot(label, transport, modelLabel = '6.2') {
  const lane = { model: 'gpt-6-2-thinking', modelLabel, powerSettingIndex: 1,
    labels: { effort: label }, reasoningEffort: transport };
  const trigger = { memoizedProps: {
    powerSelections: [{ ...lane, powerSettingIndex: 0, labels: { effort: 'Medium' }, reasoningEffort: 'medium' }, lane],
    selectedPowerSelection: lane,
    modelListConfig: { options: [{ id: 'gpt-6-2', label: 'GPT-6.2', selected: true }] }
  } };
  const ctx = {
    MAX_CLIMB: 10,
    fiberOf: node => node,
    shellProExecutionModel: () => false,
    strictId: value => typeof value === 'string' && /^[a-zA-Z0-9._-]+$/.test(value) ? value : null,
    groupId: value => typeof value === 'string' && value ? value : null,
    label: value => typeof value === 'string' && value.trim() ? value.trim() : null
  };
  vm.runInNewContext(source.slice(start, end) + source.slice(shellStart, shellEnd) + '\nthis.snapshot = readShellPickerSnapshot;', ctx);
  return ctx.snapshot(trigger);
}

test('shell model reader maps a localized extra-high lane to its provider transport identity', () => {
  const actual = snapshot('Sehr hoch', 'max');
  assert.equal(actual.currentBucket, 1);
  assert.equal(actual.choices[1].effort, 'xhigh');
  assert.equal(actual.choices[1].label, 'GPT-6.2');
});

test('an explicit Max caption preserves Max rather than relabeling it Extra High', () => {
  const actual = snapshot('Max', 'max', 'GPT-6.2');
  assert.equal(actual.choices[1].effort, 'max');
});

test('a localized High lane is not incorrectly promoted to Extra High', () => {
  const actual = snapshot('Hoch', 'high');
  assert.equal(actual.choices[1].effort, 'high');
});

function shellSnapshot(lanes, options, selected) {
  const trigger = { memoizedProps: {
    powerSelections: lanes, selectedPowerSelection: selected,
    modelListConfig: { options }
  } };
  const ctx = {
    MAX_CLIMB: 10, fiberOf: node => node, shellProExecutionModel: model => /-pro$/.test(model || ''),
    strictId: value => typeof value === 'string' && /^[a-zA-Z0-9._-]+$/.test(value) ? value : null,
    groupId: value => typeof value === 'string' && value ? value : null,
    label: value => typeof value === 'string' && value.trim() ? value.trim() : null
  };
  vm.runInNewContext(source.slice(start, end) + source.slice(shellStart, shellEnd) + '\nthis.snapshot = readShellPickerSnapshot;', ctx);
  return ctx.snapshot(trigger);
}
const lane = (bucket, model, effort, transport, modelLabel = '6.2') =>
  ({ powerSettingIndex: bucket, model, modelLabel, labels: { effort }, reasoningEffort: transport });
const options = [{ id: 'gpt-6-2:', label: 'GPT-6.2', selected: true }];
test('same-name Instant and Thinking execution IDs form a family without losing exact effort', () => {
  const lanes = [lane(0, 'gpt-6-2', 'Instant', 'none'), lane(1, 'gpt-6-2-thinking', 'High', 'high'),
    lane(2, 'gpt-6-2-thinking', 'Extra High', 'max')];
  const snapshot = shellSnapshot(lanes, options, lanes[0]);
  assert.equal(snapshot.version, 'gpt-6-2:');
  assert.ok(snapshot.choices.every(choice => choice.familyId === 'gpt-6-2'));
  assert.equal(snapshot.choices[2].id, 'gpt-6-2-thinking');
  assert.equal(snapshot.choices[2].effort, 'xhigh');
});
test('unrecognized nonselected lane is partial, not invented or silently treated as absent', () => {
  const lanes = [lane(0, 'gpt-6-2-thinking', 'High', 'high'), lane(1, 'gpt-6-2-thinking', 'Future', 'future')];
  const snapshot = shellSnapshot(lanes, options, lanes[0]);
  assert.equal(snapshot.partial, true);
  assert.deepEqual(Array.from(snapshot.nativeBuckets), [0, 1]);
  assert.equal(snapshot.choices.length, 1);
  assert.equal(shellSnapshot(lanes, options, lanes[1]), null);
});
test('same caption does not merge unrelated execution model IDs', () => {
  const lanes = [lane(0, 'gpt-6-2', 'Instant', 'none'), lane(1, 'gpt-other-thinking', 'High', 'high')];
  const snapshot = shellSnapshot(lanes, options, lanes[0]);
  assert.notEqual(snapshot.choices[0].familyId, snapshot.choices[1].familyId);
});
