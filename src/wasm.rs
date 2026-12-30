use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, RwLock},
    time::SystemTime,
};
use wasmi::{Caller, Config, Engine, Linker, Module, Store};

const FUEL: u64 = 10_000_000;
const MAX_INPUT: usize = 256 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;

static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
    let mut config = Config::default();
    config.consume_fuel(true);
    Engine::new(&config)
});

fn hook_export(hook: &str) -> String {
    hook.replace('.', "_")
}

pub struct WasmPlugin {
    module: Module,
    modified: SystemTime,
}

static CACHE: LazyLock<RwLock<std::collections::HashMap<PathBuf, Arc<WasmPlugin>>>> =
    LazyLock::new(|| RwLock::new(std::collections::HashMap::new()));

pub fn load(path: &Path) -> Option<Arc<WasmPlugin>> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok();
    if let Some(time) = modified
        && let Some(plugin) = CACHE.read().ok().and_then(|cache| cache.get(path).cloned())
        && plugin.modified == time
    {
        return Some(plugin);
    }
    let bytes = std::fs::read(path).ok()?;
    let module = Module::new(&ENGINE, bytes.as_slice()).ok()?;
    let plugin = Arc::new(WasmPlugin {
        module,
        modified: modified.unwrap_or(SystemTime::UNIX_EPOCH),
    });
    if modified.is_some()
        && let Ok(mut cache) = CACHE.write()
    {
        cache.insert(path.to_owned(), plugin.clone());
    }
    Some(plugin)
}

impl WasmPlugin {
    pub fn has_hook(&self, hook: &str) -> bool {
        let name = hook_export(hook);
        self.module.exports().any(|export| {
            export.name() == name && matches!(export.ty(), wasmi::ExternType::Func(_))
        })
    }

    /// Exported function names starting with `fn_` (plugin template functions).
    pub fn function_names(&self) -> Vec<String> {
        self.module
            .exports()
            .filter(|export| matches!(export.ty(), wasmi::ExternType::Func(_)))
            .filter(|export| export.name().starts_with("fn_"))
            .map(|export| export.name().to_owned())
            .collect()
    }

    /// Call a hook export with JSON input; returns the JSON output,
    /// `None` when the hook is not exported or the plugin traps.
    pub fn call(&self, hook: &str, input: &str) -> Option<String> {
        self.call_named(&hook_export(hook), input)
    }

    /// Call an arbitrary export by name.
    pub fn call_named(&self, export: &str, input: &str) -> Option<String> {
        if input.len() > MAX_INPUT || export.is_empty() || self.module.get_export(export).is_none()
        {
            return None;
        }
        let mut store = Store::new(&ENGINE, ());
        store.set_fuel(FUEL).ok()?;
        let mut linker = Linker::new(&ENGINE);
        linker
            .func_wrap(
                "env",
                "ord_log",
                |caller: Caller<()>, ptr: i32, len: i32| {
                    if let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory())
                        && let Some(text) = memory
                            .data(&caller)
                            .get(ptr as usize..ptr as usize + len as usize)
                            .and_then(|b| std::str::from_utf8(b).ok())
                    {
                        eprintln!("[plugin] {text}");
                    }
                },
            )
            .ok()?;
        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .ok()?;
        let function = instance
            .get_typed_func::<(i32, i32), i64>(&store, &export)
            .ok()?;
        let memory = instance.get_memory(&store, "memory")?;
        let alloc = instance.get_typed_func::<i32, i32>(&store, "alloc").ok()?;
        let in_ptr = alloc.call(&mut store, input.len() as i32).ok()? as usize;
        memory
            .data_mut(&mut store)
            .get_mut(in_ptr..in_ptr + input.len())?
            .copy_from_slice(input.as_bytes());
        let packed = function
            .call(&mut store, (in_ptr as i32, input.len() as i32))
            .map_err(|error| {
                eprintln!("[wasm] {export} trap: {error}");
                error
            })
            .ok()?;
        if packed == 0 {
            return Some(String::new());
        }
        let out_ptr = (packed >> 32) as usize;
        let out_len = (packed & 0xFFFF_FFFF) as usize;
        if out_len > MAX_OUTPUT {
            return None;
        }
        let bytes = memory.data(&store).get(out_ptr..out_ptr + out_len)?;
        String::from_utf8(bytes.to_vec()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::HashSet;

    fn module(source: &str) -> WasmPlugin {
        WasmPlugin {
            module: Module::new(&ENGINE, wat::parse_str(source).unwrap()).unwrap(),
            modified: SystemTime::UNIX_EPOCH,
        }
    }

    const BASE: &str = r#"
        (memory (export "memory") 1)
        (global $next (mut i32) (i32.const 1024))
        (func (export "alloc") (param i32) (result i32)
            (local $ptr i32)
            (local.set $ptr (global.get $next))
            (global.set $next (i32.add (global.get $next) (local.get 0)))
            (local.get $ptr))
    "#;

    #[test]
    fn calls_hook_with_json_roundtrip() {
        let plugin = module(&format!(
            r#"(module {BASE}
            (func (export "theme_head") (param i32 i32) (result i64)
                (i64.const 0)))"#
        ));
        assert_eq!(plugin.call("theme.head", "{}"), Some(String::new()));
        assert!(plugin.call("theme.footer", "{}").is_none());
    }

