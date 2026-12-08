import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { releaseMetadataFingerprint, renderReleaseNotesBatch } from './pr-changelog.mjs';

const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trim();
const json = (path) => JSON.parse(readFileSync(path, 'utf8'));

export function releaseBatchFingerprint(batch) {
  if (!batch || !Array.isArray(batch.prs) || !batch.prs.length) throw new Error('Release PR list is empty.');
  const seen = new Set();
  const fingerprints = batch.prs.map((pr) => {
    if (!Number.isSafeInteger(pr.number) || pr.number < 1 || seen.has(pr.number)) throw new Error('Duplicate or invalid release PR.');
    seen.add(pr.number);
    return releaseMetadataFingerprint(pr);
  });
  return createHash('sha256').update(JSON.stringify({ baseSha: batch.baseSha, previousTag: batch.previousTag, fingerprints, ...(batch.recovery ? { recovery: batch.recovery } : {}) })).digest('hex');
}

export function releaseCommitShas(previousTag, baseSha, command = git) {
  if (!/^[0-9a-f]{40}$/.test(baseSha)) throw new Error('Invalid release source SHA.');
  if (previousTag && !/^v\d+\.\d+\.\d+$/.test(previousTag)) throw new Error('Invalid previous release tag.');
  if (!previousTag) return [baseSha];
  const output = command('rev-list', '--first-parent', '--reverse', `${previousTag}..${baseSha}`);
  const commits = output.split(/\s+/).filter(Boolean);
  if (!commits.length || commits.length > 200) throw new Error('Release source has no commits or too many commits to audit.');
  return commits;
}

// One-time, explicitly reviewed recovery of the unreleased history already on main.
// No other tag, commit, ordering, repository, or unreviewed future push is exempt.
const RECOVERY_TAG = 'v0.15.1';
const RECOVERY_TAG_SHA = '5172e590c3c8fa5fb1773c77d685c1b6bde04732';
const RECOVERY_END = '1cbaa187f4b2d48dfb091d754f51f624d66a51a5';
const RECOVERY_DOCS = 'ba7b80e91be5ca863d301f785a72375d3bd98b3b';
const RECOVERY_COMMITS = Object.freeze([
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
  RECOVERY_END,
]);
export const RECOVERY_ACK = `Release history recovery: ${RECOVERY_TAG_SHA}..${RECOVERY_END}`;

export function recoveryPrefix(previousTag, repository, commits, command = git) {
  if (previousTag !== RECOVERY_TAG || repository !== 'Shattermoon/moondesk') return null;
  if (commits[0] !== RECOVERY_COMMITS[0]) return null;
  if (command('rev-parse', `${RECOVERY_TAG}^{}`) !== RECOVERY_TAG_SHA ||
      RECOVERY_COMMITS.some((sha, index) => commits[index] !== sha) ||
      commits[RECOVERY_COMMITS.length] !== RECOVERY_DOCS ||
      !commits[RECOVERY_COMMITS.length + 1]) {
    throw new Error('The historical recovery range is not the exact approved history.');
  }
  return { commits: RECOVERY_COMMITS, approvalCommit: commits[RECOVERY_COMMITS.length + 1] };
}

export function validateRecoveryApproval(recovery, pr) {
  if (!recovery || pr?.merge_commit_sha !== recovery.approvalCommit ||
      pr.state !== 'closed' || !pr.merged_at || pr.base?.ref !== 'main' ||
      !String(pr.body ?? '').split(/\r?\n/).includes(RECOVERY_ACK)) {
    throw new Error('Historical release recovery requires explicit approval in its exact merged PR.');
  }
  releaseMetadataFingerprint(pr);
  return { commits: [...recovery.commits], approvalCommit: recovery.approvalCommit, prNumber: pr.number };
}

export function isVersionOnlyReleaseCommit(sha, command = git) {
  const metadata = command('show', '-s', '--format=%an%n%ae%n%s', sha).split(/\r?\n/);
  if (metadata[0] !== 'github-actions[bot]' ||
      metadata[1] !== '41898282+github-actions[bot]@users.noreply.github.com' ||
      !/^chore\(release\): v\d+\.\d+\.\d+$/.test(metadata[2] ?? '')) return false;
  const files = command('diff-tree', '--no-commit-id', '--name-only', '-r', sha).split(/\r?\n/).filter(Boolean);
  const allowed = new Set(['package.json', 'Cargo.toml', 'Cargo.lock', 'extensions/moondesk-worker-companion/manifest.json', 'site/assets/changelog.json']);
  return files.length >= 3 && files.every((file) => allowed.has(file));
}

function collect(baseSha, repository, outputPath) {
  if (!/^[\w.-]+\/[\w.-]+$/.test(repository)) throw new Error('Invalid GitHub repository.');
  const tags = git('tag', '--merged', baseSha, '--list', 'v[0-9]*', '--sort=-version:refname').split(/\r?\n/);
  const previousTag = tags.find((tag) => /^v\d+\.\d+\.\d+$/.test(tag)) ?? '';
  const prs = [];
  const commits = releaseCommitShas(previousTag, baseSha);
  const recovery = recoveryPrefix(previousTag, repository, commits);
  let approvedRecovery = null;
  for (const commitSha of commits) {
    if (recovery?.commits.includes(commitSha)) continue;
    if (isVersionOnlyReleaseCommit(commitSha)) continue;
    const linked = JSON.parse(execFileSync('gh', ['api', '-H', 'Accept: application/vnd.github+json', `repos/${repository}/commits/${commitSha}/pulls`], { encoding: 'utf8' }));
    const matches = linked.filter((pr) => pr.state === 'closed' && pr.merged_at && pr.base?.ref === 'main' && pr.merge_commit_sha === commitSha);
    if (matches.length !== 1) throw new Error(`Commit ${commitSha} must map to exactly one merged PR; found ${matches.length}.`);
    const pr = JSON.parse(execFileSync('gh', ['api', '-H', 'Accept: application/vnd.github+json', `repos/${repository}/pulls/${matches[0].number}`], { encoding: 'utf8' }));
    if (recovery?.approvalCommit === commitSha) approvedRecovery = validateRecoveryApproval(recovery, pr);
    prs.push(pr);
  }
  if (recovery && !approvedRecovery) throw new Error('Historical recovery PR approval missing.');
  const batch = { baseSha, previousTag, prs, ...(approvedRecovery ? { recovery: approvedRecovery } : {}) };
  releaseBatchFingerprint(batch);
  writeFileSync(outputPath, JSON.stringify(batch), 'utf8');
}

const [action, ...args] = process.argv.slice(2);
if (action === 'collect') collect(args[0], args[1], args[2]);
else if (action === 'fingerprint') process.stdout.write(`${releaseBatchFingerprint(json(args[0]))}\n`);
else if (action === 'render') {
  const batch = json(args[0]);
  const notes = renderReleaseNotesBatch(batch.prs, { tag: args[1], previousTag: batch.previousTag, repository: args[2] });
  writeFileSync(args[3], notes, 'utf8');
} else if (process.argv[1]?.endsWith('release-prs.mjs')) throw new Error('Invalid release-prs action.');
