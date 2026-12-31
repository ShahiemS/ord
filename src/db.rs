use std::sync::OnceLock;

const TABLES: &[&str] = &[
    "users",
    "sessions",
    "password_resets",
    "workspaces",
    "content_types",
    "content_fields",
    "content_entries",
    "content_entry_relations",
    "menus",
    "media_assets",
    "media_previews",
    "media_filenames",
    "site_fields",
    "workspace_plugins",
    "workspace_ai_credentials",
    "workspace_places_credentials",
    "workspace_serpapi_credentials",
    "workspace_mail_credentials",
    "business_import_batches",
    "business_import_sources",
    "plugin_not_found",
    "forms",
    "form_fields",
    "form_submissions",
    "form_settings",
    "form_recaptcha",
    "form_tokens",
    "form_rate_limits",
];

const CONSTRAINTS: &[&str] = &["fk_current_workspace", "workspace_homepage_entry"];

static PREFIX: OnceLock<String> = OnceLock::new();

pub fn set_prefix(prefix: String) {
    let _ = PREFIX.set(prefix);
}

pub fn prefix() -> &'static str {
    PREFIX.get().map_or("", String::as_str)
}

pub fn table(name: &str) -> String {
    format!("{}{}", prefix(), name)
}

pub fn sql(query: &str) -> String {
    let prefix = prefix();
    if prefix.is_empty() {
        return query.to_owned();
    }
    let mut out = query.to_owned();
    for name in TABLES.iter().chain(CONSTRAINTS) {
        if out.contains(name) {
            out = replace_word(&out, name, prefix);
        }
    }
    out
}

fn replace_word(haystack: &str, name: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(haystack.len() + prefix.len() * 2);
    let mut i = 0;
    while let Some(pos) = haystack[i..].find(name) {
        let start = i + pos;
        let end = start + name.len();
        let before_ok = haystack[..start]
            .bytes()
            .last()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == b'_'));
        let after_ok = haystack[end..]
            .bytes()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == b'_'));
        out.push_str(&haystack[i..start]);
        if before_ok && after_ok {
            out.push_str(prefix);
        }
        out.push_str(name);
        i = end;
    }
    out.push_str(&haystack[i..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_whole_words_only() {
        set_prefix("ord_".to_owned());
        assert_eq!(
            sql(
                "SELECT id FROM business_import_batches JOIN business_import_sources ON business_import_batches.id = ?"
            ),
            "SELECT id FROM ord_business_import_batches JOIN ord_business_import_sources ON ord_business_import_batches.id = ?"
        );
        assert_eq!(
            sql("SELECT api_key FROM workspace_places_credentials WHERE workspace_plugin_id = ?"),
            "SELECT api_key FROM ord_workspace_places_credentials WHERE workspace_plugin_id = ?"
        );
        assert_eq!(
            sql("SELECT api_key FROM workspace_ai_credentials WHERE workspace_id = ?"),
            "SELECT api_key FROM ord_workspace_ai_credentials WHERE workspace_id = ?"
        );
        assert_eq!(
            sql("SELECT resend_key FROM workspace_mail_credentials WHERE workspace_id = ?"),
            "SELECT resend_key FROM ord_workspace_mail_credentials WHERE workspace_id = ?"
        );
        assert_eq!(
            sql("SELECT id FROM users JOIN workspaces ON users.id = workspaces.owner_id"),
            "SELECT id FROM ord_users JOIN ord_workspaces ON ord_users.id = ord_workspaces.owner_id"
        );
        assert_eq!(
            sql("ALTER TABLE users ADD CONSTRAINT fk FOREIGN KEY (id) REFERENCES workspaces(id)"),
            "ALTER TABLE ord_users ADD CONSTRAINT fk FOREIGN KEY (id) REFERENCES ord_workspaces(id)"
        );
        assert_eq!(
            sql(
                "ALTER TABLE users ADD CONSTRAINT fk_current_workspace FOREIGN KEY (current_workspace_id) REFERENCES workspaces(id)"
            ),
            "ALTER TABLE ord_users ADD CONSTRAINT ord_fk_current_workspace FOREIGN KEY (current_workspace_id) REFERENCES ord_workspaces(id)"
        );
        assert_eq!(
            sql("SELECT path FROM plugin_not_found WHERE workspace_id = ? AND plugin_id = ?"),
            "SELECT path FROM ord_plugin_not_found WHERE workspace_id = ? AND plugin_id = ?"
        );
        assert_eq!(
            sql(
                "SELECT f.id FROM forms f JOIN form_fields ff ON ff.form_id = f.id JOIN form_submissions s ON s.form_id = f.id JOIN form_settings c ON c.workspace_id = f.workspace_id JOIN form_tokens t ON t.form_id = f.id JOIN form_rate_limits r ON r.key_hash = t.token_hash"
            ),
            "SELECT f.id FROM ord_forms f JOIN ord_form_fields ff ON ff.form_id = f.id JOIN ord_form_submissions s ON s.form_id = f.id JOIN ord_form_settings c ON c.workspace_id = f.workspace_id JOIN ord_form_tokens t ON t.form_id = f.id JOIN ord_form_rate_limits r ON r.key_hash = t.token_hash"
        );
    }

    #[test]
    fn leaves_partial_words_and_unknown_tables() {
        set_prefix("ord_".to_owned());
        assert_eq!(
            sql("SELECT TABLE_NAME FROM information_schema.COLUMNS WHERE TABLE_NAME = 'users'"),
            "SELECT TABLE_NAME FROM information_schema.COLUMNS WHERE TABLE_NAME = 'ord_users'"
        );
        assert_eq!(
            sql("SELECT user_id, menu_items FROM menus"),
            "SELECT user_id, menu_items FROM ord_menus"
        );
    }

    #[test]
    fn named_table() {
        set_prefix("ord_".to_owned());
        assert_eq!(table("content_entries"), "ord_content_entries");
    }
}
