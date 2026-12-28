# Ord Forms

An optional, workspace-activated native plugin for Ord CMS. Install this
manifest alongside an Ord binary containing the `ord:forms` bridge, then
activate **Forms** under **Plugins** in each workspace. A manifest alone
cannot add backend functionality to an older executable. This plugin does
not grant database or networking access to WASM plugins.

## Build And Use

From the repository root:

```sh
cargo build --locked
npm run build:css
```

Restart with the rebuilt executable. Startup creates the prefixed Forms
tables idempotently using Ord's existing schema initialization.

1. Activate **Forms** in the workspace's Plugins screen.
2. Open **Forms > Add Form**.
3. Add fields from the palette, open a field card to configure it, and
   drag its handle or use Move up / Move down to reorder.
4. Configure messages, storage, spam checks, and optional emails.
5. Publish the form. Draft forms neither render nor accept submissions.
6. Add a **Form** block to a collection's Content blocks field and select
   the form. No custom block JSON is required.

All Forms supports editing, duplication with fresh field IDs, publishing,
unpublishing, and explicitly confirmed deletion. Deleting a form also
deletes its submissions. Deactivation hides the public forms but retains
definitions and unexpired submissions.

## Builder

Supported types: text, email, phone, number, textarea, select, radio,
checkboxes, date, hidden, consent, heading, and paragraph.

Each field has an immutable random ID and a unique machine name. Labels,
placeholders, help, required state, defaults, and 25/50/100 percent widths
are configurable. Validation supports minimum/maximum lengths, allowed
character rules, number ranges, and date ranges. Options use one
`value | Label` per line. Checkbox defaults use one option value per line.
Consent is never checked by default. Headings use the label; paragraphs
use the default-value text. Hidden fields use their configured server-side
value, never a trusted visitor-supplied value.

The builder requires JavaScript. Public forms work without JavaScript,
including server validation; JavaScript adds inline errors and success
feedback. Saves are revision-checked to prevent overwriting another editor.
Forms are limited to 64 fields and 100 options per choice field; requests
are bounded to 128 KB.

## Themes

Developers can place a numeric form ID directly in any entry template,
header, or footer:

```html
{{form:12}}
```

The Form content block stores `{"type":"form","form_id":"12"}`.
Its default renders the selected form. To wrap it, add `blocks/form.html`
(or the flat `block-form.html`) to the theme:

```html
<section class="contact-section">
  {{form:form_id}}
</section>
```

The helper also works in custom block partials, resolving the name after
`form:` from the block's values before trying a numeric literal.

Form references are resolved in the current workspace, not globally.
Deleted, inactive, or draft forms are omitted. Up to 20 form instances
are rendered per entry page. Every instance has distinct accessible IDs
and a single-use token, including repeated forms.

The public stylesheet supplies **structure only** (grid, responsive widths,
and accessible error outlines), not colors, fonts, or input/button skins.
Theme authors can style:

- `.ord-form`, `.ord-form-fields`, `.ord-form-field`
- `.ord-form-field--email` (or another field type)
- `.ord-form-width-25`, `.ord-form-width-50`, `.ord-form-width-100`
- `.ord-form-choice`, `.ord-form-help`, `.ord-form-required`
- `.ord-form-error`, `.ord-form-status`, `.ord-form-success`
- `.ord-form-submit`, `[aria-invalid="true"]`, `[aria-busy="true"]`

Do not nest a form helper inside an HTML `<form>`. Pages containing forms
are private/non-cacheable because tokens are visitor-specific.

## Email

Ord includes a small reusable `MailService` interface in `src/mail.rs`.
The initial adapter hands plain-text MIME messages to an existing local
sendmail-compatible MTA; it is not a second SMTP implementation.

Server configuration:

```dotenv
ORD_SENDMAIL_PATH=/usr/sbin/sendmail
ORD_MAIL_FROM=forms@example.com
```

Use a sender domain authorized by your hosting provider, including its
SPF/DKIM configuration. Paths must be absolute and the executable must
exist. Do not configure mail by passing shell commands. Transport
configuration is server-only; From is never taken from submitted input.

