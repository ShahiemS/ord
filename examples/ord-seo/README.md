# Ord SEO — example plugin

Adds `<meta name="description">`, keywords, Open Graph and Twitter tags to
public pages, per-entry SEO fields, a sidebar link, a dashboard widget, and a
`{{plugin:word_count}}` template variable.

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
- Any extra `fn_*` export is callable from themes as `{{plugin:name}}` and
  returns a raw string.
- Optional host import `env.ord_log(ptr, len)` writes to the server log.

Hooks run inside a fuel-limited sandbox with no WASI: traps and infinite loops
cannot take Ord down, they just skip the plugin output for that call.

## Manifest fields

- `[plugin]` — `id`, `name`, `description`, `version`, `author`,
  `min_ord_version` (semver), `entrypoint` (default `plugin.wasm`)
- `[[nav]]` — sidebar links, must point under `/ord-manage/`
- `[[settings.fields]]` — shown on the plugin's settings page, stored per
  workspace (`key`, `label`, `kind`, `hint`)
- `[[fields]]` — extra entry fields added to every collection, stored in the
  entry's data as `plugin_{id}_{key}`

Field `kind` must be one of Ord's field kinds: `text`, `long_text`, `number`,
`date`, `boolean`, `url`, `media`, `rich_text`.
