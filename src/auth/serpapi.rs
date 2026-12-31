//! Server-side Google Maps search and explicitly requested SerpApi previews.
use super::*;

const SEARCH: &str = "https://serpapi.com/search.json";
const ACCOUNT: &str = "https://serpapi.com/account.json";
const MISSING: &str =
    "SerpApi heeft nog geen actieve sleutel. Open Instellingen en sla je SerpApi-sleutel op.";
const FAILED: &str = "SerpApi kon de aanvraag niet verwerken. Controleer je sleutel en zoektegoed.";
const BAD_KEY: &str =
    "SerpApi accepteert deze sleutel niet. Gebruik de private API key van je SerpApi-account.";

pub(super) async fn key(pool: &MySqlPool, workspace_id: u64) -> Result<String, &'static str> {
    let saved = settings(pool, workspace_id).await?;
    if saved.enabled && !saved.api_key.is_empty() && valid_places_key(&saved.api_key) {
        Ok(saved.api_key)
    } else {
        Err(MISSING)
    }
}

async fn settings(pool: &MySqlPool, workspace_id: u64) -> Result<PlacesSettings, &'static str> {
    let (api_key, enabled) = sqlx::query_as::<_, (String, bool)>(&crate::db::sql(
        "SELECT c.api_key, c.enabled FROM workspace_serpapi_credentials c
         JOIN workspace_plugins p ON p.id = c.workspace_plugin_id
         WHERE p.workspace_id = ? AND p.plugin_id = ?",
    ))
    .bind(workspace_id)
    .bind(ID)
    .fetch_optional(pool)
    .await
    .map_err(|_| "SerpApi-instellingen konden niet worden geladen.")?
    .unwrap_or_default();
    Ok(PlacesSettings { api_key, enabled })
}

pub(super) async fn settings_card(
    pool: &MySqlPool,
    ctx: &Context,
    active: bool,
) -> Result<String, Response> {
    let saved = settings(pool, ctx.workspace_id)
        .await
        .map_err(|reason| failure(StatusCode::INTERNAL_SERVER_ERROR, reason))?;
    let checked = if saved.enabled || saved.api_key.is_empty() {
        "checked"
    } else {
        ""
    };
    let (hint, remove) = if saved.api_key.is_empty() {
        (
            "Gebruik je eigen SerpApi-sleutel. Een Google Cloud-sleutel werkt hier niet.",
            "",
        )
    } else {
        (
            "Sleutel opgeslagen. Laat het veld leeg om de huidige sleutel te behouden.",
            r#"<label class="ai-checkbox"><input type="checkbox" name="remove_key" value="1"> Sleutel verwijderen en SerpApi uitschakelen</label>"#,
        )
    };
    let hidden = format!(
        r#"<input type="hidden" name="csrf" value="{}"><input type="hidden" name="workspace_id" value="{}">"#,
        ctx.csrf, ctx.workspace_id
    );
    let test = if active && saved.enabled {
        format!(
            r#"<form method="post" class="import-actions" action="{ROOT}/serpapi/test">{hidden}<button class="secondary" type="submit">SerpApi-verbinding testen</button><span class="field-hint">Controleert de opgeslagen sleutel en het resterende zoektegoed.</span></form>"#
        )
    } else {
        String::new()
    };
    Ok(format!(
        r#"<section class="card ai-compose" id="serpapi"><h2>SerpApi · Google Maps</h2>
    <p class="field-hint">Zoek bedrijven, bekijk sterren en open per bedrijf reviews of foto’s. Je hebt hiervoor geen Google Cloud-sleutel nodig.</p>
    <form method="post" action="{ROOT}/settings" class="ai-form">{hidden}<input type="hidden" name="provider" value="serpapi">
    <div><label for="serpapi-key">SerpApi API-sleutel</label><input id="serpapi-key" type="password" autocomplete="new-password" name="serpapi_key" maxlength="512" placeholder="Private API key">
    <p class="field-hint">{hint} <a href="https://serpapi.com/manage-api-key" target="_blank" rel="noopener noreferrer">Sleutel ophalen bij SerpApi</a></p></div>
    <label class="ai-checkbox"><input type="checkbox" name="serpapi_enabled" value="1" {checked}> SerpApi inschakelen als standaardbron</label>
    {remove}<div class="ai-form-footer"><p class="field-hint">De sleutel wordt per werkruimte in de database bewaard. Bescherm je back-ups.</p>
    <button class="site-action" type="submit">SerpApi opslaan</button></div></form>{test}</section>"#
    ))
}

pub(super) fn update(saved: &mut PlacesSettings, values: &Values) -> Result<(), &'static str> {
    let input = values.get("serpapi_key").map_or("", String::as_str).trim();
    if values.contains_key("remove_key") {
        if !input.is_empty() {
            return Err("Kies vervangen of verwijderen.");
        }
        saved.api_key.clear();
        saved.enabled = false;
        return Ok(());
    }
    if !input.is_empty() {
        if !valid_places_key(input) || input.starts_with("AIza") {
            return Err(BAD_KEY);
        }
        saved.api_key = input.into();
    }
    saved.enabled = values.get("serpapi_enabled").is_some_and(|s| s == "1");
    if saved.enabled && saved.api_key.is_empty() {
        return Err(MISSING);
    }
    Ok(())
}

