// Publish a readable copy beside the JS bundle. Source documents stay in docs/.
import { randomUUID } from 'node:crypto';
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { basename, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const args = process.argv.slice(2);
if (!args.length || args.length % 2) {
  throw new Error('Usage: node stage-npm-docs.mjs <docs/source.md> <installed-name.md> [...]');
}

const checkout = new URL('../', import.meta.url);
const web = new URL('https://github.com/KonghaYao/peri/blob/main/');
const copies = new Map();
for (let index = 0; index < args.length; index += 2) {
  const source = new URL(args[index], checkout);
  const name = args[index + 1];
  if (!source.href.startsWith(new URL('docs/', checkout).href) ||
      !source.pathname.endsWith('.md') || name !== basename(name) || !name.endsWith('.md')) {
    throw new Error('Expected a Markdown source under docs/ and an output filename');
  }
  copies.set(source.href, name);
}

function portableLinks(markdown, source) {
  // All currently packaged links use standard inline Markdown destinations.
  // Preserve code examples, anchors and external links exactly as authored.
  let fence = '';
  return markdown.split('\n').map((line) => {
    const marker = line.match(/^ {0,3}(`{3,}|~{3,})/)?.[1];
    if (marker) {
      if (!fence) fence = marker;
      else if (marker.startsWith(fence)) fence = '';
      return line;
    }
    if (fence) return line;
    return line.replace(/(\]\()([^\s)]+)(\))/g, (match, open, href, close) => {
      if (/^(?:#|\/|[a-z][\w+.-]*:)/i.test(href)) return match;
      const target = new URL(href, source);
      const suffix = target.search + target.hash;
      target.search = '';
      target.hash = '';
      const installed = copies.get(target.href);
      const link = installed ?? new URL(target.href.slice(checkout.href.length), web).href;
      return open + link + suffix + close;
    });
  }).join('\n');
}

await mkdir('dist', { recursive: true });
for (const [source, name] of copies) {
  const target = join('dist', name);
  const temporary = join(dirname(target), '.' + randomUUID() + '.orig');
  try {
    const content = await readFile(fileURLToPath(source), 'utf8');
    await writeFile(temporary, portableLinks(content, source));
    await rename(temporary, target);
  } finally {
    await rm(temporary, { force: true });
  }
}
