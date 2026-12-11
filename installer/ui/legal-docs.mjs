import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const VIRTUAL_ID = 'virtual:legal-docs';
const RESOLVED_VIRTUAL_ID = '\0' + VIRTUAL_ID;

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');

function parseInlineRuns(text) {
  const runs = [];
  const pattern = /(`[^`]+`|\*\*[^*]+\*\*|\[([^\]]+)\]\(([^)]+)\))/g;
  let cursor = 0;

  for (const match of text.matchAll(pattern)) {
    const idx = match.index ?? 0;
    if (idx > cursor) {
      runs.push({ type: 'text', text: text.slice(cursor, idx) });
    }
    const token = match[0];
    if (token.startsWith('`')) {
      runs.push({ type: 'code', text: token.slice(1, -1) });
    } else if (token.startsWith('**')) {
      runs.push({ type: 'bold', text: token.slice(2, -2) });
    } else {
      const label = match[2];
      const href = match[3];
      runs.push({ type: 'text', text: label });
      if (href && /^https?:\/\//i.test(href) && label !== href) {
        runs.push({ type: 'text', text: `（` });
        runs.push({ type: 'code', text: href });
        runs.push({ type: 'text', text: `）` });
      }
    }
    cursor = idx + token.length;
  }

  if (cursor < text.length) {
    runs.push({ type: 'text', text: text.slice(cursor) });
  }

  return runs.length > 0 ? runs : [{ type: 'text', text }];
}

function parseTableRow(line) {
  return line
    .trim()
    .replace(/^\|/, '')
    .replace(/\|$/, '')
    .split('|')
    .map((cell) => cell.trim());
}

function isTableSeparator(line) {
  const cells = parseTableRow(line);
  return cells.length > 0 && cells.every((cell) => /^:?-{3,}:?$/.test(cell));
}

function parseLegalMarkdown(markdown) {
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const titleLine = lines.find((line) => line.startsWith('# ')) ?? '# Document';
  const title = titleLine.replace(/^#\s+/, '').trim();

  const meta = [];
  let cursor = lines.indexOf(titleLine) + 1;
  while (cursor < lines.length && lines[cursor].trim() !== '---') {
    const trimmed = lines[cursor].trim();
    if (trimmed.startsWith('> ')) {
      meta.push(parseInlineRuns(trimmed.replace(/^>\s?/, '').trim()));
    } else if (trimmed) {
      meta.push(parseInlineRuns(trimmed));
    }
    cursor++;
  }
  if (cursor < lines.length && lines[cursor].trim() === '---') {
    cursor++;
  }

  const blocks = [];
  const body = lines.slice(cursor);
  let i = 0;

  while (i < body.length) {
    const raw = body[i];
    const line = raw.trim();

    if (!line || line === '---') {
      i++;
      continue;
    }

    if (line.startsWith('## ')) {
      blocks.push({ type: 'heading', level: 2, runs: parseInlineRuns(line.replace(/^##\s+/, '').trim()) });
      i++;
      continue;
    }

    if (line.startsWith('### ')) {
      blocks.push({ type: 'heading', level: 3, runs: parseInlineRuns(line.replace(/^###\s+/, '').trim()) });
      i++;
      continue;
    }

    if (line.startsWith('|') && i + 1 < body.length && isTableSeparator(body[i + 1])) {
      const headers = parseTableRow(line).map(parseInlineRuns);
      i += 2;
      const rows = [];
      while (i < body.length && body[i].trim().startsWith('|')) {
        rows.push(parseTableRow(body[i]).map(parseInlineRuns));
        i++;
      }
      blocks.push({ type: 'table', headers, rows });
      continue;
    }

    if (/^\d+\.\s+/.test(line)) {
      const items = [];
      while (i < body.length && /^\d+\.\s+/.test(body[i].trim())) {
        const runs = parseInlineRuns(body[i].trim().replace(/^\d+\.\s+/, ''));
        i++;
        const subItems = [];
        while (i < body.length && /^\s+-\s+/.test(body[i])) {
          subItems.push(parseInlineRuns(body[i].trim().replace(/^-\s+/, '')));
          i++;
        }
        items.push({ runs, subItems });
      }
      blocks.push({ type: 'ordered-list', items });
      continue;
    }

    if (line.startsWith('- ')) {
      const items = [];
      while (i < body.length && body[i].trim().startsWith('- ')) {
        items.push({ runs: parseInlineRuns(body[i].trim().replace(/^-\s+/, '')), subItems: [] });
        i++;
      }
      blocks.push({ type: 'unordered-list', items });
      continue;
    }

    const paraLines = [];
    while (i < body.length) {
      const curr = body[i].trim();
      if (
        !curr ||
        curr === '---' ||
        curr.startsWith('## ') ||
        curr.startsWith('### ') ||
        curr.startsWith('|') ||
        curr.startsWith('- ') ||
        /^\d+\.\s+/.test(curr)
      ) {
        break;
      }
      paraLines.push(curr);
      i++;
    }
    blocks.push({ type: 'paragraph', runs: parseInlineRuns(paraLines.join(' ')) });
  }

  return { title, meta, blocks };
}

export function legalDocs() {
  const files = [
    path.join(REPO_ROOT, 'docs', 'USER_AGREEMENT.md'),
    path.join(REPO_ROOT, 'docs', 'PRIVACY_POLICY.md'),
    path.join(REPO_ROOT, 'LICENSE-MIT'),
    path.join(REPO_ROOT, 'LICENSE-APACHE'),
  ];

  return {
    name: 'installer-legal-docs',
    resolveId(id) {
      if (id === VIRTUAL_ID) return RESOLVED_VIRTUAL_ID;
      return null;
    },
    async load(id) {
      if (id !== RESOLVED_VIRTUAL_ID) return null;
      for (const file of files) {
        this.addWatchFile(file);
      }
      const [termsMd, privacyMd, mitText, apacheText] = await Promise.all(
        files.map((file) => readFile(file, 'utf8')),
      );
      const payload = {
        terms: parseLegalMarkdown(termsMd),
        privacy: parseLegalMarkdown(privacyMd),
        licenses: {
          mit: mitText.replaceAll('\r\n', '\n').trim(),
          apache: apacheText.replaceAll('\r\n', '\n').trim(),
        },
      };
      return `export default ${JSON.stringify(payload)};`;
    },
  };
}
