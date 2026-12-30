//! Only the public key and action are rendered. Verification is server-side.
use super::*;

pub(super) fn action(workspace: u64, form: u64) -> String {
    format!("ord_form_{workspace}_{form}")
}

pub(super) async fn settings(
    pool: &MySqlPool,
    workspace: u64,
) -> Result<Option<(String, u8)>, Response> {
    database(
        sqlx::query_as(&crate::db::sql(
            "SELECT site_key, minimum_score FROM form_recaptcha WHERE workspace_id = ?",
        ))
        .bind(workspace)
        .fetch_optional(pool)
        .await,
    )
}

fn valid_key(key: &str) -> bool {
    (20..=128).contains(&key.len())
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub(super) async fn save(
    pool: &MySqlPool,
    workspace: u64,
    values: &Values,
) -> Result<(), Response> {
    let get = |key: &str| values.get(key).map_or("", String::as_str).trim();
    if get("remove_keys") == "1" {
        let mut tx = database(pool.begin().await)?;
        // Serialize removal with publication of protected forms.
        database(
            sqlx::query(&crate::db::sql(
                "SELECT workspace_id FROM form_recaptcha WHERE workspace_id = ? FOR UPDATE",
            ))
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await,
        )?;
        let in_use = database(
            sqlx::query(&crate::db::sql(
                "SELECT id FROM forms WHERE workspace_id = ? AND status = 'published'
             AND JSON_UNQUOTE(JSON_EXTRACT(settings, '$.recaptcha')) = 'true' LIMIT 1",
            ))
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await,
        )?;
        if in_use.is_some() {
            return Err(failure(
                StatusCode::CONFLICT,
                "Turn off reCAPTCHA on published forms before removing the keys.",
            ));
        }
        database(
            sqlx::query(&crate::db::sql(
                "DELETE FROM form_recaptcha WHERE workspace_id = ?",
            ))
            .bind(workspace)
            .execute(&mut *tx)
            .await,
        )?;
        database(tx.commit().await)?;
        return Ok(());
    }
    let site = get("site_key");
    let secret = get("secret_key");
    let score = get("minimum_score")
        .parse::<u8>()
        .ok()
        .filter(|n| (1..=10).contains(n))
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Choose a minimum reCAPTCHA score."))?;
    if !valid_key(site) || (!secret.is_empty() && (!valid_key(secret) || site == secret)) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Enter a valid reCAPTCHA v3 site key and a separate secret key.",
        ));
    }
    if secret.is_empty() {
        // Never pair a new site key with an unrelated saved secret.
        let mut tx = database(pool.begin().await)?;
        let current: Option<String> = database(
            sqlx::query_scalar(&crate::db::sql(
                "SELECT site_key FROM form_recaptcha WHERE workspace_id = ? FOR UPDATE",
            ))
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await,
        )?;
        if current.as_deref() != Some(site) {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Enter the matching secret key when setting or changing the site key.",
            ));
        }
        database(
            sqlx::query(&crate::db::sql(
                "UPDATE form_recaptcha SET minimum_score = ? WHERE workspace_id = ?",
            ))
            .bind(score)
            .bind(workspace)
            .execute(&mut *tx)
            .await,
        )?;
        database(tx.commit().await)?;
    } else {
        database(sqlx::query(&crate::db::sql(
            "INSERT INTO form_recaptcha (workspace_id, site_key, secret_key, minimum_score) VALUES (?, ?, ?, ?)
             ON DUPLICATE KEY UPDATE site_key = VALUES(site_key), secret_key = VALUES(secret_key), minimum_score = VALUES(minimum_score)"
        )).bind(workspace).bind(site).bind(secret).bind(score).execute(pool).await)?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Assessment {
    success: bool,
    hostname: Option<String>,
    action: Option<String>,
    score: Option<f64>,
    #[serde(default, rename = "error-codes")]
    errors: Vec<String>,
}

impl Assessment {
    fn accepts(&self, host: &str, action: &str, minimum: u8) -> bool {
        self.success
            && self.errors.is_empty()
            && self
                .hostname
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(host))
            && self.action.as_deref() == Some(action)
            && (1..=10).contains(&minimum)
            && self
                .score
                .is_some_and(|score| (f64::from(minimum) / 10.0..=1.0).contains(&score))
    }
}

async fn assess(secret: &str, token: &str) -> Option<Assessment> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    let mut response = client
        .post("https://www.google.com/recaptcha/api/siteverify")
        .form(&[("secret", secret), ("response", token)])
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 16_384 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

pub(super) async fn verify(
    pool: &MySqlPool,
    workspace: u64,
    form: u64,
    host: &str,
    token: &str,
) -> bool {
    if token.is_empty() || token.len() > 16_384 || !token.bytes().all(|c| c.is_ascii_graphic()) {
        return false;
    }
    let Ok(Some((secret, minimum, domain))) =
        sqlx::query_as::<_, (String, u8, String)>(&crate::db::sql(
            "SELECT r.secret_key, r.minimum_score, w.domain FROM form_recaptcha r
         JOIN workspaces w ON w.id = r.workspace_id WHERE r.workspace_id = ?",
        ))
        .bind(workspace)
        .fetch_optional(pool)
        .await
    else {
        return false;
    };
    if host.is_empty() || !domain.eq_ignore_ascii_case(host) {
        return false;
    }
    assess(&secret, token)
        .await
        .is_some_and(|result| result.accepts(host, &action(workspace, form), minimum))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assessment_requires_matching_context_and_score_without_errors() {
        let good =
            json!({"success":true,"hostname":"example.test","action":"ord_form_1_2","score":0.5});
        let accepted = |value| {
            serde_json::from_value::<Assessment>(value)
                .unwrap()
                .accepts("example.test", &action(1, 2), 5)
        };
        assert!(accepted(good.clone()));
        for (field, value) in [
            ("score", json!(0.499)),
            ("score", json!(1.1)),
            ("score", json!(null)),
            ("success", json!(false)),
            ("action", json!("ord_form_1_3")),
            ("hostname", json!("other.test")),
            ("error-codes", json!(["timeout-or-duplicate"])),
            ("error-codes", json!(["Over free quota."])),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert!(!accepted(bad));
        }
        assert!(!accepted(json!({"success":true})));
    }
}
