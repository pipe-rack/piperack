type Doc = {
  slug: string;
  title: string;
  source: string;
  Content: import('astro').MarkdownInstance<Record<string, unknown>>['Content'];
};

const sources = import.meta.glob<import('astro').MarkdownInstance<Record<string, unknown>>>(
  '../../docs/*.md',
  { eager: true },
);
const files = ['README', 'installation', 'configuration', 'usage', 'dependencies', 'upgrading', 'architecture', 'testing'];

export const docs: Doc[] = files.map((file) => {
  const { Content, getHeadings, rawContent } = sources[`../../docs/${file}.md`];
  return {
    slug: file === 'README' ? 'guide' : file,
    title: getHeadings()[0]?.text ?? file,
    source: rawContent(),
    Content,
  };
});

export function pathFor(slug = ''): string {
  return `${import.meta.env.BASE_URL.replace(/\/$/, '')}/${slug ? slug + '/' : ''}`;
}
