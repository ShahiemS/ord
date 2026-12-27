use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, RwLock},
    time::SystemTime,
};
use wasmi::{Caller, Config, Engine, Linker, Module, Store};

const FUEL: u64 = 2_000_000;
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
    let bytes = std::fs::read(path).ok()?;
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    if let Some(plugin) = CACHE.read().ok().and_then(|cache| cache.get(path).cloned())
        && plugin.modified == modified
    {
        return Some(plugin);
    }
    let module = Module::new(&ENGINE, bytes.as_slice()).ok()?;
    let plugin = Arc::new(WasmPlugin { module, modified });
    if let Ok(mut cache) = CACHE.write() {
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
        if input.len() > MAX_INPUT || export.is_empty() {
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
}
