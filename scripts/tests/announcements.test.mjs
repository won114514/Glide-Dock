import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  ANNOUNCEMENT_SCHEMA_VERSION,
  DEFAULT_FEED_REL_PATH,
  MAX_ANNOUNCEMENTS_BYTES,
  announcementStatus,
  createAnnouncement,
  expireAnnouncement,
  isAllowedAnnouncementUrl,
  listAnnouncements,
  loadFeed,
  publishAnnouncements,
  revokeAnnouncement,
  validateFeed,
  writeFeedAtomic,
} from '../announcements.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..', '..');

function makeTempDir(name) {
  const dir = path.join(REPO_ROOT, 'target', 'test-data', name);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function emptyFeed() {
  return {
    schema_version: ANNOUNCEMENT_SCHEMA_VERSION,
    updated_at: '2026-12-27T08:00:00Z',
    announcements: [],
  };
}

test('repository canonical announcements.json validates cleanly', () => {
  const feed = loadFeed(path.join(REPO_ROOT, DEFAULT_FEED_REL_PATH));
  assert.deepEqual(validateFeed(feed), []);
});

test('validateFeed rejects duplicate IDs, bad dates, inverted ranges, and unsafe URLs', () => {
  const base = createAnnouncement(
    emptyFeed(),
    {
      id: '2026-12-valid',
      title: 'Valid',
      summary: 'Summary',
      body: 'Body text',
      level: 'warning',
      category: 'security',
      pinned: true,
      popup: true,
      starts_at: '2026-12-27T08:00:00Z',
      expires_at: '2026-12-28T08:00:00Z',
      min_version: '0.6.0',
      max_version: '0.6.9',
      action_label: 'Check',
      action_url: 'https://github.com/won114514/Glide-Dock',
    },
    new Date('2026-12-27T08:00:00Z'),
  ).feed;
  assert.deepEqual(validateFeed(base), []);

  const dup = structuredClone(base);
  dup.announcements.push(structuredClone(dup.announcements[0]));
  assert.ok(validateFeed(dup).some(e => e.includes('重复')));

  const badDate = structuredClone(base);
  badDate.announcements[0].starts_at = '2025-02-29T00:00:00Z';
  assert.ok(validateFeed(badDate).some(e => e.includes('starts_at')));

  const invertedTime = structuredClone(base);
  invertedTime.announcements[0].starts_at = '2026-12-29T00:00:00Z';
  assert.ok(validateFeed(invertedTime).some(e => e.includes('早于')));

  const invertedVer = structuredClone(base);
  invertedVer.announcements[0].target.min_version = '1.0.0';
  assert.ok(validateFeed(invertedVer).some(e => e.includes('min_version')));

  for (const badUrl of [
    'javascript:alert(1)',
    'file:///C:/Windows/win.ini',
    'http://github.com/won114514/Glide-Dock',
    'https://evil.example/won114514/Glide-Dock',
    'https://github.com/other/repo',
  ]) {
    assert.equal(isAllowedAnnouncementUrl(badUrl), false, `should reject ${badUrl}`);
  }

  const huge = structuredClone(base);
  huge.announcements[0].body = 'x'.repeat(MAX_ANNOUNCEMENTS_BYTES);
  assert.ok(validateFeed(huge).some(e => e.includes('体积超出上限')));
});

test('create, list, expire, and revoke lifecycle works atomically', () => {
  const dir = makeTempDir('announcements-cli-lifecycle');
  const feedPath = path.join(dir, 'announcements.json');
  const now = new Date('2026-12-27T10:00:00Z');
  const { feed } = createAnnouncement(
    emptyFeed(),
    {
      id: '2026-12-test-1',
      title: 'Test Notice',
      summary: 'Test summary',
      body: '- Line 1',
      level: 'info',
      category: 'general',
    },
    now,
  );
  writeFeedAtomic(feedPath, feed);
  const loaded = loadFeed(feedPath);
  assert.equal(announcementStatus(loaded.announcements[0], now.getTime()), '生效中');

  const expired = expireAnnouncement(loaded, '2026-12-test-1', new Date('2026-12-27T11:00:00Z'));
  assert.equal(
    announcementStatus(expired.announcements[0], Date.parse('2026-12-27T11:00:00Z')),
    '已过期',
  );
  assert.equal(listAnnouncements(expired, { activeOnly: true, nowMs: Date.parse('2026-12-27T11:00:00Z') }).length, 0);

  const revoked = revokeAnnouncement(loaded, '2026-12-test-1', new Date('2026-12-27T11:00:00Z'));
  assert.equal(announcementStatus(revoked.announcements[0], now.getTime()), '已撤回');

  fs.rmSync(dir, { recursive: true, force: true });
});

test('publishAnnouncements refuses unrelated staged files and supports dry-run', () => {
  const calls = [];
  assert.throws(
    () =>
      publishAnnouncements({
        dryRun: true,
        runGit: args => {
          calls.push(args);
          if (args[0] === 'diff') return 'app/src/main.rs\n';
          return '';
        },
      }),
    /无关的已暂存文件/,
  );

  const dryCalls = [];
  const res = publishAnnouncements({
    dryRun: true,
    log: () => {},
    runGit: args => {
      dryCalls.push(args);
      if (args[0] === 'diff') return '';
      if (args[0] === 'status') return ' M announcements/announcements.json';
      return '';
    },
  });
  assert.equal(res.dryRun, true);
  assert.equal(res.committed, false);
  assert.ok(dryCalls.every(args => args[0] !== 'commit' && args[0] !== 'push'));
});
