# Piperack documentation site

The Astro website renders the Markdown files in the repository's `docs/` directory. Edit those files to update both GitHub and the website.

From `website/` with Node.js 22.23.4 or later:

```sh
npm ci
npm run dev
npm run build
```

Use `DOCS_BASE=/piperack npm run build` to build for a GitHub Pages project path. Set `DOCS_SITE` to the public origin for a deployed build.