Per-form settings include recipient, subject, sender name, reply-to,
plain-text body, and a submitter confirmation. The confirmation recipient
must be a required email field. Reply-to can be a fixed address or a single
email-field variable, such as `{{fields.email}}`.

Available variables:

```text
{{form.name}}
{{fields.email}}
{{fields.first_name}}
{{submission.id}}
{{all_fields}}
```

Field variables use machine names, not labels. Unknown variables are
rejected when saving. Values are substituted in one pass and cannot
introduce new variables. Headers reject control characters; MIME headers
and bodies are encoded separately.

Email delivery has a 15-second timeout per message and bounded concurrency.
Stored submissions report disabled, pending, sent, partial, or failed.
`sent` means the local transport accepted the message, not inbox delivery.
There are no automatic retries or durable mail queue in this first adapter;
an interrupted send may remain pending. Keep storage enabled if responses
must survive transport failures. Storage can only be disabled when an
administrator notification is enabled. Non-storing forms return an error
when that notification cannot be handed to the transport.

## Submissions And Privacy

The workspace owner can filter by form and inclusive UTC dates, search,
view details, mark read/unread, delete with confirmation, and export.
Each submission keeps the original form name and a snapshot of stable
field IDs, names, labels, option labels, and values. Renaming/removing
fields does not rewrite history.

CSV exports preserve those snapshots in long format (one row per field),
quote values, and neutralize spreadsheet formulas. Exports use the same
filters and authorization as the overview. A single export is bounded to
10,000 submissions / 16 MB; narrow filters for larger datasets.

Settings default to 90 retention days, configurable from 1 to 3650 with
explicit confirmation. Expired submissions are excluded from details,
search, and exports immediately and permanently purged hourly, even if
the plugin is deactivated. Cleanup also expires request tokens and abuse
counters. Backups and sent emails have separate retention policies; they
are not erased by this cleanup.

Submission records contain no IP addresses, browser headers, or referrer.
Transient abuse counters use hashed network-peer keys expiring after ten
minutes. Database backups contain personal data and must remain private.
Use TLS and host/disk/database access controls in production.

## Security And Deployment

- Admin routes require an authenticated workspace owner, active plugin,
  CSRF token, and matching workspace ID on mutations.
- Public posts require exact same-origin checks, a first-party HttpOnly
  SameSite cookie and matching CSRF value, and a single-use database token
  tied to the cookie, form, and form revision (expires after one hour).
- Submission and definition changes serialize on the form row. A stale
  schema, replay, missing consent, unknown choice, duplicate scalar
  parameter, or invalid field never produces a submission.
- Rate limiting always applies: 10 submission attempts per ten minutes
  per workspace/network peer, shared across forms. Standalone form views
  and entry pages embedding forms are limited to 60 per ten minutes. Configurable spam checks add a
  honeypot and a two-second minimum fill time.
- Forwarded IP headers are deliberately not trusted. With a reverse proxy
  the network peer may be shared by all visitors: configure real-client
  rate limiting at your trusted proxy too and account for the backend
  workspace limit before high-volume deployment.
- SQL parameters are bound; text is validated and escaped at rendering
  boundaries. User content is never executable HTML or mail headers.
- Existing CSP remains intact: scripts/styles are served from local
  asset routes and require no inline scripts or styles.

Tables: `forms`, `form_fields`, `form_submissions`, `form_settings`,
`form_tokens`, `form_rate_limits`. All use `TABLE_PREFIX`, InnoDB, and Ord's
existing startup initialization, backup scope, and workspace ownership.

## Verification

```sh
cargo test --locked
cargo check --locked
cargo clippy --locked --all-targets
node --check src/assets/js/forms-builder.js
node --check src/assets/js/forms.js
```

An explicitly ignored persistence test checks prefixed schema initialization,
workspace isolation, validation, replay prevention, field snapshots, stale
revision handling, read state, duplication, draft visibility, CSV export,
rate limits, deactivation, and retention. It creates only test fixtures and
does not send mail. Use **only a dedicated disposable database** whose name
ends in `_test`:

```sh
TEST_DATABASE_URL='mysql://user:password@127.0.0.1/ord_forms_test' \
  cargo test --locked mysql_forms_persistence_isolation_replay_retention_and_export \
  -- --ignored --nocapture
```
