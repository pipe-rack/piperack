import { defineConfig } from 'astro/config';
import { unified } from '@astrojs/markdown-remark';

const base = (process.env.DOCS_BASE ?? '/').replace(/\/+$/, '') || '/';
const repository = 'https://github.com/pipe-rack/piperack';

export default defineConfig({
  site: process.env.DOCS_SITE || undefined,
  base,
  trailingSlash: 'always',
  markdown: { processor: unified({
    remarkPlugins: [() => (tree) => {
      function rewrite(node) {
        if (node.type === 'link') {
          const doc = /^(?:\.\/)?([\w-]+)\.md(#[^\s]+)?$/.exec(node.url);
          if (doc) {
            const route = doc[1] === 'README' ? 'guide' : doc[1];
            node.url = `${base === '/' ? '' : base}/${route}/${doc[2] ?? ''}`;
          } else if (node.url.startsWith('../')) {
            node.url = `${repository}/blob/main/${node.url.slice(3)}`;
          }
        }
        node.children?.forEach(rewrite);
      }

      rewrite(tree);
    }],
  }) },
});
