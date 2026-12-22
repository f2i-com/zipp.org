//! JavaScript the host makes of a file in another language.
//!
//! The module loader reads JavaScript. A file of a language that compiles to
//! it, such as TypeScript in a build whose core has no TypeScript front end,
//! goes through the function the host gives ([`set_dialect_compiler`]; the
//! `zipp` command's asks the language plugin of the file's extension), and
//! the loader then links, caches and runs the text as it would a `.js` file.
//!
//! That text may end with an inline source map
//! (`//# sourceMappingURL=data:application/json;base64,…`), whose positions
//! error stacks then report. A member `x_zipp_module` of the map says whether
//! the text is an ES module's; without it the text itself is asked.

use crate::compile::{PositionMap, SourceOrigin};
use crate::lang::ts::config::{parse_json, Value as Json};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// The JavaScript of a file: its path and its text to the JavaScript, or a
/// message that names the place of the error.
pub type DialectCompiler = fn(&Path, &str) -> Result<String, String>;

static COMPILER: OnceLock<DialectCompiler> = OnceLock::new();

/// Compile the files of other languages a program runs and imports with
/// `compile`: TypeScript's extensions and `.jsx`. The first call decides for
/// the process.
pub fn set_dialect_compiler(compile: DialectCompiler) {
    let _ = COMPILER.set(compile);
}

/// Whether `path` is a file only [`compile`] makes JavaScript of: a `.ts` or
/// `.jsx` file in a build whose own parser does not read them.
pub(crate) fn wanted(path: &Path) -> bool {
    !cfg!(feature = "typescript") && super::ts::is_dialect_path(path)
}

/// The JavaScript of the file `path`, whose text is `src` ([`wanted`]).
pub(crate) fn compile(path: &Path, src: &str) -> Result<JsText, String> {
    let compile = COMPILER.get().ok_or(super::ts::NOT_BUILT)?;
    // The name an error gives, as a user would write it.
    let plain = crate::vm::strip_verbatim(path);
    compile(&plain, src).map(JsText::lowered)
}

/// The JavaScript of a program's file, and where its places came from when
/// the file itself is in another language.
#[derive(Clone)]
pub(crate) struct JsText {
    pub(crate) code: String,
    pub(crate) map: Option<Arc<PositionMap>>,
    /// Whether it is an ES module's, when its compiler said.
    pub(crate) module: Option<bool>,
}

impl JsText {
    /// A JavaScript file's own text.
    pub(crate) fn plain(code: String) -> JsText {
        JsText { code, map: None, module: None }
    }

    /// What a compiler wrote, its last line perhaps a source map. The text
    /// keeps that comment, so that a cache keyed by the text tells two files
    /// apart whose positions alone differ.
    pub(crate) fn lowered(code: String) -> JsText {
        const COMMENT: &str = "//# sourceMappingURL=data:application/json;";
        let last = code.trim_end().rsplit('\n').next().unwrap_or("");
        let map = last
            .strip_prefix(COMMENT)
            .and_then(|url| url.split_once("base64,"))
            .and_then(|(_, data)| crate::vm::decode_base64(data))
            .and_then(|json| String::from_utf8(json).ok())
            .and_then(|json| parse_json(&json));
        let member = |name: &str| map.as_ref().and_then(|m| m.get(name));
        let module = match member("x_zipp_module") {
            Some(Json::Bool(module)) => Some(*module),
            _ => None,
        };
        let map = member("mappings").and_then(Json::as_str).and_then(PositionMap::parse).map(Arc::new);
        JsText { code, map, module }
    }

    /// The origin the compiler records positions through, `None` when they
    /// are the text's own.
    pub(crate) fn origin(&self) -> Option<SourceOrigin> {
        self.map.clone().map(|map| SourceOrigin::wrapped(0..self.code.len(), Some(map)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_line_s_map_is_read() {
        // {"version":3,"sources":["a"],"names":[],"mappings":"IAEQ","x_zipp_module":true}
        let data = "eyJ2ZXJzaW9uIjozLCJzb3VyY2VzIjpbImEiXSwibmFtZXMiOltdLCJtYXBwaW5ncyI6IklBRVEiLCJ4X3ppcHBfbW9kdWxlIjp0cnVlfQ==";
        let code = format!("a();\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,{data}\n");
        let text = JsText::lowered(code.clone());
        assert!(text.map.is_some() && text.origin().is_some());
        assert_eq!((text.module, &text.code), (Some(true), &code));
        for other in ["", "a();\n", "//# sourceMappingURL=a.js.map", "//# sourceMappingURL=data:application/json;base64,e30="] {
            let text = JsText::lowered(other.to_string());
            assert!(text.map.is_none() && text.module.is_none(), "{other}");
        }
    }
}