fn client() -> Result<reqwest::Client, &'static str> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|_| FAILED)
}

// Never follow provider-supplied pagination/asset API links. SerpApi uses a
// query-string secret, so never log request URLs or expose raw API errors.
async fn request(
    client: &reqwest::Client,
    key: &str,
    params: &[(&str, &str)],
) -> Result<Value, &'static str> {
    let url = if params.is_empty() { ACCOUNT } else { SEARCH };
    let response = client
        .get(url)
        .query(params)
        .query(&[("api_key", key)])
        .send()
        .await
        .map_err(|_| "SerpApi is niet bereikbaar of de aanvraag duurde te lang.")?;
    match response.status().as_u16() {
        401 | 403 => return Err(BAD_KEY),
        429 => {
            return Err(
                "SerpApi heeft de zoeklimiet bereikt. Controleer je tegoed of probeer het later opnieuw.",
            );
        }
        200 => {}
        _ => return Err(FAILED),
    }
    let mut value = bounded_json_limit(response, 3_000_000).await?;
    if let Some(obj) = value.as_object_mut() {
        obj.remove("api_key");
    }
    if value.get("error").is_some() || value["search_metadata"]["status"] == "Error" {
        return Err(FAILED);
    }
    Ok(value)
}

async fn test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    check_workspace(&values, &ctx)?;
    require_enabled(&state, &ctx).await?;
    let result = async {
        let api_key = key(&state.pool, ctx.workspace_id).await?;
        let data = request(&client()?, &api_key, &[]).await?;
        let remaining = data["total_searches_left"]
            .as_u64()
            .or_else(|| data["plan_searches_left"].as_u64());
        if remaining.is_none() && data["account_id"].as_str().is_none() {
            return Err(FAILED);
        }
        Ok(remaining)
    }
    .await;
    let message = match result {
        Ok(Some(left)) => format!("SerpApi is verbonden. Resterend zoektegoed: {left}."),
        Ok(None) => "SerpApi is verbonden.".to_string(),
        Err(reason) => web::escape(reason),
    };
    let body = format!(
        r#"<section class="card ai-compose"><h1>SerpApi</h1><p role="status">{message}</p><div class="import-actions"><a class="secondary" href="{ROOT}/settings#serpapi">Instellingen</a><a href="{ROOT}">Nieuwe import</a></div></section>"#
    );
    Ok(page(&state, &ctx, Some(ID), "SerpApi", &body).await)
}

// Google Maps results may display only "Street 12" when already scoped
// to the town. PDOK must subsequently match one exact Almere address.
fn address(raw: &str) -> Option<(String, String, Option<String>)> {
    if raw.len() > 350 || raw.chars().any(char::is_control) {
        return None;
    }
    let mut parts = raw.split(',').map(str::trim);
    let street_number = parts.next()?;
    let mut words = street_number.split_whitespace().collect::<Vec<_>>();
    let mut number = words.pop()?.to_string();
    if number.len() <= 2 && number.chars().all(|c| c.is_ascii_alphabetic()) {
        number = format!("{}{}", words.pop()?, number);
    }
    if words.is_empty()
        || !number.as_bytes().first()?.is_ascii_digit()
        || number.len() > 16
        || !number
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return None;
    }
    let mut postcode = None;
    for part in parts.filter(|p| !p.is_empty()) {
        let lower = part.to_lowercase();
        if matches!(
            lower.as_str(),
            "nl" | "nederland" | "netherlands" | "the netherlands" | "flevoland"
        ) {
            continue;
        }
        let compact = lower.split_whitespace().collect::<String>();
        if compact.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            postcode = Some(dutch_postcode(compact.get(..6)?)?);
            if compact.len() > 6 && !compact[6..].starts_with("almere") {
                return None;
            }
        } else if !lower.starts_with("almere") {
            return None;
        }
    }
    Some((words.join(" "), number, postcode))
}

fn data_id(value: &str) -> bool {
    let Some((a, b)) = value.split_once(':') else {
        return false;
    };
    [a, b].iter().all(|s| {
        s.strip_prefix("0x").is_some_and(|v| {
            (1..=32).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_hexdigit())
        })
    })
}

