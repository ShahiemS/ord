use super::setting;
use serde_json::{json, Map, Value};

fn text<'a>(input: &'a Value, key: &str) -> &'a str {
    setting(input, key).trim()
}

fn enabled(input: &Value, key: &str) -> bool {
    matches!(text(input, key), "true" | "1" | "on" | "yes")
}

fn absolute(base: &str, url: &str) -> Option<String> {
    let url = url.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        Some(url.to_owned())
    } else if url.starts_with('/') && !url.starts_with("//") {
        Some(format!("{base}{url}"))
    } else {
        None
    }
}

fn image_ref(graph: &mut Vec<Value>, base: &str, url: &str) -> Option<Value> {
    let url = absolute(base, url)?;
    let path = url.split(['?', '#']).next().unwrap_or("");
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "svg"
    ) {
        return None;
    }
    let id = format!("{url}#image");
    if !graph.iter().any(|node| node["@id"] == id) {
        graph.push(json!({
            "@type": "ImageObject",
            "@id": id,
            "url": url,
            "contentUrl": url,
        }));
    }
    Some(json!({"@id": id}))
}

fn local_business(input: &Value, base: &str, graph: &mut Vec<Value>) -> Option<Value> {
    if !enabled(input, "local_enabled") {
        return None;
    }
    let mut business = Map::new();
    let kind = text(input, "local_type");
    business.insert(
        "@type".into(),
        json!(if kind.is_empty() {
            "LocalBusiness"
        } else {
            kind
        }),
    );
    business.insert("@id".into(), json!(format!("{base}/#organization")));
    let name = text(input, "local_name");
    business.insert(
        "name".into(),
        json!(if name.is_empty() {
            input["data"]["site_title"].as_str().unwrap_or("")
        } else {
            name
        }),
    );
    business.insert("url".into(), json!(format!("{base}/")));
    for (key, property) in [
        ("local_phone", "telephone"),
        ("local_email", "email"),
        ("local_price_range", "priceRange"),
    ] {
        let value = text(input, key);
        if !value.is_empty() {
            business.insert(property.into(), json!(value));
        }
    }
    if let Some(image) = image_ref(graph, base, text(input, "local_image")) {
        business.insert("image".into(), image);
    }
    let mut address = Map::new();
    for (key, property) in [
        ("local_street", "streetAddress"),
        ("local_city", "addressLocality"),
        ("local_zip", "postalCode"),
        ("local_country", "addressCountry"),
    ] {
        let value = text(input, key);
        if !value.is_empty() {
            address.insert(property.into(), json!(value));
        }
    }
    if !address.is_empty() {
        address.insert("@type".into(), json!("PostalAddress"));
        business.insert("address".into(), Value::Object(address));
    }
    let mut hours = Vec::new();
    for (key, day) in [
        ("local_hours_mo", "Monday"),
        ("local_hours_tu", "Tuesday"),
        ("local_hours_we", "Wednesday"),
        ("local_hours_th", "Thursday"),
        ("local_hours_fr", "Friday"),
        ("local_hours_sa", "Saturday"),
        ("local_hours_su", "Sunday"),
    ] {
        if let Some((opens, closes)) = text(input, key).split_once('-') {
            if !opens.trim().is_empty() && !closes.trim().is_empty() {
                hours.push(json!({
                    "@type": "OpeningHoursSpecification",
                    "dayOfWeek": format!("https://schema.org/{day}"),
                    "opens": opens.trim(),
                    "closes": closes.trim(),
                }));
            }
        }
    }
    if !hours.is_empty() {
        business.insert("openingHoursSpecification".into(), json!(hours));
    }
    Some(Value::Object(business))
}

fn breadcrumbs(input: &Value, base: &str, canonical: &str) -> Option<Value> {
    if !enabled(input, "schema_breadcrumbs_enabled") {
        return None;
    }
    let mut items = Vec::new();
    let home = format!("{base}/");
    let home_name = text(input, "schema_breadcrumbs_home_name");
    for crumb in input["data"]["breadcrumbs"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let url = match absolute(base, crumb["url"].as_str().unwrap_or("")) {
            Some(url) => url,
            None => continue,
        };
        let name = if url == home && !home_name.is_empty() {
            home_name
        } else {
            crumb["name"].as_str().unwrap_or("").trim()
        };
        if !name.is_empty() {
            items.push(json!({
                "@type": "ListItem",
                "position": items.len() + 1,
                "name": name,
                "item": url,
            }));
        }
    }
    // A flat page still has a current-page crumb; never fabricate a parent.
    let title = input["data"]["title"].as_str().unwrap_or("").trim();
    if !title.is_empty()
        && items.last().and_then(|item| item["item"].as_str()) != Some(canonical)
    {
        items.push(json!({
            "@type": "ListItem",
            "position": items.len() + 1,
            "name": title,
            "item": canonical,
        }));
    }
    if items.is_empty() {
        return None;
    }
    Some(json!({
        "@type": "BreadcrumbList",
        "@id": format!("{canonical}#breadcrumb"),
        "itemListElement": items,
    }))
}