    #[test]
    fn reads_written_output() {
        let plugin = module(&format!(
            r#"(module {BASE}
            (data (i32.const 512) "hi")
            (func (export "theme_head") (param i32 i32) (result i64)
                (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const 2))))"#
        ));
        assert_eq!(plugin.call("theme.head", "{}"), Some("hi".into()));
    }

    #[test]
    fn fuel_limit_stops_infinite_loops() {
        let plugin = module(&format!(
            r#"(module {BASE}
            (func (export "theme_head") (param i32 i32) (result i64)
                (loop br 0)
                (i64.const 0)))"#
        ));
        assert!(plugin.call("theme.head", "{}").is_none());
    }

    #[test]
    fn traps_do_not_escape() {
        let plugin = module(&format!(
            r#"(module {BASE}
            (func (export "content_before_save") (param i32 i32) (result i64)
                unreachable))"#
        ));
        assert!(plugin.call("content.before_save", "{}").is_none());
    }

    #[test]
    fn consent_plugin_renders_with_the_host_fuel_limit() {
        let plugin =
            load(Path::new("plugins/ord-consent/plugin.wasm")).expect("Ord Consent should compile");
        assert!(plugin.has_hook("theme.footer"));
        let output = plugin
            .call("theme.footer", r#"{"settings":{},"data":{}}"#)
            .expect("theme.footer should not trap");
        let output: Value = serde_json::from_str(&output).unwrap();
        let html = output["html"].as_str().unwrap();
        assert!(html.contains("ordc-banner"));
        assert!(html.contains("/plugins/ord-consent/assets/consent.js?v="));
        assert!(html.contains("/plugins/ord-consent/assets/consent.css?v="));
        assert!(html.contains("data-ordc-config="));
        assert!(!html.contains("<style"));
        assert!(!html.contains("<script>"));
        assert_eq!(
            plugin.call(
                "theme.footer",
                r#"{"settings":{"banner_enabled":"false"},"data":{}}"#
            ),
            Some(String::new())
        );
    }

    #[test]
    fn example_plugin_smoke() {
        let path = Path::new("plugins/ord-seo/plugin.wasm");
        if !path.exists() {
            return;
        }
        let plugin = load(path).expect("example plugin should compile");
        let input = r#"{"plugin":"ord-seo","settings":{"default_description":"Demo site"},"data":{"title":"Hello","slug":"hello","url":"/hello","fields":{}}}"#;
        let output = plugin.call("theme.head", input).expect("theme.head");
        assert!(output.contains("og:title"), "{output}");
        assert!(output.contains("Demo site"), "{output}");
        let words = plugin
            .call_named(
                "fn_word_count",
                r#"{"plugin":"ord-seo","settings":{},"data":{"fields":{"content":"one two three"}}}"#,
            )
            .expect("fn_word_count");
        assert_eq!(words, "3");
    }

    fn schema_input(settings: Value) -> Value {
        json!({
            "plugin": "ord-seo",
            "settings": settings,
            "data": {
                "domain": "example.test",
                "base_url": "http://127.0.0.1:18765",
                "url": "/news/hello",
                "title": "Hello </script><script>alert(1)</script>",
                "site_title": "Example",
                "language": "nl",
                "created": "2026-01-02T09:00:00Z",
                "updated": "2026-02-03T10:30:00Z",
                "fields": {"featured_image": "/uploads/shared.png"},
                "breadcrumbs": [
                    {"url": "/", "name": "Home"},
                    {"url": "/news/hello", "name": "Hello"}
                ],
            },
        })
    }

    fn example_head(input: &Value) -> String {
        let plugin = load(Path::new("plugins/ord-seo/plugin.wasm"))
            .expect("the installed example plugin should compile");
        let output = plugin
            .call("theme.head", &input.to_string())
            .expect("theme.head");
        serde_json::from_str::<Value>(&output).unwrap()["html"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn graph_from_head(html: &str) -> Value {
        let script = html
            .split_once(r#"<script type="application/ld+json">"#)
            .expect("JSON-LD script")
            .1
            .split_once("</script>")
            .unwrap()
            .0;
        serde_json::from_str(script).expect("valid, script-safe JSON-LD")
    }

    #[test]
    fn schema_graph_links_nodes_and_merges_the_local_organization() {
        let input = schema_input(json!({
            "schema_enabled": "true",
            "schema_breadcrumbs_enabled": "true",
            "local_enabled": "true",
            "local_type": "Restaurant",
            "local_name": "Example restaurant",
            "schema_site_name": "Example website",
            "schema_publisher_image": "/uploads/shared.png",
        }));
        let html = example_head(&input);
        let graph = graph_from_head(&html);
        assert_eq!(graph["@context"], "https://schema.org");
        let nodes = graph["@graph"].as_array().unwrap();
        let ids = nodes
            .iter()
            .map(|node| node["@id"].as_str().unwrap())
            .collect::<HashSet<_>>();
        assert_eq!(ids.len(), nodes.len(), "node identifiers must be unique");
        assert_eq!(
            nodes.iter().filter(|n| n["@type"] == "ImageObject").count(),
            1
        );
        let organization = nodes
            .iter()
            .find(|n| n["@id"] == "https://example.test/#organization")
            .unwrap();
        assert_eq!(organization["@type"], json!(["Organization", "Restaurant"]));
        let site = nodes.iter().find(|n| n["@type"] == "WebSite").unwrap();
        assert_eq!(site["name"], "Example website");
        assert_eq!(site["publisher"]["@id"], organization["@id"]);
        let page = nodes.iter().find(|n| n["@type"] == "WebPage").unwrap();
        assert_eq!(page["url"], "https://example.test/news/hello");
        assert_eq!(page["dateCreated"], input["data"]["created"]);
        assert_eq!(page["dateModified"], input["data"]["updated"]);
        assert!(
            page["datePublished"].is_null(),
            "creation is not publication"
        );
        assert_eq!(page["inLanguage"], "nl");
        assert_eq!(page["primaryImageOfPage"], organization["logo"]);
        assert_eq!(page["name"], input["data"]["title"]);
        assert!(!html.contains("<script>alert(1)"));
        assert!(html.contains(r"\u003c/script\u003e"));
        let breadcrumbs = nodes
            .iter()
            .find(|n| n["@type"] == "BreadcrumbList")
            .unwrap();
        assert_eq!(breadcrumbs["itemListElement"][1]["position"], 2);
        assert_eq!(
            breadcrumbs["itemListElement"][0]["item"],
            "https://example.test/"
        );
        fn check_refs(value: &Value, ids: &HashSet<&str>) {
            match value {
                Value::Object(map) => {
                    if map.len() == 1
                        && let Some(id) = map.get("@id").and_then(Value::as_str)
                    {
                        assert!(ids.contains(id), "unresolved reference: {id}");
                    }
                    for value in map.values() {
                        check_refs(value, ids);
                    }
                }
                Value::Array(values) => {
                    for value in values {
                        check_refs(value, ids);
                    }
                }
                _ => {}
            }
        }
        check_refs(&graph, &ids);
    }

    #[test]
    fn person_publisher_keeps_the_local_business_and_hours_separate() {
        let input = schema_input(json!({
            "schema_enabled": "true",
            "schema_publisher_type": "Person",
            "schema_publisher_name": "Ada Example",
            "local_enabled": "true",
            "local_type": "Dentist",
            "local_name": "Example practice",
            "local_hours_mo": "22:00-02:00",
        }));
        let graph = graph_from_head(&example_head(&input));
        let nodes = graph["@graph"].as_array().unwrap();
        let person = nodes.iter().find(|n| n["@type"] == "Person").unwrap();
        assert_eq!(person["name"], "Ada Example");
        let business = nodes.iter().find(|n| n["@type"] == "Dentist").unwrap();
        assert_ne!(person["@id"], business["@id"]);
        assert_eq!(business["name"], "Example practice");
        assert_eq!(business["openingHoursSpecification"][0]["closes"], "02:00");
        let page = nodes.iter().find(|n| n["@type"] == "WebPage").unwrap();
        assert_eq!(page["publisher"]["@id"], person["@id"]);
    }

    #[test]
    fn schemas_omit_disabled_or_unavailable_data() {
        let mut input = schema_input(json!({}));
        assert!(!example_head(&input).contains("application/ld+json"));
        input["settings"] = json!({
            "schema_enabled": "true",
            "schema_publisher_type": "Person",
            "schema_publisher_image": "javascript:alert(1)",
        });
        input["data"]["fields"] = json!({"document": "/uploads/manual.pdf"});
        input["data"]["breadcrumbs"] = json!([{"name": "Current page", "url": "/news/hello"}]);
        let graph = graph_from_head(&example_head(&input));
        let nodes = graph["@graph"].as_array().unwrap();
        assert_eq!(nodes.len(), 2, "only website and page have sufficient data");
        assert!(nodes.iter().all(|n| n["publisher"].is_null()));
        input["settings"] = json!({"local_enabled": "true"});
        let graph = graph_from_head(&example_head(&input));
        let nodes = graph["@graph"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["@type"], "LocalBusiness");
    }

    #[test]
    fn breadcrumbs_toggle_is_independent_and_never_invents_a_parent() {
        let mut input = schema_input(json!({
            "schema_enabled": "true",
            "schema_breadcrumbs_enabled": "false",
        }));
        let graph = graph_from_head(&example_head(&input));
        let nodes = graph["@graph"].as_array().unwrap();
        assert!(nodes.iter().all(|node| node["@type"] != "BreadcrumbList"));
        let page = nodes
            .iter()
            .find(|node| node["@type"] == "WebPage")
            .unwrap();
        assert!(page["breadcrumb"].is_null());
        input["settings"] = json!({
            "schema_breadcrumbs_enabled": "true",
            "schema_breadcrumbs_home_name": "Start",
        });
        let graph = graph_from_head(&example_head(&input));
        let nodes = graph["@graph"].as_array().unwrap();
        assert_eq!(
            nodes.len(),
            1,
            "breadcrumbs work without website/page schemas"
        );
        assert_eq!(nodes[0]["@type"], "BreadcrumbList");
        assert_eq!(nodes[0]["itemListElement"][0]["name"], "Start");
        assert_eq!(nodes[0]["itemListElement"][1]["position"], 2);
        input["data"]["breadcrumbs"] = json!([
            {"name": "Current page", "url": "/news/hello"}
        ]);
        let graph = graph_from_head(&example_head(&input));
        let items = graph["@graph"][0]["itemListElement"].as_array().unwrap();
        assert_eq!(items.len(), 1, "a flat page must not lose its breadcrumb");
        assert_eq!(items[0]["item"], "https://example.test/news/hello");
        assert_eq!(items[0]["position"], 1);
        input["data"]["breadcrumbs"] = json!([]);
        let graph = graph_from_head(&example_head(&input));
        let items = graph["@graph"][0]["itemListElement"].as_array().unwrap();
        assert_eq!(items.len(), 1, "current-page metadata is a safe fallback");
        assert_eq!(items[0]["name"], input["data"]["title"]);
        assert_eq!(items[0]["item"], "https://example.test/news/hello");
        input["data"]["title"] = json!("");
        assert!(!example_head(&input).contains("application/ld+json"));
    }

    #[test]
    fn llms_file_is_opt_in_and_supports_generated_and_custom_markdown() {
        let plugin = load(Path::new("plugins/ord-seo/plugin.wasm")).unwrap();
        let mut input = json!({
            "settings": {},
            "data": {
                "site_title": "Example",
                "domain": "https://example.test",
                "entries": [{"title": "A [page]", "url": "https://example.test/page"}],
            },
        });
        assert_eq!(plugin.call("llms", &input.to_string()), Some(String::new()));
        input["settings"] = json!({"llms_enabled": "true", "sitemap_enabled": "true"});
        let output = plugin.call("llms", &input.to_string()).unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        let text = value["text"].as_str().unwrap();
        assert!(text.starts_with("# Example\n"));
        assert!(text.contains(r"[A \[page\]](https://example.test/page)"));
        assert!(text.contains("https://example.test/sitemap.xml"));
        input["data"]["entries"] = json!(
            (0..100)
                .map(|i| json!({
                    "title": format!("Published page {i}"),
                    "url": format!("https://example.test/page-{i}"),
                }))
                .collect::<Vec<_>>()
        );
        let output = plugin
            .call("llms", &input.to_string())
            .expect("100-page guide fits production limits");
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(
            value["text"]
                .as_str()
                .unwrap()
                .matches("https://example.test/page-")
                .count(),
            100
        );
        input["settings"]["llms_content"] = json!("# Custom\n\nMy guide");
        let output = plugin.call("llms", &input.to_string()).unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["text"], "# Custom\n\nMy guide\n");
    }

    #[test]
    fn not_found_title_is_optional() {
        let plugin = load(Path::new("plugins/ord-seo/plugin.wasm")).unwrap();
        let input = json!({"settings": {}, "data": {"title": "Page not found", "url": "/missing"}});
        assert_eq!(
            plugin.call("not_found", &input.to_string()),
            Some(String::new())
        );
        let mut input = input;
        input["settings"]["not_found_title"] = json!("Lost in space");
        let output = plugin.call("not_found", &input.to_string()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            json!({"title": "Lost in space"})
        );
    }

    #[test]
    fn missing_page_recording_requires_explicit_opt_in() {
        let plugin = load(Path::new("plugins/ord-seo/plugin.wasm")).unwrap();
        let mut input = json!({"settings": {}, "data": {"path": "/missing"}});
        assert_eq!(
            plugin.call("request.not_found", &input.to_string()),
            Some(String::new())
        );
        input["settings"] = json!({"monitor_404_enabled": "true"});
        let output = plugin
            .call("request.not_found", &input.to_string())
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            json!({"record": true})
        );
        input["settings"]["monitor_404_enabled"] = json!("false");
        assert_eq!(
            plugin.call("request.not_found", &input.to_string()),
            Some(String::new())
        );
    }
}