fn parse(place: &Value, category: &str, district: &str) -> Option<Business> {
    if place["permanently_closed"] == true
        || place["temporarily_closed"] == true
        || place["closed"] == true
    {
        return None;
    }
    for field in ["open_state", "hours", "business_status"] {
        let status = place[field].as_str().unwrap_or_default().to_lowercase();
        if [
            "permanently closed",
            "temporarily closed",
            "permanent gesloten",
            "tijdelijk gesloten",
            "closed_permanently",
            "closed_temporarily",
        ]
        .iter()
        .any(|s| status.contains(s))
        {
            return None;
        }
    }
    let (_, label, group, _) = CATEGORIES.iter().find(|c| c.0 == category)?;
    let name = place["title"].as_str()?.trim();
    let pid = place["place_id"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 2048);
    let data = place["data_id"].as_str().filter(|v| data_id(v));
    let identity = pid.or(data)?;
    if name.is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
        return None;
    }
    let (street, number, postcode) = address(place["address"].as_str()?)?;
    let mut item = Business {
        source_id: maps_identity(identity),
        name: name.into(),
        ..Default::default()
    };
    let facts = &mut item.facts;
    for (field, val) in [
        ("name", name),
        ("city", "Almere"),
        ("district", district),
        ("category", *group),
        ("subcategory", *label),
        ("street", &street),
        ("house_number", &number),
    ] {
        facts.insert(field.into(), val.into());
    }
    if let Some(code) = postcode {
        facts.insert("postcode".into(), code);
    }
    if let Some(data) = data {
        facts.insert("serpapi_data_id".into(), data.into());
    }
    let mut link = url::Url::parse("https://www.google.com/maps/search/").ok()?;
    link.query_pairs_mut()
        .append_pair("api", "1")
        .append_pair("query", &format!("{name} {street} {number} Almere"));
    if let Some(pid) = pid {
        facts.insert("google_place_id".into(), pid.into());
        link.query_pairs_mut().append_pair("query_place_id", pid);
    }
    item.sources.push(link.to_string());
    if let Some(url) = place["website"]
        .as_str()
        .filter(|s| s.len() <= 2000)
        .and_then(ai::source_url)
    {
        facts.insert("website".into(), url.to_string());
    }
    if let Some(phone) = place["phone"].as_str().filter(|v| {
        (6..=30).contains(&v.len())
            && v.chars()
                .all(|c| c.is_ascii_digit() || "+()- .".contains(c))
    }) {
        facts.insert("phone".into(), phone.into());
        facts.insert(
            "phone_link".into(),
            phone
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == '+')
                .collect(),
        );
    }
    if let Some(value) = place["rating"].as_f64().filter(|v| (1.0..=5.0).contains(v)) {
        facts.insert("rating".into(), value.to_string());
    }
    if let Some(value) = place["reviews"].as_u64() {
        facts.insert("review_count".into(), value.to_string());
    }
    let hours = &place["operating_hours"];
    let days = [
        ("monday", "maandag"),
        ("tuesday", "dinsdag"),
        ("wednesday", "woensdag"),
        ("thursday", "donderdag"),
        ("friday", "vrijdag"),
        ("saturday", "zaterdag"),
        ("sunday", "zondag"),
    ];
    let schedule = days
        .iter()
        .filter_map(|(en, nl)| {
            hours[*en]
                .as_str()
                .or_else(|| hours[*nl].as_str())
                .filter(|v| !v.is_empty() && v.len() < 180)
                .map(|h| format!("{nl}: {h}"))
        })
        .collect::<Vec<_>>();
    if !schedule.is_empty() {
        facts.insert("opening_hours".into(), schedule.join("\n"));
    }
    if let Some(kind) = place["type"].as_str().filter(|s| s.len() <= 120) {
        item.notes.push(format!(
            "Google Maps vermeldt ‘{kind}’. Controleer de gekozen categorie."
        ));
    }
    Some(item)
}

pub(super) async fn search(
    client: &reqwest::Client,
    key: &str,
    batch: &Batch,
    area: &DistrictArea,
    page: usize,
) -> Result<(Vec<Business>, bool, usize), &'static str> {
    let (_, label, _, _) = CATEGORIES
        .iter()
        .find(|c| c.0 == batch.category)
        .ok_or("Onbekende categorie.")?;
    let [west, south, east, north] = area.bbox;
    let ll = format!(
        "@{:.6},{:.6},13z",
        (north + south) / 2.0,
        (east + west) / 2.0
    );
    let q = format!("{label} in {}, Nederland", batch.district);
    let offset = ((page - 1) * 20).to_string();
    let data = request(
        client,
        key,
        &[
            ("engine", "google_maps"),
            ("type", "search"),
            ("q", &q),
            ("ll", &ll),
            ("hl", "nl"),
            ("gl", "nl"),
            ("start", &offset),
        ],
    )
    .await?;
    let rows = if let Some(list) = data["local_results"].as_array() {
        list.as_slice()
    } else if data["place_results"].is_object() {
        std::slice::from_ref(&data["place_results"])
    } else if data["search_information"]["local_results_state"]
        .as_str()
        .is_some_and(|s| s.to_lowercase().contains("empty"))
    {
        &[]
    } else {
        return Err(FAILED);
    };
    let next = data["serpapi_pagination"]["next"].is_string()
        || data["serpapi_pagination"]["next_link"].is_string()
        || rows.len() >= 20;
    Ok((
        rows.iter()
            .take(40)
            .filter_map(|r| parse(r, &batch.category, &batch.district))
            .collect(),
        next,
        rows.len(),
    ))
}