/// One graph keeps site-wide identities stable across pages and avoids
/// describing the same local business as a separate, duplicate publisher.
pub(super) fn graph(input: &Value, description: &str, image: &str) -> Option<Value> {
    let schemas_enabled = enabled(input, "schema_enabled");
    if !schemas_enabled
        && !enabled(input, "local_enabled")
        && !enabled(input, "schema_breadcrumbs_enabled")
    {
        return None;
    }
    let data = &input["data"];
    let domain = data["domain"]
        .as_str()
        .unwrap_or("")
        .trim()
        .trim_end_matches('/');
    let base = if domain.is_empty() {
        data["base_url"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_owned()
    } else {
        format!("https://{domain}")
    };
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return None;
    }
    let home = format!("{base}/");
    let mut graph = Vec::new();
    let breadcrumb = absolute(&base, data["url"].as_str().unwrap_or(""))
        .and_then(|canonical| breadcrumbs(input, &base, &canonical));
    let mut business = local_business(input, &base, &mut graph);
    if schemas_enabled {
        let is_person = text(input, "schema_publisher_type") == "Person";
        let publisher_id = format!(
            "{home}#{}",
            if is_person { "person" } else { "organization" }
        );
        let configured_name = text(input, "schema_publisher_name");
        let name = if !configured_name.is_empty() {
            configured_name
        } else if is_person {
            ""
        } else if !text(input, "local_name").is_empty() && business.is_some() {
            text(input, "local_name")
        } else {
            data["site_title"].as_str().unwrap_or("")
        };
        let publisher_ref = if name.is_empty() {
            None
        } else {
            let mut publisher = if is_person {
                json!({"@type": "Person"})
            } else if let Some(mut local) = business.take() {
                let kind = local["@type"]
                    .as_str()
                    .unwrap_or("LocalBusiness")
                    .to_owned();
                local["@type"] = json!(["Organization", kind]);
                local
            } else {
                json!({"@type": "Organization"})
            };
            publisher["@id"] = json!(publisher_id);
            publisher["name"] = json!(name);
            publisher["url"] = json!(home);
            if let Some(image) = image_ref(&mut graph, &base, text(input, "schema_publisher_image"))
            {
                publisher[if is_person { "image" } else { "logo" }] = image;
            }
            graph.push(publisher);
            Some(json!({"@id": publisher_id}))
        };
        let website_id = format!("{home}#website");
        let site_name = text(input, "schema_site_name");
        let mut website = json!({
            "@type": "WebSite",
            "@id": website_id,
            "url": home,
            "name": if site_name.is_empty() {
                data["site_title"].as_str().unwrap_or("")
            } else {
                site_name
            },
        });
        if let Some(publisher) = &publisher_ref {
            website["publisher"] = publisher.clone();
        }
        let language = data["language"].as_str().unwrap_or("");
        if !language.is_empty() {
            website["inLanguage"] = json!(language);
        }
        graph.push(website);
        if let Some(canonical) = absolute(&base, data["url"].as_str().unwrap_or("")) {
            let mut page = json!({
                "@type": "WebPage",
                "@id": format!("{canonical}#webpage"),
                "url": canonical,
                "name": data["title"].as_str().unwrap_or(""),
                "isPartOf": {"@id": website_id},
            });
            if !description.is_empty() {
                page["description"] = json!(description);
            }
            if !language.is_empty() {
                page["inLanguage"] = json!(language);
            }
            for (key, property) in [("created", "dateCreated"), ("updated", "dateModified")] {
                if let Some(date) = data[key].as_str().filter(|date| !date.is_empty()) {
                    page[property] = json!(date);
                }
            }
            if let Some(publisher) = publisher_ref {
                page["publisher"] = publisher;
            }
            if let Some(image) = image_ref(&mut graph, &base, image) {
                page["primaryImageOfPage"] = image;
            }
            if let Some(breadcrumb) = &breadcrumb {
                page["breadcrumb"] = json!({"@id": breadcrumb["@id"]});
            }
            graph.push(page);
        }
    }
    if let Some(business) = business {
        graph.push(business);
    }
    if let Some(breadcrumb) = breadcrumb {
        graph.push(breadcrumb);
    }
    if graph.is_empty() {
        None
    } else {
        Some(json!({"@context": "https://schema.org", "@graph": graph}))
    }
}
