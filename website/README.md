# Piperack documentation site

The Astro website renders the Markdown files in the repository's `docs/` directory. Edit those files to update both GitHub and the website.

From `website/` with Node.js 22.23.4 or later:

```sh
npm ci
npm run dev
npm run build
```

Use `DOCS_BASE=/piperack npm run build` to build for a GitHub Pages project path. Set `DOCS_SITE` to the public origin for a deployed build.

The repository's Documentation workflow builds the site and checks links on pull requests and pushes to `main` that change the docs. To publish for the first time, set the repository’s Pages source to GitHub Actions. Run the workflow manually with **Publish to GitHub Pages** selected. The publish run uses the configured Pages address.
