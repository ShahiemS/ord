# Ord SEO — example plugin

Adds per-entry meta title, meta description and OG image fields, plus
Open Graph, Twitter Card tags and linked JSON-LD to public pages. Includes a
sidebar link, a dashboard widget, and a `{{plugin:word_count}}` template
variable.

Per-entry fields (all optional, shown on every entry form):

- **Meta title** — overrides the rendered `<title>` and `og:title`
- **Meta description** — `<meta name="description">`, `og:description`,
  `twitter:description` (falls back to the workspace default)
- **OG image** — media picker; emits absolute `og:image`/`twitter:image`
  URLs and switches `twitter:card` to `summary_large_image` (falls back to
  the workspace default image)

Workspace settings: default description, Twitter handle, a default OG
image, an XML sitemap toggle with per-collection include/exclude, and a
robots.txt toggle with optional custom rules, LocalBusiness details and
site-wide structured data. Settings use General, Social, Sitemap, Robots,
Local, Structured data and Breadcrumbs tabs via `section`. Sidebar categories
separate Search & sharing, Crawling and Structured data.

## Structured data

Enable **website and page schemas** in the Structured data tab to emit a
single schema.org `@graph`:

- `WebSite`: website name (defaults to site title), URL, language and publisher.
- `WebPage`: current canonical URL, title, description, saved creation/update
  dates, website reference and primary image when available.
- `Organization` or `Person`: choose the publisher type, name and logo/photo.
  An organization defaults to the business/site name; a person requires an
  explicit name. An enabled LocalBusiness shares the organization node
  instead of generating a duplicate identity.
- `ImageObject`: images use absolute canonical-domain URLs and are linked
  from the publisher, page or LocalBusiness. Reused images are deduplicated.

LocalBusiness can still be enabled independently. All nodes use stable `@id`
references, and JSON-LD is escaped for safe embedding in an HTML script.

**Breadcrumbs** has its own **Enable BreadcrumbList** switch, independent of
website/page schemas, and an optional homepage label. It uses only published
homepage/ancestor entries plus the current page. Flat pages still emit a
single current-page item; no parent links are invented. Google breadcrumb
rich results require at least two items, so assign a published homepage or
parent page for that eligibility. Collection prefixes are not assumed to
be published landing pages. The switch adds JSON-LD only, not a visible
breadcrumb bar, and starts off until explicitly enabled.

## llms.txt

The **LLMs** tab enables `/llms.txt` (also `/sites/{workspace_id}/llms.txt`
for preview). Leave Custom Markdown empty to generate a guide using the site
title, default description, up to 100 published pages and enabled sitemap,
or provide a complete custom Markdown body. Disabled files return 404.
The `llms` plugin hook returns `{"text": "..."}`; the host serves it as
`text/plain; charset=utf-8`. This optional convention does not enforce
crawler access or guarantee AI indexing. Plugin settings allow up to 64
fields; entry fields retain their 32-field limit.

## 404 page

Themes can ship an optional `404.html` part (listed on the theme's Files
list). When the active theme has one, missing public pages render that
template with the usual `{{title}}`, `{{site_title}}`, `{{header}}`,
`{{footer}}`, `{{menu:slug}}`, `{{site:key}}` and `{{plugin:name}}` tokens,
plus `theme.head`/`theme.footer` hook output. Otherwise Ord falls back to
its built-in 404 page.

The **404 page title** setting (General tab) changes the `{{title}}` text —
default "Page not found" — via the `not_found` hook returning
`{"title": "..."}`.

## 404 Monitor

Enable **404 monitoring** under Diagnostics to record missing public GET/HEAD
requests. Requests are grouped by path with hit counts and first/last-seen UTC
timestamps. Query strings, IP addresses, referrers, admin routes and admin
assets are excluded. Workspace preview prefixes are removed from recorded
paths. Localhost uses the single-workspace fallback; other unknown hosts are
not attributed to a workspace.

The read-only `not_found_log` settings field shows the latest 100 paths and
totals. Storage is capped at 1,000 distinct paths per workspace/plugin;
existing paths continue accumulating hits at the cap. Turning the monitor
off preserves existing logs. Nothing is imported retroactively.

Plugins opt in through `request.not_found`, returning `{"record": true}`.
The host stores events in prefixed `plugin_not_found` records scoped to the
workspace and plugin. Logging failures do not change the original response.
This does not create redirects or alter the site's 404 page.

## Build the WASM module

