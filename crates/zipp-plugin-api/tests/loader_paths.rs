//! What a policy lets load, and which file a path means. One test function:
//! it sets the process's current directory and environment.

use std::path::Path;
use zipp_plugin_api::loader::{generate_manifest_for_dir, PLUGIN_EXT, PLUGIN_MANIFEST_FILE};
use zipp_plugin_api::{LoadedPlugin, PluginPolicy};

#[test]
fn allow_list_and_relative_paths() {
    // An allow list with nothing on it allows nothing; only an unset one is
    // no restriction.
    for value in ["", ",", " , "] {
        std::env::set_var("ZIPP_ALLOW_PLUGINS", value);
        // (Windows drops a variable set to the empty string.)
        if std::env::var_os("ZIPP_ALLOW_PLUGINS").is_some() {
            assert!(!PluginPolicy::from_env().is_stem_allowed("zipp_lang_lua"), "{value:?}");
        }
    }
    std::env::set_var("ZIPP_ALLOW_PLUGINS", "php");
    let policy = PluginPolicy::from_env();
    assert!(policy.is_stem_allowed("zipp_lang_php"));
    assert!(!policy.is_stem_allowed("zipp_lang_lua"));
    std::env::remove_var("ZIPP_ALLOW_PLUGINS");
    assert!(PluginPolicy::from_env().is_stem_allowed("zipp_lang_lua"));

    // A relative path is one file, to the manifest check and to the system's
    // loader. Windows looks for a relative library beside the executable
    // first, so a real library waits there under the name that was verified.
    let name = format!("zipp_loader_paths_{}", std::process::id());
    let file = format!("zipp_lang_fake.{PLUGIN_EXT}");
    let work = std::env::temp_dir().join(&name);
    let here = work.join(&name);
    let exe = std::env::current_exe().unwrap();
    let beside_exe = exe.parent().unwrap().join(&name);
    std::fs::create_dir_all(&here).unwrap();
    std::fs::create_dir_all(&beside_exe).unwrap();
    std::fs::write(here.join(&file), b"verified, and not a library").unwrap();
    std::fs::write(here.join(PLUGIN_MANIFEST_FILE), generate_manifest_for_dir(&here).unwrap()).unwrap();
    #[cfg(windows)]
    {
        let system = std::env::var_os("SystemRoot").expect("a system root");
        let library = Path::new(&system).join("System32").join("version.dll");
        std::fs::copy(library, beside_exe.join(&file)).unwrap();
    }
    std::env::set_current_dir(&work).unwrap();
    let relative = Path::new(&name).join(&file);
    let error = LoadedPlugin::load_with_policy(&relative, &PluginPolicy::strict_policy())
        .err()
        .expect("not a library");
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&beside_exe);
    // Loading the other file gets as far as its missing entry point.
    assert!(!error.contains("zipp_plugin_entry"), "loaded the wrong file: {error}");
    assert!(error.contains("failed for"), "{error}");
}
