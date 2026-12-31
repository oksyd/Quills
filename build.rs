use std::{collections::BTreeMap, env, fs, path::PathBuf};

const TRANSLATIONS: &str = "src/i18n";

fn main() {
    println!("cargo:rerun-if-changed={TRANSLATIONS}");
    compile_messages();
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        let config =
            slint_build::CompilerConfiguration::new().with_bundled_translations(TRANSLATIONS);
        slint_build::compile_with_config("src/ui/main.slint", config)
            .expect("compile settings centre");
    }
}

// Match literal English keys at compile time. Missing translations fail the
// build and format! checks both languages without runtime string parsing.
fn compile_messages() {
    let mut catalog = BTreeMap::new();
    for entry in fs::read_dir(TRANSLATIONS).expect("read translation directory") {
        let path = entry.expect("read translation entry").path();
        if !path.to_string_lossy().ends_with(".zh.json") {
            continue;
        }
        let entries: BTreeMap<String, String> =
            serde_json::from_slice(&fs::read(&path).expect("read translation catalog"))
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for (key, translation) in entries {
            assert!(
                !translation.trim().is_empty(),
                "empty translation for {key}"
            );
            if let Some(previous) = catalog.insert(key.clone(), translation.clone()) {
                assert_eq!(previous, translation, "inconsistent translation for {key}");
            }
        }
    }
    let mut code = String::from("macro_rules! zh {\n");
    for (key, value) in catalog {
        code.push_str(&format!("    ({key:?}) => {{ {value:?} }};\n"));
    }
    code.push_str("}\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("zh.rs"), code).expect("write translation macros");
}
