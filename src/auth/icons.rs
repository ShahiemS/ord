use axum::{http::header, response::IntoResponse};
use std::{collections::BTreeMap, sync::LazyLock};

const CATALOG: &str = include_str!("../assets/hugeicons.json");
static ICONS: LazyLock<BTreeMap<String, String>> =
    LazyLock::new(|| serde_json::from_str(CATALOG).expect("bundled Hugeicons catalog"));

pub(super) fn valid(name: &str) -> bool {
    name.is_empty() || (name.len() <= 100 && ICONS.contains_key(name))
}

pub(super) fn svg(name: &str) -> String {
    let body = ICONS
        .get(name)
        .or_else(|| ICONS.get("Layers01Icon"))
        .expect("default Hugeicon");
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="22" height="22" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">{body}</svg>"#
    )
}

pub(super) fn picker(name: &str) -> String {
    let name = if valid(name) { name } else { "" };
    let preview = svg(name);
    let default = svg("");
    let label = if name.is_empty() {
        "Default icon"
    } else {
        name
    };
    format!(
        r#"<div class="collection-form-field" data-icon-picker>
<span class="collection-icon-label">Content type icon</span><input type="hidden" name="icon" value="{name}">
<template data-icon-default>{default}</template>
<div class="collection-icon-choice"><span class="collection-icon-preview" data-icon-preview>{preview}</span>
<span data-icon-label>{label}</span><button class="secondary" type="button" data-icon-open>Choose icon</button>
<button class="secondary" type="button" data-icon-reset>Use default</button></div>
<p class="field-hint">Choose a free Hugeicon for this content type's sidebar and card.</p>
<dialog class="collection-icon-dialog" aria-label="Choose a Hugeicon">
<div class="collection-icon-toolbar"><h2>Choose an icon</h2><button class="secondary" type="button" data-icon-close aria-label="Close icon picker">Close</button></div>
<label for="collection-icon-search">Search Hugeicons</label><input id="collection-icon-search" type="search" placeholder="Search: news, shop, calendar..." autocomplete="off" data-icon-search>
<p class="field-hint" data-icon-status role="status" aria-live="polite"></p><div class="collection-icon-grid" data-icon-grid></div>
<button class="secondary" type="button" data-icon-more hidden>Load more icons</button><p class="field-hint">Hugeicons Free, MIT licensed.</p></dialog>
<noscript><p class="field-hint">Enable JavaScript to change the icon. Your saved choice is preserved.</p></noscript></div>
<script src="/assets/icons.js" defer></script>"#
    )
}

pub(super) async fn catalog() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        CATALOG,
    )
}

pub(super) async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/js/icons.js"),
    )
}

pub(super) async fn license() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        include_str!("../assets/hugeicons-LICENSE.md"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bundled_icon_names_are_accepted_and_rendered() {
        assert!(ICONS.len() > 6000);
        for name in ["", "News01Icon", "Briefcase01Icon", "Layers01Icon"] {
            assert!(valid(name), "{name}");
            assert!(svg(name).starts_with("<svg"));
        }
        for name in [
            "../Briefcase01Icon",
            "<script>",
            "NotARealIcon",
            "\"><svg onload=alert(1)>",
        ] {
            assert!(!valid(name));
            assert_eq!(svg(name), svg(""));
            assert!(!picker(name).contains(name));
        }
        assert!(!CATALOG.contains("<script"));
        assert!(!CATALOG.contains("url("));
        assert!(picker("News01Icon").contains(r#"name="icon" value="News01Icon""#));
    }
}
