#!/usr/bin/env node

import { readFileSync, writeFileSync, mkdirSync, existsSync } from "node:fs";
import { dirname } from "node:path";
import { pathToFileURL } from "node:url";

import { NO_USER_VISIBLE_CHANGELOG, markdownLineRecords, validateChangelog } from "./pr-changelog.mjs";

const TAG_RE = /^v\d+\.\d+\.\d+$/;
const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;
const KINDS = ["added", "improved", "fixed"];

function stripMarkdown(text) {
  return String(text ?? "")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

export function parseChangelogBullets(changelog) {
  if (!changelog || changelog.trim() === NO_USER_VISIBLE_CHANGELOG) return [];
  const records = markdownLineRecords(String(changelog).replace(/\r\n?/g, "\n").split("\n"));
  const bullets = [];
  let current = null;
  for (const record of records) {
    const visible = record.visible;
    const item = /^[-*+][ \t]+(\S.*)$/.exec(visible);
    if (item) {
      if (current) bullets.push(stripMarkdown(current));
      current = item[1];
      continue;
    }
    if (current && /^[ \t]+\S/.test(visible)) {
      current += ` ${visible.trim()}`;
      continue;
    }
    if (current) {
      bullets.push(stripMarkdown(current));
      current = null;
    }
  }
  if (current) bullets.push(stripMarkdown(current));
  return bullets;
}

export function classifyBullet(text) {
  const value = String(text ?? "").trim();
  if (/^(added|add|adds|adding|new)\b/i.test(value)) return "added";
  if (/^(fixed|fix|fixes|fixing)\b/i.test(value)) return "fixed";
  return "improved";
}

function asSentence(text) {
  let value = stripMarkdown(text).replace(/\.+$/, "");
  if (!value) return "";
  value = value.charAt(0).toUpperCase() + value.slice(1);
  return `${value}.`;
}

function clipSentence(text, max) {
  const sentence = asSentence(text);
  if (sentence.length <= max) return sentence;
  const cut = sentence.slice(0, Math.max(24, max - 1));
  const space = cut.lastIndexOf(" ");
  return `${(space > 24 ? cut.slice(0, space) : cut).replace(/[,:;]+$/, "")}.`;
}

export function headlineFromPrTitle(title) {
  const trimmed = String(title ?? "").trim();
  if (!trimmed) throw new Error("Pull request title is missing.");
  return clipSentence(
    trimmed.replace(/^(feat|fix|docs|chore|refactor|perf|test|ci|style|build)(\([^)]+\))?(!)?:\s+/i, ""),
    90,
  );
}

export function summaryFromBullets(bullets) {
  if (!bullets.length) throw new Error("Site changelog summary requires at least one bullet.");
  const sentences = bullets.map((bullet) => asSentence(bullet)).filter(Boolean);
  if (sentences.length === 1) return sentences[0].length <= 220 ? sentences[0] : clipSentence(sentences[0], 220);
  const pair = `${sentences[0]} ${sentences[1]}`;
  if (pair.length <= 220) return pair;
  return sentences[0].length <= 220 ? sentences[0] : clipSentence(sentences[0], 220);
}