pub(super) fn controls(item: &Business, batch_id: &str, index: usize) -> String {
    let mut html = String::new();
    if let Some(value) = item.facts.get("rating") {
        html.push_str(&format!(
            r#"<p><strong>★ {} / 5</strong></p>"#,
            web::escape(value)
        ));
    }
    if let Some(count) = item.facts.get("review_count") {
        html.push_str(&format!("<p>{} Google-reviews</p>", web::escape(count)));
    }
    html.push_str(r#"<div class="import-actions">"#);
    let mut slots = Vec::new();
    for (kind, label) in [
        ("reviews", "Reviews bekijken"),
        ("photos", "Foto’s bekijken"),
    ] {
        if kind == "photos" && !item.facts.contains_key("serpapi_data_id") {
            continue;
        }
        let url = format!("{ROOT}/batches/{batch_id}/serpapi/{index}/{kind}");
        html.push_str(&format!(r##"<button type="submit" form="serpapi-preview" formaction="{url}" hx-post="{url}" hx-include="#serpapi-preview" hx-target="#serpapi-preview-{index}-{kind}" hx-swap="innerHTML" hx-indicator="#serpapi-loading-{index}-{kind}" hx-disabled-elt="this" class="secondary">{label}</button>"##));
        slots.push((kind, label));
    }
    html.push_str(r#"</div>"#);
    for (kind, label) in slots {
        html.push_str(&format!(r##"<div class="serpapi-slot" id="serpapi-preview-{index}-{kind}"><span class="serpapi-loading" id="serpapi-loading-{index}-{kind}" role="status">{label} ophalen…</span></div>"##));
    }
    html.push_str(r#"<p class="field-hint">Elke knop laadt hieronder en gebruikt één SerpApi-aanvraag. Reviews en foto’s worden niet opgeslagen of naar AI gestuurd.</p>"#);
    if item
        .facts
        .get("photo")
        .is_some_and(|value| !value.is_empty())
    {
        html.push_str(r#"<p class="field-hint"><strong>Foto opgeslagen</strong> in de mediabibliotheek. Koppel “Bedrijfsfoto” aan een mediaveld om hem mee te importeren.</p>"#);
    }
    html
}

fn media_url(raw: &str, photo: bool) -> Option<url::Url> {
    let url = ai::source_url(raw)?;
    if url.scheme() != "https" || url.port().is_some() || raw.len() > 4096 {
        return None;
    }
    let host = url.host_str()?;
    let allowed = if photo {
        matches!(
            host,
            "lh3.googleusercontent.com"
                | "lh4.googleusercontent.com"
                | "lh5.googleusercontent.com"
                | "lh6.googleusercontent.com"
        )
    } else {
        matches!(host, "www.google.com" | "maps.google.com" | "www.google.nl")
            && url.path().starts_with("/maps/")
    };
    allowed.then_some(url)
}

fn media_link(raw: &str, photo: bool) -> Option<String> {
    media_url(raw, photo).map(|url| web::escape(url.as_str()))
}

struct PhotoSave<'a> {
    csrf: &'a str,
    workspace_id: u64,
    batch_id: &'a str,
    index: usize,
    filename: String,
    alt: String,
}

fn media_html(data: &Value, kind: &str, save: Option<&PhotoSave>) -> String {
    let mut html = String::new();
    let mut photos = 0usize;
    for row in data[kind].as_array().into_iter().flatten().take(12) {
        if kind == "photos" {
            let Some(url) = row["thumbnail"].as_str().and_then(|v| media_link(v, true)) else {
                continue;
            };
            let full = row["image"]
                .as_str()
                .and_then(|v| media_link(v, true))
                .unwrap_or_else(|| url.clone());
            photos += 1;
            html.push_str(r#"<div class="photo-option">"#);
            html.push_str(&format!(r#"<a target="_blank" rel="noopener noreferrer" href="{full}"><img width="220" height="160" loading="lazy" referrerpolicy="no-referrer" src="{url}" alt="Bedrijfsfoto op Google Maps"></a>"#));
            if let Some(save) = save {
                html.push_str(&format!(
                    r##"<form method="post" action="{ROOT}/batches/{}/serpapi/{}/photo" hx-post="{ROOT}/batches/{}/serpapi/{}/photo" hx-target="find .save-result" hx-swap="innerHTML" hx-disabled-elt="find button" class="photo-save"><input type="hidden" name="csrf" value="{}"><input type="hidden" name="workspace_id" value="{}"><input type="hidden" name="image" value="{full}"><label>Bestandsnaam<input name="filename" value="{}-{}.jpg" maxlength="150" required></label><label>Alt-tekst<input name="alt_text" value="{}" maxlength="500"></label><label class="ai-checkbox"><input type="checkbox" name="compress" value="1"> Grote foto’s verkleinen naar max. 10 MB</label><div class="save-result" aria-live="polite"></div><span class="serpapi-loading photo-saving" role="status">Opslaan…</span><button class="secondary" type="submit">Opslaan in mediabibliotheek</button></form>"##,
                    save.batch_id,
                    save.index,
                    save.batch_id,
                    save.index,
                    save.csrf,
                    save.workspace_id,
                    web::escape(&save.filename),
                    photos,
                    web::escape(&save.alt)
                ));
            }
            html.push_str("</div>");
        } else {
            let Some(text) = row["snippet"].as_str().filter(|v| !v.is_empty()) else {
                continue;
            };
            let author = web::escape(row["user"]["name"].as_str().unwrap_or("Google-gebruiker"));
            let stars = row["rating"]
                .as_f64()
                .filter(|v| (1.0..=5.0).contains(v))
                .map(|n| format!(" · ★ {n}/5"))
                .unwrap_or_default();
            let date = web::escape(row["date"].as_str().unwrap_or_default());
            let link=row["link"].as_str().and_then(|v|media_link(v,false)).map(|href|format!(r#"<a href="{href}" target="_blank" rel="noopener noreferrer">Bron op Google Maps</a>"#)).unwrap_or_default();
            html.push_str(&format!(r#"<article class="card"><strong>{author}{stars}</strong><p class="field-hint">{date}</p><p>{}</p>{link}</article>"#,web::escape(&text.chars().take(3000).collect::<String>())));
        }
    }
    if html.is_empty() {
        return "<p>Geen resultaten beschikbaar voor deze vestiging.</p>".into();
    }
    if kind == "photos" {
        return format!(r#"<div class="photo-grid">{html}</div>"#);
    }
    html
}

async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, index, kind)): Path<(String, usize, String)>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    check_workspace(&values, &ctx)?;
    require_enabled(&state, &ctx).await?;
    let (_, batch, used) = load_batch(&state.pool, &ctx, &id).await?;
    let missing = || failure(StatusCode::NOT_FOUND, "Dit voorbeeld is niet beschikbaar.");
    if used || batch.state != "ready" || batch.source != Source::SerpApi {
        return Err(missing());
    }
    let item = batch.businesses.get(index).ok_or_else(missing)?;
    let (label, engine) = match kind.as_str() {
        "photos" => ("Foto’s", "google_maps_photos"),
        "reviews" => ("Reviews", "google_maps_reviews"),
        _ => return Err(missing()),
    };
    let identifier = if let Some(v) = item.facts.get("serpapi_data_id").filter(|s| data_id(s)) {
        ("data_id", v.as_str())
    } else if kind == "reviews" {
        (
            "place_id",
            item.facts
                .get("google_place_id")
                .ok_or_else(missing)?
                .as_str(),
        )
    } else {
        return Err(missing());
    };
    let result = async {
        let api_key = key(&state.pool, ctx.workspace_id).await?;
        request(
            &client()?,
            &api_key,
            &[("engine", engine), ("hl", "nl"), identifier],
        )
        .await
    }
    .await;
    let html = match result {
        Ok(data) => {
            let save = (kind == "photos").then(|| {
                let district = item.facts.get("district").map_or("", String::as_str);
                PhotoSave {
                    csrf: &ctx.csrf,
                    workspace_id: ctx.workspace_id,
                    batch_id: &id,
                    index,
                    filename: crate::auth::permalinks::slugify(
                        format!("{} {}", item.name, district).trim(),
                    ),
                    alt: if district.is_empty() {
                        item.name.clone()
                    } else {
                        format!("{} in {}", item.name, district)
                    },
                }
            });
            media_html(&data, &kind, save.as_ref())
        }
        Err(reason) => format!(r#"<p class="message error">{}</p>"#, web::escape(reason)),
    };
    let hint = if kind == "photos" {
        r#"<p class="field-hint">Opslaan downloadt de foto eenmalig naar je mediabibliotheek en gebruikt geen extra SerpApi-aanvraag. Controleer zelf of je de foto mag gebruiken.</p>"#
    } else {
        ""
    };
    if web::is_htmx(&headers) {
        let fragment = format!(
            r#"<details class="serpapi-open" open><summary>{label} verbergen</summary>{html}{hint}</details>"#
        );
        let mut response = axum::response::Html(fragment).into_response();
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("private, no-store"),
        );
        return Ok(response);
    }
    let body = format!(
        r#"<section class="dashboard ai-workspace"><div class="dashboard-heading"><div><p class="eyebrow">GOOGLE MAPS VIA SERPAPI</p><h1>{label} · {}</h1><p class="intro">Alleen ter controle. Sluit dit tabblad om verder te gaan met je import.</p></div></div><div class="import-actions">{html}</div>{hint}</section>"#,
        web::escape(&item.name)
    );
    let mut response = page(&state, &ctx, Some(ID), label, &body).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    if kind == "photos" {
        response.extensions_mut().insert(web::MapsPhotoPreview);
    }
    Ok(response)
}

// Saving a chosen photo is an explicit, authenticated one-off download of a
// Google-hosted image. The robots handling exists for business websites;
// googleusercontent serves these assets for display purposes.
/// Fetch cap for photos the user asked to compress: beyond this, download
/// time and decode cost are no longer worth it (photos stay ≤ 10 MB without it).
const MAX_COMPRESS_FETCH: usize = 40 * 1024 * 1024;

/// lh3.googleusercontent.com photo URLs carry a `=…` size suffix such as
/// `=w4080-h3072-k-no`. Replace it with `=s3072` so Google itself serves a
/// rendition with the longest edge ≤ 3072 px (~9 MP, a few MB as JPEG) —
/// originals can exceed every client-side decode limit.
fn scaled_photo(url: &url::Url) -> url::Url {
    let mut scaled = url.clone();
    let mut path = scaled.path().to_owned();
    if let Some(pos) = path.rfind('=') {
        path.truncate(pos);
    }
    path.push_str("=s3072");
    scaled.set_path(&path);
    scaled
}

async fn download(url: &url::Url, limit: usize, htmx: bool) -> Result<Vec<u8>, Response> {
    let fail = |status: StatusCode, message: &str| {
        if htmx {
            web::error_fragment(status, message)
        } else {
            failure(status, message)
        }
    };
    tokio::time::timeout(Duration::from_secs(20), fetch_photo(url, limit))
        .await
        .map_err(|_| fail(StatusCode::GATEWAY_TIMEOUT, "Foto niet bereikbaar."))?
        .map_err(|reason| fail(StatusCode::BAD_GATEWAY, reason))
}

async fn fetch_photo(url: &url::Url, limit: usize) -> Result<Vec<u8>, &'static str> {
    let host = url.host_str().ok_or("Geen host.")?;
    let addresses = tokio::net::lookup_host((host, 443))
        .await
        .map_err(|_| "DNS-opzoeking mislukt.")?
        .collect::<Vec<_>>();
    if addresses.is_empty() || addresses.iter().any(|a| !ai::public_ip(a.ip())) {
        return Err("Niet-openbaar netwerkadres geblokkeerd.");
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(15))
        .user_agent("OrdBusinessImporter/1.0")
        .build()
        .map_err(|_| "Foto-client niet beschikbaar.")?;
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|_| "Foto niet bereikbaar.")?;
    if !response.status().is_success() {
        return Err("Foto niet beschikbaar; redirects worden niet gevolgd.");
    }
    let kind = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if !kind.starts_with("image/") {
        return Err("De bron gaf geen afbeelding terug.");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "Foto onleesbaar.")? {
        if bytes.len() + chunk.len() > limit {
            return Err(if limit > crate::auth::media::MAX_FILE {
                "Foto is te groot om te verkleinen (maximaal 40 MB download)."
            } else {
                "Foto is te groot (maximaal 10 MB). Vink verkleinen aan en probeer opnieuw."
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err("Foto is leeg.");
    }
    Ok(bytes)
}

async fn save_photo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, usize)>,
    Form(values): Form<Values>,
) -> PageResult {
    let htmx = web::is_htmx(&headers);
    let fail = |status: StatusCode, message: &str| {
        if htmx {
            web::error_fragment(status, message)
        } else {
            failure(status, message)
        }
    };
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    check_workspace(&values, &ctx)?;
    require_enabled(&state, &ctx).await?;
    let (_, batch, used) = load_batch(&state.pool, &ctx, &id).await?;
    let missing = || fail(StatusCode::NOT_FOUND, "Dit voorbeeld is niet beschikbaar.");
    if used || batch.state != "ready" || batch.source != Source::SerpApi {
        return Err(missing());
    }
    let item = batch.businesses.get(index).ok_or_else(missing)?;
    if !item
        .facts
        .get("serpapi_data_id")
        .is_some_and(|value| data_id(value))
    {
        return Err(missing());
    }
    let url = values
        .get("image")
        .and_then(|raw| media_url(raw, true))
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "Ongeldige foto-URL."))?;
    let name = values.get("filename").map_or("", String::as_str).trim();
    let alt = values.get("alt_text").map_or("", String::as_str).trim();
    let compress = values.get("compress").is_some_and(|v| v == "1");
    static PHOTO_JOBS: LazyLock<tokio::sync::Semaphore> =
        LazyLock::new(|| tokio::sync::Semaphore::new(2));
    let _permit = PHOTO_JOBS
        .acquire()
        .await
        .map_err(|_| fail(StatusCode::SERVICE_UNAVAILABLE, "Probeer opnieuw."))?;
    let limit = if compress {
        MAX_COMPRESS_FETCH
    } else {
        crate::auth::media::MAX_FILE
    };
    let bytes = if compress {
        match download(&scaled_photo(&url), limit, htmx).await {
            Ok(bytes) => bytes,
            Err(_) => download(&url, limit, htmx).await?,
        }
    } else {
        download(&url, limit, htmx).await?
    };
    let (stored, url) = crate::auth::media::store_fetched_image(
        &state.pool,
        ctx.user.id,
        ctx.workspace_id,
        crate::auth::media::FetchedImage {
            name,
            alt,
            data: bytes,
            compress,
            htmx,
        },
    )
    .await?;
    // Link the saved photo into the batch so Veldkoppeling can map it to a
    // media field. One atomic JSON_SET: no read-modify-write between saves.
    let linked = sqlx::query(&crate::db::sql(&format!(
        "UPDATE business_import_batches SET payload = JSON_SET(payload, '$.businesses[{index}].facts.photo', ?) WHERE id = ? AND workspace_id = ? AND user_id = ? AND consumed = 0"
    )))
    .bind(&url)
    .bind(&id)
    .bind(ctx.workspace_id)
    .bind(ctx.user.id)
    .execute(&state.pool)
    .await
    .map_err(|_| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "De foto is opgeslagen, maar koppelen aan de import lukte niet.",
        )
    })?;
    if linked.rows_affected() == 0 {
        return Err(fail(
            StatusCode::CONFLICT,
            "De foto staat in je mediabibliotheek, maar de import is inmiddels opgeslagen of verlopen. Koppel de foto handmatig in de entry-editor.",
        ));
    }
    if htmx {
        return Ok(axum::response::Html(format!(
            r#"<p class="message">Foto opgeslagen en gekoppeld aan <strong>{}</strong>. <a href="/ord-manage/media/{stored}" target="_blank" rel="noopener noreferrer">Bekijk in mediabibliotheek</a></p>"#,
            web::escape(&item.name)
        ))
        .into_response());
    }
    let body = format!(
        r#"<section class="card ai-compose"><h1>Foto opgeslagen</h1><p>De foto staat in je mediabibliotheek en is gekoppeld aan <strong>{}</strong>. Koppel bij Veldkoppeling “Bedrijfsfoto” aan een mediaveld om hem mee te importeren.</p><div class="import-actions"><a class="secondary" href="/ord-manage/media/{stored}">Bekijk in mediabibliotheek</a><a href="{ROOT}/batches/{id}">Terug naar je import</a></div></section>"#,
        web::escape(&item.name)
    );
    Ok(page(&state, &ctx, Some(ID), "Foto opgeslagen", &body).await)
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(&format!("{ROOT}/serpapi/test"), post(test))
        .route(
            &format!("{ROOT}/batches/{{id}}/serpapi/{{index}}/{{kind}}"),
            post(preview),
        )
        .route(
            &format!("{ROOT}/batches/{{id}}/serpapi/{{index}}/photo"),
            post(save_photo),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> Value {
        json!({"title":"Bakkerij Buiten","place_id":"ChIJtest", "data_id":"0xabc:0x1234",
        "address":"Voorbeeldstraat 12 A, 1333 AA Almere, Nederland","phone":"036 123 4567",
        "operating_hours":{"monday":"9–17","dinsdag":"gesloten"},"rating":4.6,"reviews":123,
        "type":"Bakkerij","website":"https://voorbeeld.example/",
        "photos_link":"https://other.invalid/?api_key=SECRET","thumbnail":"https://other.invalid/SECRET"})
    }
    #[test]
    fn dutch_addresses_match_exactly_or_are_skipped() {
        for raw in [
            "Voorbeeldstraat 12A, 1333AA Almere",
            "Voorbeeldstraat 12 A, 1333 AA Almere, Nederland",
            "Voorbeeldstraat 12A, 1333 AA, Almere, Netherlands",
        ] {
            assert_eq!(
                address(raw),
                Some((
                    "Voorbeeldstraat".into(),
                    "12A".into(),
                    Some("1333 AA".into())
                ))
            );
        }
        assert_eq!(address("Plein 1945 18").unwrap().0, "Plein 1945");
        assert_eq!(address("Voorbeeldstraat 12, Almere").unwrap().2, None);
        for raw in [
            "Voorbeeldstraat",
            "Straat 1, 1234 AB Amsterdam",
            "Straat 1, Utrecht",
            "Straat 1, 123ZZ Almere",
            "Almere",
            "",
        ] {
            assert!(address(raw).is_none());
        }
    }
    #[test]
    fn search_results_share_google_ids_and_preserve_rating_but_skip_remote_api_links() {
        let mut row = example();
        let parse_row = |v: &Value| parse(v, "bakkerijen", "Almere Buiten");
        let b = parse_row(&row).unwrap();
        assert_eq!(b.source_id, maps_identity("ChIJtest"));
        assert_eq!(b.facts["rating"], "4.6");
        assert_eq!(b.facts["review_count"], "123");
        assert_eq!(b.facts["phone_link"], "0361234567");
        assert_eq!(b.facts["opening_hours"], "maandag: 9–17\ndinsdag: gesloten");
        assert!(!b.pdok_verified);
        assert!(!serde_json::to_string(&b).unwrap().contains("SECRET"));
        let actions = controls(&b, "batch", 2);
        assert!(actions.contains("2/photos") && actions.contains("2/reviews"));
        assert!(
            actions.contains("hx-post=") && actions.contains(r#"id="serpapi-preview-2-photos""#)
        );
        assert!(actions.contains(r#"id="serpapi-loading-2-reviews""#));
        row["data_id"] = Value::Null;
        let actions = controls(&parse_row(&row).unwrap(), "batch", 2);
        assert!(!actions.contains("2/photos") && actions.contains("2/reviews"));
        assert!(!actions.contains(r#"id="serpapi-preview-2-photos""#));
        row["open_state"] = json!("Tijdelijk gesloten");
        assert!(parse_row(&row).is_none());
        row["open_state"] = json!("Gesloten ⋅ Opent morgen");
        assert!(parse_row(&row).is_some());
        row["permanently_closed"] = json!(true);
        assert!(parse_row(&row).is_none());
    }
    #[test]
    fn media_is_escaped_and_limited_to_expected_origins() {
        let value = json!({"reviews":[{"user":{"name":"<b>Jan</b>"},"snippet":"<script>alert(1)</script>","link":"javascript:x","rating":4}],
          "photos":[{"thumbnail":"https://lh3.googleusercontent.com/p/ok","image":"https://example.org/bad"},{"thumbnail":"https://lh3.googleusercontent.com.example.org/bad"}]});
        let reviews = media_html(&value, "reviews", None);
        assert!(
            !reviews.contains("<script>")
                && !reviews.contains("javascript:")
                && reviews.contains("&lt;b&gt;Jan")
        );
        let photos = media_html(&value, "photos", None);
        assert_eq!(photos.matches("<img ").count(), 1);
        assert!(!photos.contains("example.org"));
        assert!(!photos.contains("photo-save"));
    }

    #[test]
    fn photo_save_forms_post_prefilled_details_to_the_media_route() {
        let value = json!({"photos":[{"thumbnail":"https://lh3.googleusercontent.com/p/thumb","image":"https://lh5.googleusercontent.com/p/full?w=800"},{"thumbnail":"https://lh4.googleusercontent.com/p/second"}]});
        let batch = "b".repeat(64);
        let save = PhotoSave {
            csrf: "csrf-token",
            workspace_id: 7,
            batch_id: &batch,
            index: 3,
            filename: "bakkerij-<script>".into(),
            alt: "Foto \"gevaarlijk\"".into(),
        };
        let html = media_html(&value, "photos", Some(&save));
        assert_eq!(html.matches("photo-save").count(), 2);
        assert_eq!(html.matches("serpapi/3/photo\"").count(), 4);
        assert_eq!(html.matches(r#"hx-target="find .save-result""#).count(), 2);
        assert!(html.contains(r#"name="workspace_id" value="7""#));
        assert!(html.contains(r#"name="csrf" value="csrf-token""#));
        assert!(
            html.contains(r#"name="image" value="https://lh5.googleusercontent.com/p/full?w=800""#)
        );
        // A photo without a full-size URL falls back to its thumbnail.
        assert!(
            html.contains(r#"name="image" value="https://lh4.googleusercontent.com/p/second""#)
        );
        assert!(html.contains("bakkerij-&lt;script&gt;-1.jpg"));
        assert!(html.contains("bakkerij-&lt;script&gt;-2.jpg"));
        assert!(html.contains("Foto &quot;gevaarlijk&quot;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn scaled_photo_replaces_the_size_suffix_and_keeps_the_base() {
        let url = media_url(
            "https://lh3.googleusercontent.com/p/AF1QipToken=w4080-h3072-k-no",
            true,
        )
        .unwrap();
        let scaled = scaled_photo(&url);
        assert_eq!(
            scaled.as_str(),
            "https://lh3.googleusercontent.com/p/AF1QipToken=s3072"
        );
        let bare = media_url("https://lh6.googleusercontent.com/p/AF1QipToken", true).unwrap();
        assert_eq!(
            scaled_photo(&bare).as_str(),
            "https://lh6.googleusercontent.com/p/AF1QipToken=s3072"
        );
    }
    #[test]
    fn photo_urls_only_accept_googleusercontent_hosts() {
        for good in [
            "https://lh3.googleusercontent.com/p/ABC",
            "https://lh6.googleusercontent.com/photo=w1200",
        ] {
            assert!(media_url(good, true).is_some());
        }
        for bad in [
            "https://lh7.googleusercontent.com/p/ABC",
            "https://lh3.googleusercontent.com.evil.example/x",
            "http://lh3.googleusercontent.com/x",
            "https://lh3.googleusercontent.com:8443/x",
            "javascript:alert(1)",
            "https://example.org/x",
        ] {
            assert!(media_url(bad, true).is_none(), "{bad}");
        }
    }
    #[test]
    fn keys_are_independent_and_serpapi_takes_priority() {
        let mut s = PlacesSettings {
            api_key: String::new(),
            enabled: false,
        };
        let mut form = Values::from([
            ("serpapi_enabled".into(), "1".into()),
            ("api_key".into(), "google-test".into()),
        ]);
        assert!(update(&mut s, &form).is_err());
        form.insert("serpapi_key".into(), "AIzaGoogleKey".into());
        assert!(update(&mut s, &form).is_err());
        form.insert("serpapi_key".into(), "private-test-key".into());
        update(&mut s, &form).unwrap();
        form.remove("serpapi_key");
        update(&mut s, &form).unwrap();
        assert!(s.enabled && s.api_key == "private-test-key");
        let html = source_options(true, true);
        assert!(html.contains(r#"value="serpapi" selected"#));
        assert_eq!(html.matches(" selected").count(), 1);
        form.insert("remove_key".into(), "1".into());
        update(&mut s, &form).unwrap();
        assert!(!s.enabled && s.api_key.is_empty());
    }
}
