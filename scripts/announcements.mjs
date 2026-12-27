import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { createInterface } from 'node:readline/promises';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

export const ANNOUNCEMENT_SCHEMA_VERSION = 1;
export const MAX_ANNOUNCEMENTS = 100;
export const MAX_ANNOUNCEMENTS_BYTES = 256 * 1024;
export const DEFAULT_FEED_REL_PATH = 'announcements/announcements.json';

const MAX_TITLE_CHARS = 120;
const MAX_SUMMARY_CHARS = 240;
const MAX_BODY_CHARS = 8000;
const MAX_ACTION_LABEL_CHARS = 40;
const STORE_PDP_URL = 'ms-windows-store://pdp/?PFN=won114514.Glide-Dock_myk48m89yn5ta';

const VALID_LEVELS = new Set(['info', 'warning', 'critical']);
const VALID_CATEGORIES = new Set(['release', 'maintenance', 'security', 'community', 'general']);
const VALID_SURFACES = new Set(['desktop', 'web']);
const VALID_CHANNELS = new Set(['installer', 'portable', 'store']);
const VALID_APP_ACTIONS = new Set(['open_update', 'open_settings', 'open_fonts']);

const ID_RE = /^[a-z0-9][a-z0-9_-]{1,63}$/;
const RFC3339_RE = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(Z|z|[+-]\d{2}:\d{2})$/;
const SEMVER_CORE_RE = /^[vV]?(\d+)\.(\d+)\.(\d+)(?:[-+].*)?$/;

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