```bash
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

The output is `target/wasm32-unknown-unknown/release/ord_seo.wasm`.
Copy it next to the manifest as `plugin.wasm`:

```bash
cp target/wasm32-unknown-unknown/release/ord_seo.wasm plugin.wasm
```

## Editor assets

`assets/editor.js` powers the live SERP/social previews in the entry editor
and `assets/editor.css` styles them; both are declared via `editor_assets` in
`plugin.toml`. The CSS is generated with Tailwind from `styles/editor.css`:

```bash
npm run build:plugin-css   # from the repository root
```

Ship the compiled `assets/` folder inside the plugin ZIP — the host serves it
under `/plugins/ord-seo/assets/` and injects the tags on the entry editor.

## Install

Package the plugin directory into a ZIP — either flat or inside a single
top-level folder:

```bash
zip -r ord-seo.zip ord-seo/    # ord-seo/ contains plugin.toml + plugin.wasm
```

Then in Ord admin: **Plugins → Install plugin → choose the ZIP → Activate**.

Or drop the folder into the app's `plugins/` directory — plugins are
discovered automatically, then activate per workspace from the Plugins page.

## Hook ABI

The host calls each exported function as `fn(ptr, len) -> i64`:

- `alloc(len) -> ptr` must be exported so the host can write JSON input.
- Input is `{"plugin": "<id>", "settings": {...}, "data": <hook payload>}`.
- Return `(output_ptr << 32) | output_len`, or `0` for no output.
- Transform hooks (`content.before_save`, `content.before_render`) must return
  a JSON object that replaces `data`.
- `theme.head`, `theme.footer`, `admin.dashboard` return `{"html": "..."}`.
- `admin.navigation` returns `[{"label": "...", "url": "/ord-manage/..."}]`.
- `sitemap` is called when the site serves `/sitemap.xml` (domain requests
  and the `/sites/{id}` preview) with `{"domain": ..., "entries": [{"url",
  "path", "collection", "title", "updated", "image"}]}`; return
  `{"xml": "..."}`. The first non-empty output wins; no output means no
  sitemap (404).
- `robots` is called for `/robots.txt` with `{"domain": ...}`; return
  `{"text": "..."}` for the file body (`text/plain`).
- Any extra `fn_*` export is callable from themes as `{{plugin:name}}` and
  returns a raw string.
- Optional host import `env.ord_log(ptr, len)` writes to the server log.

Hooks run inside a fuel-limited sandbox with no WASI: traps and infinite loops
cannot take Ord down, they just skip the plugin output for that call.

## Manifest fields

- `[plugin]` — `id`, `name`, `description`, `version`, `author`,
  `min_ord_version` (semver), `entrypoint` (default `plugin.wasm`),
  `preview` (optional, space- or comma-separated — `"serp"` adds a Google
  search-result preview bound to the plugin's `seo_title`/`seo_description`
  fields; `"social"` adds Facebook/WhatsApp and X card previews bound to its
  `og_title`/`og_description`/`og_image` fields), `editor_assets` (optional,
  up to 8 `.css`/`.js` filenames inside the plugin's `assets/` folder, loaded
  on the entry editor whenever the plugin's fields are shown — served from
  `/plugins/{id}/assets/{file}`)
- `[[nav]]` — sidebar links, must point under `/ord-manage/`; items are
  indented under the Plugins entry and support `[[nav.children]]` for
  nested links (e.g. `?tab=social` deep-links a settings tab)
- `[[settings.fields]]` — shown on the plugin's settings page, stored per
  workspace (`key`, `label`, `kind`, `hint`); fields with a `section` are
  grouped into tabs, `?tab=<section>` preselects one. Settings fields may
  also use `kind = "collections"`, a checkbox list of the workspace's
  collections stored as a comma-separated list of ids (absent = never
  saved, `""` = none selected)
- Within a settings tab, `group` adds a titled, responsive field group.
  Set `group_hint` on its first field to explain the group.
- Set `category` on a tab's first settings field to add a sidebar category
  heading before that tab. Adjacent tabs with the same category share it.
- Settings-only `kind = "select"` renders a dropdown using its `options`
  array. `kind = "opening_hours"` renders opening/closing time inputs
  for one day, stored under the original field key as `HH:MM-HH:MM`.
  Both empty means closed; incomplete or invalid times are rejected.
- `[[fields]]` — extra entry fields added to every collection, stored in the
  entry's data as `plugin_{id}_{key}`. Rendered as a separate card under the
  entry editor, grouped into tabs by `section` (e.g. `section = "Meta"`)

Field `kind` must be one of Ord's field kinds: `text`, `long_text`, `number`,
`date`, `boolean`, `url`, `media`, `rich_text`.
