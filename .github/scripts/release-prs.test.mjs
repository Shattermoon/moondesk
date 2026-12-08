import assert from 'node:assert/strict';
import test from 'node:test';
import { isVersionOnlyReleaseCommit, releaseBatchFingerprint, releaseCommitShas, recoveryPrefix, validateRecoveryApproval, RECOVERY_ACK } from './release-prs.mjs';
import { renderReleaseNotesBatch } from './pr-changelog.mjs';

const history = [
  '06a50ef313deccc4dac2347c3f22769c51202fce',
  '3b1a2c9b46d5d97bbdc420ec4b48d32c440379a8',
  '4e4ac911e48dcd0e7e5baaae850343a34dfffa42',
  '6c0ccb000fb5a31af78b6851b8310fca231757fc',
  'f5a0ce60f86b91b087f64f8eeb5f61e334f1ba55',
  'd1255d0007b4aeabd4e5f38191841293fae05d42',
  'cda980cc042d850bd71e6cc5debec80f33ac57af',
  'e493255e8d5c473934a7407584d0092a14080ab7',
  '0d4dc1fa0694eec0d20c6bdcf5463f041de0cb05',
  '45d729130cdebc602b54165a87bdd0cbd229321d',
  'f95500facd4eb7bcdf447813df19cd81683f6028',
  'e79c1aa5874400f23b3b21a816a16a92dc4b38e5',
  '135d251a94bcfe1a57d51feeab7eb4c1ae13a092',
  'c7d7841d88955b733e83c5a283c9d2f32d74af37',
  '44b21d2741d2fc855094ff248a3da6ce63e278eb',
  'b3ed0143ab2e7a1ac269f2cd74ca3e06be6cc6b7',
  '1cbaa187f4b2d48dfb091d754f51f624d66a51a5',
];
const docsSha = 'ba7b80e91be5ca863d301f785a72375d3bd98b3b';
const approvalSha = 'c'.repeat(40);
const tagCommand = () => '5172e590c3c8fa5fb1773c77d685c1b6bde04732';
const recover = (commits = [...history, docsSha, approvalSha]) =>
  recoveryPrefix('v0.15.1', 'Shattermoon/moondesk', commits, tagCommand);

test('recovery accepts only the exact historical prefix and requires a following PR', () => {
  assert.deepEqual(recover(), { commits: history, approvalCommit: approvalSha });
  assert.throws(() => recover([...history, docsSha]), /exact approved history/);
  assert.throws(() => recover([history[0], ...history.slice(2), docsSha, approvalSha]), /exact approved history/);
  assert.throws(() => recoveryPrefix('v0.15.1', 'Shattermoon/moondesk', [...history, docsSha, approvalSha], () => approvalSha), /exact approved history/);
  assert.equal(recoveryPrefix('v0.15.2', 'Shattermoon/moondesk', history, tagCommand), null);
  assert.equal(recoveryPrefix('v0.15.1', 'other/repo', history, tagCommand), null);
});

test('recovery requires an exact merged main PR with explicit acknowledgement and valid changelog', () => {
  const approval = { number: 75, title: 'Release recovery', body: RECOVERY_ACK + '\n\n## Changelog\n\n- Recover reviewed changes.', merge_commit_sha: approvalSha, state: 'closed', merged_at: '2026-11-28', base: { ref: 'main' } };
  const result = validateRecoveryApproval(recover(), approval);
  assert.deepEqual(result, { commits: history, approvalCommit: approvalSha, prNumber: 75 });
  for (const patch of [{ body: '## Changelog\n\n- Fix.' }, { state: 'open' }, { merge_commit_sha: docsSha }, { base: { ref: 'other' } }, { merged_at: null }]) {
    assert.throws(() => validateRecoveryApproval(recover(), { ...approval, ...patch }), /explicit approval/);
  }
  assert.throws(() => validateRecoveryApproval(recover(), { ...approval, body: RECOVERY_ACK }), /Changelog/);
  const batch = { baseSha: approvalSha, previousTag: 'v0.15.1', prs: [approval], recovery: result };
  assert.notEqual(releaseBatchFingerprint(batch), releaseBatchFingerprint({ ...batch, recovery: { ...result, commits: [] } }));
});

const sha1 = 'a'.repeat(40);
const sha2 = 'b'.repeat(40);
const pr = (number, text) => ({
  number, title: `fix: PR ${number}`, body: `## Changelog\n\n- ${text}`,
  html_url: `https://github.com/Shattermoon/moondesk/pull/${number}`,
  user: { login: 'contributor' },
});

test('first-parent traversal captures every unreleased merge/squash commit in order', () => {
  assert.deepEqual(releaseCommitShas('v0.15.0', sha2, (...args) => {
    assert.deepEqual(args, ['rev-list', '--first-parent', '--reverse', `v0.15.0..${sha2}`]);
    return `${sha1}\n${sha2}`;
  }), [sha1, sha2]);
  assert.deepEqual(releaseCommitShas('', sha2), [sha2]);
});

test('release notes aggregate multiple PRs including skipped earlier releases', () => {
  const notes = renderReleaseNotesBatch([pr(1, 'Old fix.'), pr(2, 'New fix.')], {
    tag: 'v0.15.1', previousTag: 'v0.15.0', repository: 'Shattermoon/moondesk',
  });
  assert.match(notes, /- Old fix\.[\s\S]*- New fix\./);
  assert.match(notes, /#1 fix: PR 1/);
  assert.match(notes, /#2 fix: PR 2/);
});

test('internal-only PRs do not suppress user-facing notes from the same release', () => {
  const notes = renderReleaseNotesBatch([
    { ...pr(1, 'unused'), body: '## Changelog\n\nNo user-visible changelog.' },
    pr(2, 'A visible fix.'),
  ], { tag: 'v0.15.1', repository: 'Shattermoon/moondesk' });
  assert.ok(notes.includes('- A visible fix.'));
  assert.ok(!notes.includes('No user-visible changelog.'));
});

test('metadata fingerprint tracks all PRs and rejects duplicate PRs', () => {
  const original = { baseSha: sha2, previousTag: 'v0.15.0', prs: [pr(1, 'Old.'), pr(2, 'New.')] };
  assert.notEqual(releaseBatchFingerprint(original), releaseBatchFingerprint({ ...original, prs: [pr(1, 'Changed.'), pr(2, 'New.')] }));
  assert.notEqual(releaseBatchFingerprint(original), releaseBatchFingerprint({ ...original, previousTag: 'v0.14.9' }));
  assert.throws(() => releaseBatchFingerprint({ ...original, prs: [pr(1, 'Old.'), pr(1, 'Again.')] }), /Duplicate/);
});

test('only generated version-only release commits may be skipped', () => {
  const check = (author, email, subject, files) => isVersionOnlyReleaseCommit(sha1, (...args) =>
    args[0] === 'show' ? `${author}\n${email}\n${subject}` : files.join('\n'));
  const bot = 'github-actions[bot]';
  const mail = '41898282+github-actions[bot]@users.noreply.github.com';
  const files = ['Cargo.lock', 'Cargo.toml', 'package.json'];
  assert.equal(check(bot, mail, 'chore(release): v0.15.0', files), true);
  assert.equal(check(bot, mail, 'chore(release): v0.15.0', [...files, 'site/assets/changelog.json']), true);
  assert.equal(check('other', mail, 'chore(release): v0.15.0', files), false);
  assert.equal(check(bot, mail, 'chore(release): v0.15.0', [...files, 'src/main.rs']), false);
  assert.equal(check(bot, mail, 'fix: behavior', files), false);
});