function tagParts(tag) {
  const match = /^v(\d+)\.(\d+)\.(\d+)$/.exec(tag);
  if (!match) throw new Error(`Invalid site changelog tag: ${tag}`);
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

function compareTags(a, b) {
  const left = tagParts(a);
  const right = tagParts(b);
  for (let i = 0; i < 3; i += 1) {
    if (left[i] !== right[i]) return left[i] - right[i];
  }
  return 0;
}

export function validateSiteChangelog(entries) {
  if (!Array.isArray(entries)) throw new Error("Site changelog must be a JSON array.");
  const seen = new Set();
  for (const entry of entries) {
    if (!entry || typeof entry !== "object") throw new Error("Site changelog entries must be objects.");
    if (!TAG_RE.test(entry.tag)) throw new Error(`Invalid site changelog tag: ${entry.tag}`);
    if (seen.has(entry.tag)) throw new Error(`Duplicate site changelog tag: ${entry.tag}`);
    seen.add(entry.tag);
    if (!DATE_RE.test(entry.date)) throw new Error(`Invalid site changelog date for ${entry.tag}.`);
    if (typeof entry.url !== "string" || !entry.url.startsWith("https://")) {
      throw new Error(`Invalid site changelog url for ${entry.tag}.`);
    }
    if (typeof entry.headline !== "string" || !entry.headline.trim()) {
      throw new Error(`Missing site changelog headline for ${entry.tag}.`);
    }
    if (typeof entry.summary !== "string" || !entry.summary.trim()) {
      throw new Error(`Missing site changelog summary for ${entry.tag}.`);
    }
    if (!Array.isArray(entry.prs) || entry.prs.some((n) => !Number.isInteger(n) || n <= 0)) {
      throw new Error(`Invalid site changelog PR list for ${entry.tag}.`);
    }
    for (const kind of KINDS) {
      if (!Array.isArray(entry[kind])) throw new Error(`Missing ${kind} list for ${entry.tag}.`);
      for (const item of entry[kind]) {
        if (!item || typeof item !== "object" || typeof item.t !== "string" || !item.t.trim()) {
          throw new Error(`Invalid ${kind} bullet for ${entry.tag}.`);
        }
        if (item.pr != null && (!Number.isInteger(item.pr) || item.pr <= 0)) {
          throw new Error(`Invalid ${kind} PR number for ${entry.tag}.`);
        }
      }
    }
  }
  return entries;
}

export function buildSiteChangelogEntry({ tag, date, repository, prs }) {
  if (!TAG_RE.test(tag)) throw new Error("Release tag must use vX.Y.Z form.");
  if (!DATE_RE.test(date)) throw new Error("Site changelog date must use YYYY-MM-DD form.");
  if (!/^[^/\s]+\/[^/\s]+$/.test(repository)) throw new Error("Repository must use owner/name form.");
  if (!Array.isArray(prs) || prs.length === 0) throw new Error("At least one release PR is required.");

  const items = [];
  const prNumbers = [];
  let headlineSource = "";
  for (const pr of prs) {
    const number = Number(pr?.number);
    if (!Number.isInteger(number) || number <= 0) throw new Error("Invalid release PR number.");
    prNumbers.push(number);
    const changelog = validateChangelog(pr.body ?? "");
    const bullets = parseChangelogBullets(changelog);
    if (!headlineSource && bullets.length) headlineSource = String(pr.title ?? "");
    for (const text of bullets) {
      items.push({ t: asSentence(text), pr: number, kind: classifyBullet(text) });
    }
  }

  const bullets = items.map((item) => item.t);
  if (!bullets.length) return null;

  const entry = {
    tag,
    date,
    url: `https://github.com/${repository}/releases/tag/${tag}`,
    headline: headlineFromPrTitle(headlineSource),
    summary: summaryFromBullets(bullets),
    added: items.filter((item) => item.kind === "added").map(({ t, pr }) => ({ t, pr })),
    improved: items.filter((item) => item.kind === "improved").map(({ t, pr }) => ({ t, pr })),
    fixed: items.filter((item) => item.kind === "fixed").map(({ t, pr }) => ({ t, pr })),
    prs: [...new Set(prNumbers)].sort((a, b) => a - b),
  };
  validateSiteChangelog([entry]);
  return entry;
}

export function upsertSiteChangelog(entries, entry) {
  const current = validateSiteChangelog(Array.isArray(entries) ? entries : []);
  if (!entry) return current;
  validateSiteChangelog([entry]);
  const next = [entry, ...current.filter((item) => item.tag !== entry.tag)];
  next.sort((a, b) => {
    if (a.date !== b.date) return a.date < b.date ? 1 : -1;
    return compareTags(b.tag, a.tag);
  });
  return next;
}

function loadJson(path, fallback) {
  if (!path) throw new Error("JSON path is required.");
  if (!existsSync(path)) {
    if (fallback !== undefined) return fallback;
    throw new Error(`Missing JSON file: ${path}`);
  }
  return JSON.parse(readFileSync(path, "utf8"));
}

function writeChangelog(path, entries) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, `${JSON.stringify(validateSiteChangelog(entries), null, 2)}\n`, "utf8");
}

function usage() {
  return [
    "Usage:",
    "  node .github/scripts/site-changelog.mjs validate <site/assets/changelog.json>",
    "  node .github/scripts/site-changelog.mjs upsert <release-prs.json> <tag> <YYYY-MM-DD> <owner/repo> <site/assets/changelog.json>",
  ].join("\n");
}

function main(argv) {
  const [command, ...args] = argv;

  if (command === "validate") {
    const path = args[0];
    const count = validateSiteChangelog(loadJson(path)).length;
    process.stdout.write(`Validated site changelog (${count} releases): ${path}\n`);
    return;
  }

  if (command === "upsert") {
    const [batchPath, tag, date, repository, outputPath] = args;
    if (!outputPath) throw new Error(usage());
    const batch = loadJson(batchPath);
    const entry = buildSiteChangelogEntry({
      tag,
      date,
      repository,
      prs: batch.prs ?? batch,
    });
    const next = upsertSiteChangelog(loadJson(outputPath, []), entry);
    writeChangelog(outputPath, next);
    process.stdout.write(
      entry
        ? `Updated site changelog ${tag} (${entry.added.length} added, ${entry.improved.length} improved, ${entry.fixed.length} fixed).\n`
        : `No user-visible site changelog for ${tag}.\n`,
    );
    return;
  }

  throw new Error(usage());
}

const invokedPath = process.argv[1] ? pathToFileURL(process.argv[1]).href : "";
if (invokedPath === import.meta.url) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
}