function isLeapYear(year) {
  return (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
}

function daysInMonth(year, month) {
  if ([1, 3, 5, 7, 8, 10, 12].includes(month)) return 31;
  if ([4, 6, 9, 11].includes(month)) return 30;
  if (month === 2) return isLeapYear(year) ? 29 : 28;
  return 0;
}

export function parseRfc3339Ms(raw) {
  if (typeof raw !== 'string') return null;
  const s = raw.trim();
  const match = s.match(RFC3339_RE);
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = Number(match[6]);
  if (month < 1 || month > 12 || hour > 23 || minute > 59 || second > 59) return null;
  if (day < 1 || day > daysInMonth(year, month)) return null;
  const tz = match[7];
  if (tz !== 'Z' && tz !== 'z') {
    const tzH = Number(tz.slice(1, 3));
    const tzM = Number(tz.slice(4, 6));
    if (tzH > 23 || tzM > 59) return null;
  }
  const ms = Date.parse(s);
  return Number.isFinite(ms) ? ms : null;
}

export function parseSemverCore(raw) {
  if (typeof raw !== 'string') return null;
  const match = raw.trim().match(SEMVER_CORE_RE);
  if (!match) return null;
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

export function compareSemverCore(a, b) {
  for (let i = 0; i < 3; i++) {
    if (a[i] !== b[i]) return a[i] - b[i];
  }
  return 0;
}

export function isAllowedAnnouncementUrl(url) {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (!trimmed || trimmed.length > 1024 || /[\s\x00-\x1f\x7f]/.test(trimmed)) return false;
  if (trimmed === STORE_PDP_URL) return true;
  if (!trimmed.startsWith('https://')) return false;
  const remainder = trimmed.slice('https://'.length);
  const slashIdx = remainder.indexOf('/');
  const authority = slashIdx === -1 ? remainder : remainder.slice(0, slashIdx);
  const pathAndQuery = slashIdx === -1 ? '' : remainder.slice(slashIdx);
  if (authority.includes('@') || authority.includes(':')) return false;
  const host = authority.toLowerCase();
  if (host !== 'github.com' && host !== 'cnb.cool') return false;
  const pathOnly = pathAndQuery.split(/[?#]/)[0];
  if (pathOnly.includes('\\') || pathOnly.split('/').some(seg => seg === '..')) return false;
  const lower = pathOnly.toLowerCase();
  return lower === '/won114514' || lower.startsWith('/won114514/');
}

export function isSafeWebPath(value) {
  if (typeof value !== 'string') return false;
  const trimmed = value.trim();
  return (
    trimmed.length > 0 &&
    trimmed.length <= 256 &&
    trimmed.startsWith('/') &&
    !trimmed.startsWith('//') &&
    !trimmed.includes('\\') &&
    !/[\s\x00-\x1f\x7f]/.test(trimmed)
  );
}

export function validateFeed(feed) {
  const errors = [];
  if (!feed || typeof feed !== 'object' || Array.isArray(feed)) {
    return ['公告文件根节点必须是 JSON 对象'];
  }
  const serializedBytes = Buffer.byteLength(JSON.stringify(feed), 'utf8');
  if (serializedBytes > MAX_ANNOUNCEMENTS_BYTES) {
    errors.push(`公告文件体积超出上限：${serializedBytes} > ${MAX_ANNOUNCEMENTS_BYTES} 字节`);
  }
  if (feed.schema_version !== ANNOUNCEMENT_SCHEMA_VERSION) {
    errors.push(`schema_version 必须为 ${ANNOUNCEMENT_SCHEMA_VERSION}，当前为 ${String(feed.schema_version)}`);
  }
  if (parseRfc3339Ms(feed.updated_at) === null) {
    errors.push(`updated_at 不是有效的 RFC 3339 时间：${String(feed.updated_at)}`);
  }
  if (!Array.isArray(feed.announcements)) {
    errors.push('announcements 必须是数组');
    return errors;
  }
  if (feed.announcements.length > MAX_ANNOUNCEMENTS) {
    errors.push(`公告数量超出上限：${feed.announcements.length} > ${MAX_ANNOUNCEMENTS}`);
  }

  const seenIds = new Set();
  for (let i = 0; i < feed.announcements.length; i++) {
    const item = feed.announcements[i];
    const prefix = `announcements[${i}]`;
    if (!item || typeof item !== 'object' || Array.isArray(item)) {
      errors.push(`${prefix} 必须是对象`);
      continue;
    }
    if (typeof item.id !== 'string' || !ID_RE.test(item.id)) {
      errors.push(`${prefix}.id 无效（需匹配 ^[a-z0-9][a-z0-9_-]{1,63}$）：${String(item.id)}`);
    } else if (seenIds.has(item.id)) {
      errors.push(`${prefix}.id 重复：${item.id}`);
    } else {
      seenIds.add(item.id);
    }

    if (typeof item.title !== 'string' || !item.title.trim()) {
      errors.push(`${prefix}.title 不能为空`);
    } else if ([...item.title].length > MAX_TITLE_CHARS) {
      errors.push(`${prefix}.title 超过 ${MAX_TITLE_CHARS} 字符`);
    }

    if (typeof item.summary !== 'string' || !item.summary.trim()) {
      errors.push(`${prefix}.summary 不能为空`);
    } else if ([...item.summary].length > MAX_SUMMARY_CHARS) {
      errors.push(`${prefix}.summary 超过 ${MAX_SUMMARY_CHARS} 字符`);
    }

    if (typeof item.body !== 'string') {
      errors.push(`${prefix}.body 必须是字符串`);
    } else if ([...item.body].length > MAX_BODY_CHARS) {
      errors.push(`${prefix}.body 超过 ${MAX_BODY_CHARS} 字符`);
    }

    if (!VALID_LEVELS.has(item.level)) {
      errors.push(`${prefix}.level 无效：${String(item.level)}`);
    }
    if (!VALID_CATEGORIES.has(item.category)) {
      errors.push(`${prefix}.category 无效：${String(item.category)}`);
    }
    if (typeof item.pinned !== 'boolean') {
      errors.push(`${prefix}.pinned 必须是布尔值`);
    }
    if (typeof item.popup !== 'boolean') {
      errors.push(`${prefix}.popup 必须是布尔值`);
    }
    if (typeof item.revoked !== 'boolean') {
      errors.push(`${prefix}.revoked 必须是布尔值`);
    }

    if (parseRfc3339Ms(item.published_at) === null) {
      errors.push(`${prefix}.published_at 不是有效的 RFC 3339 时间：${String(item.published_at)}`);
    }

    let startsMs = null;
    if (item.starts_at !== null && item.starts_at !== undefined) {
      startsMs = parseRfc3339Ms(item.starts_at);
      if (startsMs === null) {
        errors.push(`${prefix}.starts_at 不是有效的 RFC 3339 时间：${String(item.starts_at)}`);
      }
    }
    let expiresMs = null;
    if (item.expires_at !== null && item.expires_at !== undefined) {
      expiresMs = parseRfc3339Ms(item.expires_at);
      if (expiresMs === null) {
        errors.push(`${prefix}.expires_at 不是有效的 RFC 3339 时间：${String(item.expires_at)}`);
      }
    }
    if (startsMs !== null && expiresMs !== null && startsMs >= expiresMs) {
      errors.push(`${prefix} 的 starts_at 必须早于 expires_at`);
    }

    const target = item.target;
    if (!target || typeof target !== 'object' || Array.isArray(target)) {
      errors.push(`${prefix}.target 必须是对象`);
    } else {
      if (!Array.isArray(target.surfaces) || target.surfaces.some(s => !VALID_SURFACES.has(s))) {
        errors.push(`${prefix}.target.surfaces 含无效端值`);
      }
      if (!Array.isArray(target.channels) || target.channels.some(c => !VALID_CHANNELS.has(c))) {
        errors.push(`${prefix}.target.channels 含无效渠道值`);
      }
      let minVer = null;
      if (target.min_version !== null && target.min_version !== undefined) {
        minVer = parseSemverCore(target.min_version);
        if (!minVer) errors.push(`${prefix}.target.min_version 不是有效 SemVer`);
      }
      let maxVer = null;
      if (target.max_version !== null && target.max_version !== undefined) {
        maxVer = parseSemverCore(target.max_version);
        if (!maxVer) errors.push(`${prefix}.target.max_version 不是有效 SemVer`);
      }
      if (minVer && maxVer && compareSemverCore(minVer, maxVer) > 0) {
        errors.push(`${prefix}.target.min_version 不能大于 max_version`);
      }
    }

    if (item.action !== null && item.action !== undefined) {
      const action = item.action;
      if (typeof action !== 'object' || Array.isArray(action)) {
        errors.push(`${prefix}.action 必须是对象或 null`);
      } else {
        if (typeof action.label !== 'string' || !action.label.trim()) {
          errors.push(`${prefix}.action.label 不能为空`);
        } else if ([...action.label].length > MAX_ACTION_LABEL_CHARS) {
          errors.push(`${prefix}.action.label 超过 ${MAX_ACTION_LABEL_CHARS} 字符`);
        }
        const hasApp = action.app_action !== null && action.app_action !== undefined;
        const hasWeb = action.web_path !== null && action.web_path !== undefined;
        const hasUrl = action.url !== null && action.url !== undefined;
        if (hasApp && !VALID_APP_ACTIONS.has(action.app_action)) {
          errors.push(`${prefix}.action.app_action 无效：${String(action.app_action)}`);
        }
        if (hasWeb && !isSafeWebPath(action.web_path)) {
          errors.push(`${prefix}.action.web_path 不安全：${String(action.web_path)}`);
        }
        if (hasUrl && !isAllowedAnnouncementUrl(action.url)) {
          errors.push(`${prefix}.action.url 不在允许的白名单内：${String(action.url)}`);
        }
        if (!hasApp && !hasWeb && !hasUrl) {
          errors.push(`${prefix}.action 至少需要指定 app_action、web_path 或 url 之一`);
        }
      }
    }
  }
  return errors;
}

export function loadFeed(filePath) {
  const raw = readFileSync(filePath, 'utf8');
  return JSON.parse(raw);
}

export function writeFeedAtomic(filePath, feed) {
  const errors = validateFeed(feed);
  if (errors.length > 0) {
    throw new Error(`公告校验失败：\n- ${errors.join('\n- ')}`);
  }
  mkdirSync(path.dirname(filePath), { recursive: true });
  const tmpPath = `${filePath}.${process.pid}.tmp`;
  writeFileSync(tmpPath, `${JSON.stringify(feed, null, 2)}\n`, 'utf8');
  renameSync(tmpPath, filePath);
}

export function announcementStatus(item, nowMs = Date.now()) {
  if (item.revoked) return '已撤回';
  const startsMs = item.starts_at ? parseRfc3339Ms(item.starts_at) : null;
  if (startsMs !== null && nowMs < startsMs) return '未生效';
  const expiresMs = item.expires_at ? parseRfc3339Ms(item.expires_at) : null;
  if (expiresMs !== null && nowMs >= expiresMs) return '已过期';
  return '生效中';
}

export function nowIsoUtc(date = new Date()) {
  return date.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

export function slugifyId(title, date = new Date()) {
  const ym = date.toISOString().slice(0, 7);
  const slug = String(title ?? '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40);
  return `${ym}-${slug || 'notice-' + date.toISOString().slice(8, 10) + date.toISOString().slice(11, 13)}`;
}

export function createAnnouncement(feed, input, now = new Date()) {
  const ts = nowIsoUtc(now);
  const entry = {
    id: input.id || slugifyId(input.title, now),
    title: String(input.title ?? '').trim(),
    summary: String(input.summary ?? '').trim(),
    body: String(input.body ?? '').replace(/\r\n/g, '\n').trim(),
    level: input.level || 'info',
    category: input.category || 'general',
    pinned: Boolean(input.pinned),
    popup: Boolean(input.popup),
    published_at: input.published_at || ts,
    starts_at: input.starts_at ?? null,
    expires_at: input.expires_at ?? null,
    revoked: false,
    target: {
      surfaces: input.surfaces?.length ? input.surfaces : ['desktop', 'web'],
      channels: input.channels?.length ? input.channels : ['installer', 'portable', 'store'],
      min_version: input.min_version ?? null,
      max_version: input.max_version ?? null,
    },
    action: input.action_label
      ? {
          label: String(input.action_label).trim(),
          app_action: input.action_app ?? null,
          web_path: input.action_web_path ?? null,
          url: input.action_url ?? null,
        }
      : null,
  };
  const next = {
    schema_version: ANNOUNCEMENT_SCHEMA_VERSION,
    updated_at: ts,
    announcements: [entry, ...(feed.announcements ?? [])],
  };
  const errors = validateFeed(next);
  if (errors.length > 0) {
    throw new Error(`新公告校验失败：\n- ${errors.join('\n- ')}`);
  }
  return { feed: next, entry };
}

export function expireAnnouncement(feed, id, now = new Date()) {
  const ts = nowIsoUtc(now);
  const next = structuredClone(feed);
  const target = next.announcements.find(item => item.id === id);
  if (!target) throw new Error(`找不到公告 ID：${id}`);
  target.expires_at = ts;
  if (target.starts_at) {
    const s = parseRfc3339Ms(target.starts_at);
    const e = parseRfc3339Ms(ts);
    if (s !== null && e !== null && s >= e) {
      target.starts_at = nowIsoUtc(new Date(e - 1000));
    }
  }
  next.updated_at = ts;
  const errors = validateFeed(next);
  if (errors.length > 0) throw new Error(`过期操作校验失败：${errors.join('；')}`);
  return next;
}

export function revokeAnnouncement(feed, id, now = new Date()) {
  const ts = nowIsoUtc(now);
  const next = structuredClone(feed);
  const target = next.announcements.find(item => item.id === id);
  if (!target) throw new Error(`找不到公告 ID：${id}`);
  target.revoked = true;
  next.updated_at = ts;
  const errors = validateFeed(next);
  if (errors.length > 0) throw new Error(`撤回操作校验失败：${errors.join('；')}`);
  return next;
}

export function listAnnouncements(feed, { activeOnly = false, nowMs = Date.now() } = {}) {
  return (feed.announcements ?? [])
    .map(item => ({
      id: item.id,
      status: announcementStatus(item, nowMs),
      level: item.level,
      pinned: item.pinned,
      popup: item.popup,
      title: item.title,
      published_at: item.published_at,
      expires_at: item.expires_at,
      version_range:
        item.target?.min_version || item.target?.max_version
          ? `${item.target.min_version ?? '*'}..${item.target.max_version ?? '*'}`
          : 'all',
    }))
    .filter(row => !activeOnly || row.status === '生效中');
}

function defaultRunGit(args, cwd, token) {
  const env = { ...process.env, GIT_TERMINAL_PROMPT: '0', GCM_INTERACTIVE: 'never' };
  const fullArgs = token
    ? [
        '-c',
        'credential.helper=',
        '-c',
        'credential.helper=!f() { if test "$1" = get; then printf "%s\\n" "username=cnb" "password=$CNB_TOKEN"; fi; }; f',
        ...args,
      ]
    : args;
  if (token) env.CNB_TOKEN = token;
  return execFileSync('git', fullArgs, {
    cwd,
    encoding: 'utf8',
    timeout: 120000,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
}

export function publishAnnouncements({
  repoRoot = REPO_ROOT,
  feedPath = path.join(REPO_ROOT, DEFAULT_FEED_REL_PATH),
  branch = 'main',
  message = 'chore(announcements): publish official announcement update',
  dryRun = false,
  pushCnb = false,
  cnbRepository = 'won114514/Glide-Dock',
  cnbToken = process.env.CNB_TOKEN,
  syncHomepage = false,
  homepageDir = path.resolve(REPO_ROOT, '..', 'Glide-dock-homepage'),
  runGit = (args, token) => defaultRunGit(args, repoRoot, token),
  runSyncHomepage = () =>
    execFileSync(process.execPath, ['scripts/sync-content.mjs'], {
      cwd: homepageDir,
      stdio: 'inherit',
    }),
  log = console.log,
}) {
  if (!/^[A-Za-z0-9_./-]+$/.test(branch) || branch.includes('..')) {
    throw new Error(`非法分支名：${branch}`);
  }
  const feed = loadFeed(feedPath);
  const errors = validateFeed(feed);
  if (errors.length > 0) {
    throw new Error(`发布前校验失败：\n- ${errors.join('\n- ')}`);
  }

  const relPath = path.relative(repoRoot, feedPath).replaceAll('\\', '/');
  if (relPath !== DEFAULT_FEED_REL_PATH) {
    throw new Error(`发布仅允许操作 ${DEFAULT_FEED_REL_PATH}，当前为 ${relPath}`);
  }

  const stagedRaw = runGit(['diff', '--cached', '--name-only']);
  const stagedFiles = stagedRaw
    .split(/\r?\n/)
    .map(s => s.trim())
    .filter(Boolean);
  const unrelatedStaged = stagedFiles.filter(f => f !== DEFAULT_FEED_REL_PATH);
  if (unrelatedStaged.length > 0) {
    throw new Error(
      `检测到无关的已暂存文件，已中止提交以保护工作区：\n- ${unrelatedStaged.join('\n- ')}`,
    );
  }

  if (syncHomepage) {
    if (dryRun) {
      log(`[dry-run] 将在 ${homepageDir} 执行 sync-content.mjs`);
    } else {
      runSyncHomepage();
    }
  }

  const diffStat = runGit(['status', '--porcelain', '--', DEFAULT_FEED_REL_PATH]);
  if (dryRun) {
    log(`[dry-run] 校验通过（${feed.announcements.length} 条公告）`);
    log(`[dry-run] 目标文件状态：${diffStat || '无未提交改动'}`);
    log(`[dry-run] 将提交：${message}`);
    log(`[dry-run] 将推送至 origin/${branch}${pushCnb ? ` 与 cnb.cool/${cnbRepository}` : ''}`);
    return { dryRun: true, committed: false, count: feed.announcements.length };
  }

  let committed = false;
  if (diffStat) {
    runGit(['add', '--', DEFAULT_FEED_REL_PATH]);
    runGit(['commit', '--only', DEFAULT_FEED_REL_PATH, '-m', message]);
    committed = true;
    log(`已提交 ${DEFAULT_FEED_REL_PATH}：${message}`);
  } else {
    log(`${DEFAULT_FEED_REL_PATH} 没有未提交改动，跳过 commit`);
  }

  runGit(['push', 'origin', `HEAD:refs/heads/${branch}`]);
  log(`已推送至 origin/${branch}`);

  if (pushCnb) {
    if (!cnbToken) {
      throw new Error('开启 --push-cnb 时需要提供 CNB_TOKEN 环境变量');
    }
    try {
      runGit(['push', `https://cnb.cool/${cnbRepository}.git`, `HEAD:refs/heads/${branch}`], cnbToken);
      log(`已推送至 CNB：${cnbRepository} (${branch})`);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new Error(cnbToken ? msg.replaceAll(cnbToken, '[redacted]') : msg);
    }
  }

  return { dryRun: false, committed, count: feed.announcements.length };
}

async function promptInteractive(defaults) {
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try {
    const title = defaults.title || (await rl.question('公告标题: ')).trim();
    const summary = defaults.summary || (await rl.question('公告摘要: ')).trim();
    const body = defaults.body || (await rl.question('公告正文（支持 \\n 换行与 - 列表）: ')).trim().replaceAll('\\n', '\n');
    const level = defaults.level || (await rl.question('级别 [info/warning/critical] (默认 info): ')).trim() || 'info';
    const category = defaults.category || (await rl.question('分类 [release/maintenance/security/community/general] (默认 general): ')).trim() || 'general';
    const id = defaults.id || (await rl.question(`公告 ID (默认 ${slugifyId(title)}): `)).trim();
    return { ...defaults, id, title, summary, body, level, category };
  } finally {
    rl.close();
  }
}

function splitCsv(raw) {
  if (!raw) return undefined;
  return raw
    .split(',')
    .map(s => s.trim())
    .filter(Boolean);
}

async function main() {
  const args = process.argv.slice(2);
  const cmd = args[0];
  const rest = args.slice(1);
  if (!cmd || cmd === '--help' || cmd === '-h') {
    console.log(
      `Glide-Dock 官方公告 CLI 工具\n\n` +
        `用法:\n` +
        `  node scripts/announcements.mjs validate [--file <path>]\n` +
        `  node scripts/announcements.mjs list [--active | --all]\n` +
        `  node scripts/announcements.mjs new [--id ...] [--title ...] [--summary ...] [--body ... | --body-file <path>] ...\n` +
        `  node scripts/announcements.mjs expire <id>\n` +
        `  node scripts/announcements.mjs revoke <id>\n` +
        `  node scripts/announcements.mjs sync-homepage [--homepage-dir <path>]\n` +
        `  node scripts/announcements.mjs publish [--dry-run] [--push-cnb] [--sync-homepage] [--branch main] [--message "..."]`,
    );
    return;
  }

  const defaultFeedPath = path.join(REPO_ROOT, DEFAULT_FEED_REL_PATH);

  if (cmd === 'validate') {
    const { values } = parseArgs({ args: rest, options: { file: { type: 'string' } } });
    const targetPath = values.file ? path.resolve(values.file) : defaultFeedPath;
    const feed = loadFeed(targetPath);
    const errors = validateFeed(feed);
    if (errors.length > 0) {
      console.error(`公告校验失败（${targetPath}）：\n- ${errors.join('\n- ')}`);
      process.exitCode = 1;
      return;
    }
    console.log(`公告校验通过：${feed.announcements.length} 条记录（${targetPath}）`);
    return;
  }

  if (cmd === 'list') {
    const { values } = parseArgs({
      args: rest,
      options: {
        active: { type: 'boolean', default: false },
        all: { type: 'boolean', default: false },
        file: { type: 'string' },
      },
    });
    const targetPath = values.file ? path.resolve(values.file) : defaultFeedPath;
    const rows = listAnnouncements(loadFeed(targetPath), { activeOnly: values.active && !values.all });
    if (rows.length === 0) {
      console.log('暂无符合条件的公告。');
      return;
    }
    for (const r of rows) {
      const flags = [r.pinned ? '置顶' : '', r.popup ? '弹窗' : ''].filter(Boolean).join(',');
      console.log(
        `[${r.status}] ${r.id} | ${r.level} | ${r.version_range}${flags ? ` | ${flags}` : ''} | ${r.title}`,
      );
    }
    return;
  }

  if (cmd === 'new') {
    const { values } = parseArgs({
      args: rest,
      options: {
        file: { type: 'string' },
        id: { type: 'string' },
        title: { type: 'string' },
        summary: { type: 'string' },
        body: { type: 'string' },
        'body-file': { type: 'string' },
        level: { type: 'string' },
        category: { type: 'string' },
        pinned: { type: 'boolean', default: false },
        popup: { type: 'boolean', default: false },
        'starts-at': { type: 'string' },
        'expires-at': { type: 'string' },
        'min-version': { type: 'string' },
        'max-version': { type: 'string' },
        surfaces: { type: 'string' },
        channels: { type: 'string' },
        'action-label': { type: 'string' },
        'action-app': { type: 'string' },
        'action-web-path': { type: 'string' },
        'action-url': { type: 'string' },
      },
    });
    const targetPath = values.file ? path.resolve(values.file) : defaultFeedPath;
    let body = values.body ?? '';
    if (values['body-file']) {
      body = readFileSync(path.resolve(values['body-file']), 'utf8');
    }
    let input = {
      id: values.id,
      title: values.title,
      summary: values.summary,
      body,
      level: values.level,
      category: values.category,
      pinned: values.pinned,
      popup: values.popup,
      starts_at: values['starts-at'] ?? null,
      expires_at: values['expires-at'] ?? null,
      min_version: values['min-version'] ?? null,
      max_version: values['max-version'] ?? null,
      surfaces: splitCsv(values.surfaces),
      channels: splitCsv(values.channels),
      action_label: values['action-label'],
      action_app: values['action-app'] ?? null,
      action_web_path: values['action-web-path'] ?? null,
      action_url: values['action-url'] ?? null,
    };
    if (!input.title || !input.summary) {
      if (!process.stdin.isTTY) {
        throw new Error('非交互模式下必须提供 --title 与 --summary');
      }
      input = await promptInteractive(input);
    }
    const feed = existsSync(targetPath)
      ? loadFeed(targetPath)
      : { schema_version: ANNOUNCEMENT_SCHEMA_VERSION, updated_at: nowIsoUtc(), announcements: [] };
    const { feed: next, entry } = createAnnouncement(feed, input);
    writeFeedAtomic(targetPath, next);
    console.log(`已创建公告：${entry.id}`);
    return;
  }

  if (cmd === 'expire') {
    const id = rest[0];
    if (!id) throw new Error('用法：expire <id>');
    const next = expireAnnouncement(loadFeed(defaultFeedPath), id);
    writeFeedAtomic(defaultFeedPath, next);
    console.log(`已将公告标记为过期：${id}`);
    return;
  }

  if (cmd === 'revoke') {
    const id = rest[0];
    if (!id) throw new Error('用法：revoke <id>');
    const next = revokeAnnouncement(loadFeed(defaultFeedPath), id);
    writeFeedAtomic(defaultFeedPath, next);
    console.log(`已紧急撤回公告：${id}`);
    return;
  }

  if (cmd === 'sync-homepage') {
    const { values } = parseArgs({ args: rest, options: { 'homepage-dir': { type: 'string' } } });
    const homepageDir = values['homepage-dir']
      ? path.resolve(values['homepage-dir'])
      : path.resolve(REPO_ROOT, '..', 'Glide-dock-homepage');
    execFileSync(process.execPath, ['scripts/sync-content.mjs'], {
      cwd: homepageDir,
      stdio: 'inherit',
    });
    return;
  }

  if (cmd === 'publish') {
    const { values } = parseArgs({
      args: rest,
      options: {
        'dry-run': { type: 'boolean', default: false },
        'push-cnb': { type: 'boolean', default: false },
        'sync-homepage': { type: 'boolean', default: false },
        branch: { type: 'string', default: 'main' },
        message: { type: 'string' },
        'homepage-dir': { type: 'string' },
      },
    });
    publishAnnouncements({
      dryRun: values['dry-run'],
      pushCnb: values['push-cnb'],
      syncHomepage: values['sync-homepage'],
      branch: values.branch,
      message: values.message ?? 'chore(announcements): publish official announcement update',
      homepageDir: values['homepage-dir']
        ? path.resolve(values['homepage-dir'])
        : path.resolve(REPO_ROOT, '..', 'Glide-dock-homepage'),
    });
    return;
  }

  throw new Error(`未知子命令：${cmd}`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    await main();
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    const token = process.env.CNB_TOKEN;
    console.error(token ? message.replaceAll(token, '[redacted]') : message);
    process.exitCode = 1;
  }
}
