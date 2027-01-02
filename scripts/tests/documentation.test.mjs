import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile, readdir, stat } from 'node:fs/promises';

const root = new URL('../../', import.meta.url);
const load = path => readFile(new URL(path, root), 'utf8');

test('the release publisher has a note for the workspace version and every indexed release', async () => {
  const workspace = (await load('Cargo.toml')).split('[workspace.package]')[1].split('\n[')[0];
  const version = workspace.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
  assert.ok(version);
  const index = await load('docs/README.md');
  const references = [...index.matchAll(/\]\(releases\/(v[\d.]+\.md)\)/g)].map(m => m[1]);
  assert.ok(references.includes('v' + version + '.md'), 'missing current release in the documentation index');
  const published = (await readdir(new URL('docs/releases/', root))).filter(name => /^v[\d.]+\.md$/.test(name));
  assert.deepEqual(references.sort(), published.sort());
  for (const file of references) {
    assert.ok((await load('docs/releases/' + file)).trim(), 'empty release note ' + file);
  }
});

test('guide links, preview images and installer documents resolve locally', async () => {
  const guides = (await readdir(new URL('docs/', root))).filter(name => name.endsWith('.md'));
  for (const required of ['USER_AGREEMENT.md', 'PRIVACY_POLICY.md', 'README.md']) {
    assert.ok(guides.includes(required), required);
  }
  for (const path of ['README.md', 'preview/README.md', ...guides.map(name => 'docs/' + name)]) {
    const body = await load(path);
    assert.ok(body.trim(), 'empty guide ' + path);
    for (const match of body.matchAll(/(?:\]\(|<img\s+src=")([^"\s)]+)/g)) {
      const link = match[1];
      if (/^[a-z]+:|^#/i.test(link)) continue;
      const target = new URL(link, new URL(path, root));
      assert.ok(target.href.startsWith(root.href), path + ' links outside the repository');
      assert.ok((await stat(target)).isFile(), path + ' -> ' + link);
    }
  }
});
