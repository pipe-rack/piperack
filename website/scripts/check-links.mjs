import { readdir, readFile, stat } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../dist/', import.meta.url));
const base = (process.env.DOCS_BASE ?? '').replace(/\/$/, '');
const origin = 'https://docs.invalid';
const cache = new Map();
const broken = [];
let checked = 0;

async function fileAt(path) {
  try {
    return (await stat(path)).isDirectory() ? join(path, 'index.html') : path;
  } catch {
    return path;
  }
}

async function check(reference, from, current) {
  if (/^(?:[\w+.-]+:|\/\/)/.test(reference)) return;
  const url = new URL(reference, current);
  if (url.origin !== origin || !url.pathname.startsWith(base + '/')) {
    broken.push([from, reference]);
    return;
  }
  const destination = await fileAt(join(root, decodeURIComponent(url.pathname.slice(base.length))));
  let contents = cache.get(destination);
  if (contents === undefined) {
    try {
      contents = await readFile(destination, 'utf8');
    } catch {
      contents = null;
    }
    cache.set(destination, contents);
  }
  const hash = decodeURIComponent(url.hash.slice(1));
  if (contents === null || (hash && !contents.includes('id="' + hash + '"'))) {
    broken.push([from, reference]);
  }
  checked += 1;
}

for (const entry of await readdir(root, { recursive: true })) {
  if (!entry.endsWith('.html')) continue;
  const url = origin + base + '/' + entry.replace(/index\.html$/, '');
  const contents = await readFile(join(root, entry), 'utf8');
  for (const [, reference] of contents.matchAll(/\b(?:href|src|data-index)="([^"]+)"/g)) {
    await check(reference, entry, url);
  }
}

if (broken.length) {
  for (const [file, reference] of broken) console.error(file + ' → ' + reference);
  process.exitCode = 1;
} else {
  console.log('Checked ' + checked + ' local references.');
}
