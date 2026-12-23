//! Module tree resolution, symbol table, `use` alias expansion and the
//! attributes the compiler understands.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use zipp_rsparse::ast::*;
use zipp_rsparse::mbe::MacroScope;

pub(super) fn type_base_name(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(p) => p.last_ident().to_owned(),
        TypeKind::Ref { inner, .. } | TypeKind::Ptr { inner, .. } => type_base_name(inner),
        TypeKind::Tuple(v) if v.is_empty() => "()".to_owned(),
        TypeKind::Tuple(_) => "tuple".to_owned(),
        TypeKind::Array(_, _) | TypeKind::Slice(_) => "Vec".to_owned(),
        _ => String::new(),
    }
}

/// Full recursive type descriptor (e.g. `Vec<User>`, `Option<Vec<Comment>>`, `HashMap<String, Item>`)
/// used by `serde_json` to deserialize nested structs and enums accurately.
pub(super) fn type_desc(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(p) => {
            let Some(last) = p.segments.last() else {
                return String::new();
            };
            if last.type_args.is_empty() {
                last.ident.clone()
            } else {
                let inner: Vec<String> = last.type_args.iter().map(type_desc).collect();
                format!("{}<{}>", last.ident, inner.join(", "))
            }
        }
        TypeKind::Ref { inner, .. } | TypeKind::Ptr { inner, .. } => type_desc(inner),
        TypeKind::Tuple(v) if v.is_empty() => "()".to_owned(),
        TypeKind::Tuple(v) => {
            let inner: Vec<String> = v.iter().map(type_desc).collect();
            format!("({})", inner.join(", "))
        }
        TypeKind::Array(elem, _) | TypeKind::Slice(elem) => format!("Vec<{}>", type_desc(elem)),
        _ => String::new(),
    }
}

/// Full path string for a type (e.g. `sqlx::Error`, `anyhow::Error`, `std::io::Error`),
/// used by `thiserror` `#[from]` auto-conversion registration.
pub(super) fn type_path_str(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(p) => p
            .segments
            .iter()
            .map(|s| s.ident.as_str())
            .collect::<Vec<_>>()
            .join("::"),
        TypeKind::Ref { inner, .. } | TypeKind::Ptr { inner, .. } => type_path_str(inner),
        _ => type_base_name(ty),
    }
}

/// Extract the error type name `E` from `-> Result<T, E>` or `-> anyhow::Result<T>`.
pub(super) fn extract_result_err_type(ret_ty: Option<&Type>) -> Option<String> {
    let ty = ret_ty?;
    let TypeKind::Path(p) = &ty.kind else {
        return None;
    };
    let last = p.segments.last()?;
    if last.ident == "Result" {
        if last.type_args.len() >= 2 {
            let name = type_base_name(&last.type_args[1]);
            if !name.is_empty() && name != "_" {
                return Some(name);
            }
        } else if p.segments.first().map(|s| s.ident.as_str()) == Some("anyhow") {
            return Some("anyhow::Error".to_owned());
        }
    }
    None
}

/// Extract the Ok / return type descriptor `T` from `-> Result<T, E>` or `-> T`,
/// used to propagate target types into trailing `sqlx::query_as` / `serde_json::from_str` returns.
pub(super) fn extract_return_ok_desc(ret_ty: Option<&Type>) -> Option<String> {
    let ty = ret_ty?;
    if let TypeKind::Path(p) = &ty.kind {
        if let Some(last) = p.segments.last() {
            if last.ident == "Result" && !last.type_args.is_empty() {
                let d = type_desc(&last.type_args[0]);
                return (!d.is_empty()).then_some(d);
            }
        }
    }
    let d = type_desc(ty);
    (!d.is_empty()).then_some(d)
}

/// Inspect a function's parameter list for Axum extractors (`State`, `Path`, `Query`, `Json`,
/// `Extension`, `ConnectInfo`, `HeaderMap`, `Request`, `Next`, `WebSocketUpgrade`, etc.).
/// Returns `Some(vec![(extractor_kind, inner_type_desc), ...])` if the function looks like
/// an Axum handler or middleware.
pub(super) fn extract_axum_params(
    syms: &CrateSymbols,
    mod_prefix: &str,
    params: &[FnParam],
) -> Option<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(params.len());
    let mut has_axum = false;
    for p in params {
        if p.is_self {
            return None;
        }
        let Some(ref ty) = p.ty else {
            return None;
        };
        let (kind, inner) = classify_axum_param(syms, mod_prefix, ty);
        // Note: a bare `Request` parameter without any Axum-specific extractor
        // (`State`, `Path`, `Query`, `Json`, `Next`, ...) may be a `zipp_http`
        // `(req: Request, state: Arc<...>)` handler, so only Axum-specific
        // extractors opt a function into Axum extractor dispatch.
        if matches!(
            kind.as_str(),
            "State"
                | "Path"
                | "Query"
                | "Json"
                | "Extension"
                | "ConnectInfo"
                | "HeaderMap"
                | "Next"
                | "WebSocketUpgrade"
                | "OriginalUri"
                | "Uri"
                | "Method"
                | "RawQuery"
        ) || kind.starts_with("Option:")
        {
            has_axum = true;
        }
        out.push((kind, inner));
    }
    if has_axum {
        Some(out)
    } else {
        None
    }
}

fn classify_axum_param(syms: &CrateSymbols, mod_prefix: &str, ty: &Type) -> (String, String) {
    let TypeKind::Path(p) = &ty.kind else {
        return ("Unknown".to_owned(), syms.type_desc_resolved(mod_prefix, ty));
    };
    let Some(last) = p.segments.last() else {
        return ("Unknown".to_owned(), String::new());
    };
    let inner = last
        .type_args
        .first()
        .map(|t| syms.type_desc_resolved(mod_prefix, t))
        .unwrap_or_default();
    match last.ident.as_str() {
        "State" | "Path" | "Query" | "Json" | "Extension" | "ConnectInfo" | "TypedHeader" => {
            (last.ident.clone(), inner)
        }
        "HeaderMap" | "Request" | "Next" | "WebSocketUpgrade" | "OriginalUri" | "Uri"
        | "Method" | "RawQuery" => (last.ident.clone(), inner),
        "Option" => {
            if let Some(first_arg) = last.type_args.first() {
                let (ik, ii) = classify_axum_param(syms, mod_prefix, first_arg);
                if ik != "Unknown" {
                    return (format!("Option:{ik}"), ii);
                }
            }
            ("Unknown".to_owned(), syms.type_desc_resolved(mod_prefix, ty))
        }
        "String" | "Bytes" => ("Body".to_owned(), last.ident.clone()),
        _ => ("Unknown".to_owned(), syms.type_desc_resolved(mod_prefix, ty)),
    }
}

/// What a `#[serde(..)]` attribute is on.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum SerdeOn {
    Struct,
    Enum,
    Variant,
    Field,
}

/// The settings in the `#[serde(..)]` attributes of a type, variant or field:
/// names with the text they are set to. Those that can differ for reading and
/// writing end in `_de` and `_ser`. One that ZIPP does not follow is an error,
/// since the JSON would silently be another one.
pub(super) fn serde_settings(attrs: &[Attribute], on: SerdeOn) -> Result<Vec<(&'static str, Option<String>)>, String> {
    use zipp_rsparse::token::TokenKind as T;
    use SerdeOn::*;
    let of_type = matches!(on, Struct | Enum);
    let mut out = Vec::new();
    for a in attrs.iter().filter(|a| a.path.last().is_some_and(|s| s == "serde")) {
        let AttrArgs::Delimited(toks) = &a.args else { continue };
        let mut i = 0;
        while let Some(tok) = toks.get(i) {
            let T::Ident(name) = &tok.kind else {
                i += 1;
                continue;
            };
            // Up to the next comma that is not inside parentheses.
            let mut depth = 0;
            let len = toks[i..].iter().position(|t| {
                match t.kind {
                    T::LParen => depth += 1,
                    T::RParen => depth -= 1,
                    _ => {}
                }
                depth == 0 && matches!(t.kind, T::Comma)
            });
            let own = &toks[i + 1..len.map_or(toks.len(), |n| i + n)];
            i += own.len() + 2;
            let value = match own {
                [eq, v] if matches!(eq.kind, T::Eq) => match &v.kind {
                    T::Str(v) => Some(v.clone()),
                    _ => None,
                },
                _ => None,
            };
            // `rename(serialize = "..", deserialize = "..")`
            let part = |which: &str| {
                own.windows(3).find_map(|w| match (&w[0].kind, &w[1].kind, &w[2].kind) {
                    (T::Ident(n), T::Eq, T::Str(v)) if n == which => Some(v.clone()),
                    _ => None,
                })
            };
            let two = (name.as_str(), &value, part("serialize"), part("deserialize"));
            let both = match two.0 {
                "rename" => Some(["rename_ser", "rename_de"]),
                "rename_all" if on != Field => Some(["rename_all_ser", "rename_all_de"]),
                "rename_all_fields" if on == Enum => Some(["rename_all_fields_ser", "rename_all_fields_de"]),
                _ => None,
            };
            let before = out.len();
            if let Some([ser, de]) = both {
                out.extend(value.clone().or(two.2).map(|v| (ser, Some(v))));
                out.extend(value.clone().or(two.3).map(|v| (de, Some(v))));
            }
            let known: Option<&'static str> = match (name.as_str(), value.is_some()) {
                _ if both.is_some() => None,
                ("alias", true) if !of_type => Some("alias"),
                ("tag", true) if of_type => Some("tag"),
                ("content", true) if on == Enum => Some("content"),
                ("from", true) if of_type => Some("from"),
                ("try_from", true) if of_type => Some("try_from"),
                ("into", true) if of_type => Some("into"),
                ("default", _) if matches!(on, Struct | Field) => Some("default"),
                ("untagged", false) if matches!(on, Enum | Variant) => Some("untagged"),
                ("transparent", false) if on == Struct => Some("transparent"),
                ("field_identifier", false) if on == Enum => Some("field_identifier"),
                ("variant_identifier", false) if on == Enum => Some("variant_identifier"),
                ("deny_unknown_fields", false) if of_type => Some("deny_unknown_fields"),
                ("skip", false) if !of_type => Some("skip"),
                ("skip_serializing", false) if !of_type => Some("skip_serializing"),
                ("skip_deserializing", false) if !of_type => Some("skip_deserializing"),
                ("other", false) if on == Variant => Some("other"),
                ("flatten", false) if on == Field => Some("flatten"),
                ("skip_serializing_if", true) if on == Field => Some("skip_serializing_if"),
                ("serialize_with", true) if on == Field => Some("serialize_with"),
                ("deserialize_with", true) if on == Field => Some("deserialize_with"),
                _ => None,
            };
            if let ("with", Some(module), Field) = (name.as_str(), &value, on) {
                out.push(("serialize_with", Some(format!("{module}::serialize"))));
                out.push(("deserialize_with", Some(format!("{module}::deserialize"))));
            }
            // These only guide what the derive generates.
            let ignored = matches!(name.as_str(), "bound" | "borrow" | "expecting" | "crate");
            match known {
                Some(k) => out.push((k, value)),
                None if out.len() > before || ignored => {}
                None => return Err(format!("Rust: ZIPP does not support the serde attribute `{name}` here")),
            }
        }
    }
    Ok(out)
}

/// Evaluate `#[cfg(...)]` attributes on an item or statement (supporting `test`,
/// `windows`, `unix`, `target_os`, `target_family`, `target_arch`, `debug_assertions`,
/// and nested `not(...)`, `all(...)`, `any(...)`).
pub(super) fn item_cfg_enabled(attrs: &[Attribute], is_test_mode: bool) -> bool {
    for a in attrs {
        if a.path.last().map(|s| s.as_str()) == Some("cfg") {
            if let AttrArgs::Delimited(toks) = &a.args {
                if !eval_cfg_tokens(toks, is_test_mode) {
                    return false;
                }
            }
        }
    }
    true
}

fn eval_cfg_tokens(toks: &[zipp_rsparse::token::Token], is_test_mode: bool) -> bool {
    use zipp_rsparse::token::TokenKind;
    if toks.is_empty() {
        return true;
    }
    // Single ident: `test`, `windows`, `unix`, `debug_assertions`
    if toks.len() == 1 {
        if let TokenKind::Ident(id) = &toks[0].kind {
            return match id.as_str() {
                "test" => is_test_mode,
                "windows" => cfg!(windows),
                // Inside WASM sandboxes, expose POSIX/unix virtual FS semantics so server crates
                // with `#[cfg(unix)]` / `#[cfg(windows)]` pairs select the POSIX branch instead of
                // dropping both implementations.
                "unix" => cfg!(any(unix, target_arch = "wasm32")),
                "debug_assertions" => false,
                _ => true,
            };
        }
    }
    // Key-value: `target_os = "linux"`, `target_family = "unix"`, `target_arch = "x86_64"`
    if toks.len() == 3 && matches!(toks[1].kind, TokenKind::Eq) {
        if let (TokenKind::Ident(k), TokenKind::Str(v)) = (&toks[0].kind, &toks[2].kind) {
            return match k.as_str() {
                "target_os" => match v.as_str() {
                    "windows" => cfg!(target_os = "windows"),
                    "linux" => cfg!(target_os = "linux"),
                    "macos" => cfg!(target_os = "macos"),
                    "freebsd" => cfg!(target_os = "freebsd"),
                    _ => false,
                },
                "target_family" => match v.as_str() {
                    "windows" => cfg!(target_family = "windows"),
                    "unix" => cfg!(any(target_family = "unix", target_arch = "wasm32")),
                    "wasm" => cfg!(target_family = "wasm"),
                    _ => false,
                },
                "target_arch" => match v.as_str() {
                    "x86_64" => cfg!(target_arch = "x86_64"),
                    "aarch64" => cfg!(target_arch = "aarch64"),
                    "wasm32" => cfg!(target_arch = "wasm32"),
                    _ => false,
                },
                _ => true,
            };
        }
    }
    // Combinators: `not(...)`, `all(...)`, `any(...)`
    if toks.len() >= 3
        && matches!(toks[1].kind, TokenKind::LParen)
        && matches!(toks.last().map(|t| &t.kind), Some(TokenKind::RParen))
    {
        if let TokenKind::Ident(op) = &toks[0].kind {
            let inner = &toks[2..toks.len() - 1];
            match op.as_str() {
                "not" => return !eval_cfg_tokens(inner, is_test_mode),
                "all" => {
                    let parts = super::macros::split_top_level_commas(inner);
                    return parts.iter().all(|p| eval_cfg_tokens(p, is_test_mode));
                }
                "any" => {
                    let parts = super::macros::split_top_level_commas(inner);
                    return parts.iter().any(|p| eval_cfg_tokens(p, is_test_mode));
                }
                _ => {}
            }
        }
    }
    true
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(super) struct StructInfo {
    /// The tag of its values at run time: the plain name, or the whole path
    /// when several types of the crate share that.
    pub name: String,
    pub qname: String,
    pub is_tuple: bool,
    pub is_unit: bool,
    pub fields: Vec<(String, String)>, // (field_name_or_idx, type_base_name)
    pub derives: Vec<String>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(super) struct EnumInfo {
    pub name: String,
    pub qname: String,
    pub variants: HashMap<String, VariantKind>,
    pub derives: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VariantKind {
    Unit,
    Tuple,
    Struct,
}

/// Crate-wide resolved symbol metadata.
#[derive(Default)]
pub(super) struct CrateSymbols {
    /// Qualified free function name (`foo`, `mod1::bar`) -> ZIPP global slot index.
    pub fn_globals: HashMap<String, u32>,
    /// Qualified static / const name -> ZIPP global slot index.
    pub static_globals: HashMap<String, u32>,
    /// Qualified struct name (and short name) -> StructInfo.
    pub structs: HashMap<String, StructInfo>,
    /// Qualified enum name (and short name) -> EnumInfo.
    pub enums: HashMap<String, EnumInfo>,
    /// Per-module `use` aliases: `module_prefix -> (local_alias -> (is_crate_rooted, target_segments))`.
    pub use_aliases: HashMap<String, HashMap<String, (bool, Vec<String>)>>,
    /// Per-module `use Enum::*;` glob imports: `module_prefix -> Vec<(is_crate_rooted, Vec<String>)>`.
    pub use_globs: HashMap<String, Vec<(bool, Vec<String>)>>,
    /// Every `macro_rules!` of the crate, for calls of those that are not
    /// visible by their position in the source.
    pub macros: MacroScope,
    /// Method names in this crate that take `&mut self` (so receivers calling them are boxed!).
    pub mut_self_methods: HashSet<String>,
    /// Qualified module names present in this crate (e.g. `"issue_tracker::routes::auth"`).
    pub modules: HashSet<String>,
    /// Optional sibling `src/lib.rs` crate module name (e.g. `"issue_tracker"`),
    /// so `crate::foo` inside `lib.rs` submodules resolves to `issue_tracker::foo`!
    pub lib_crate_name: Option<String>,
}

impl CrateSymbols {
    pub fn collect(
        items: &[Item],
        is_test_mode: bool,
        lib_crate_name: Option<String>,
        alloc_global: &mut impl FnMut(String) -> u32,
    ) -> Self {
        let mut syms = Self {
            lib_crate_name,
            ..Self::default()
        };
        syms.collect_module("", items, is_test_mode, alloc_global);
        syms.set_tags();
        syms
    }

    /// Give types of the same name in different modules a tag of their own.
    fn set_tags(&mut self) {
        let mut paths: HashMap<String, HashSet<String>> = HashMap::new();
        let all = self.structs.values().map(|i| (&i.name, &i.qname));
        for (name, qname) in all.chain(self.enums.values().map(|i| (&i.name, &i.qname))) {
            paths.entry(name.clone()).or_default().insert(qname.clone());
        }
        paths.retain(|_, qnames| qnames.len() > 1);
        for i in self.structs.values_mut().filter(|i| paths.contains_key(&i.name)) {
            i.name = i.qname.clone();
        }
        for i in self.enums.values_mut().filter(|i| paths.contains_key(&i.name)) {
            i.name = i.qname.clone();
        }
    }

    /// The enum that `path` names inside `module`.
    fn enum_at(&self, module: &str, path: &[String]) -> Option<&EnumInfo> {
        let q = path.join("::");
        self.enums
            .get(&qualify(module, &q))
            .or_else(|| self.enums.get(&q))
            .or_else(|| self.enums.get(path.last()?))
    }

    fn collect_module(
        &mut self,
        mod_prefix: &str,
        items: &[Item],
        is_test_mode: bool,
        alloc_global: &mut dyn FnMut(String) -> u32,
    ) {
        for item in items {
            if !item_cfg_enabled(&item.attrs, is_test_mode) {
                continue;
            }
            self.collect_bodies(mod_prefix, item, is_test_mode, alloc_global);
            let derives = extract_derives(&item.attrs);
            match &item.kind {
                ItemKind::Fn(f) => {
                    let qname = qualify(mod_prefix, &f.name);
                    let gname = format!("__rs_fn_{}", mangle(&qname));
                    let slot = alloc_global(gname);
                    self.fn_globals.insert(qname, slot);
                }
                ItemKind::Impl(imp) => {
                    for ii in &imp.items {
                        if let ItemKind::Fn(f) = &ii.kind {
                            if f.params.first().is_some_and(|p| p.is_self && p.is_mut_self) {
                                self.mut_self_methods.insert(f.name.clone());
                            }
                        }
                    }
                }
                ItemKind::Trait(tr) => {
                    for ti in &tr.items {
                        if let ItemKind::Fn(f) = &ti.kind {
                            if f.params.first().is_some_and(|p| p.is_self && p.is_mut_self) {
                                self.mut_self_methods.insert(f.name.clone());
                            }
                        }
                    }
                }
                ItemKind::Struct(s) => {
                    let qname = qualify(mod_prefix, &s.name);
                    let (is_tuple, is_unit, fields) = match &s.fields {
                        StructFields::Named(fs) => (
                            false,
                            false,
                            fs.iter()
                                .map(|f| (f.name.clone(), type_base_name(&f.ty)))
                                .collect(),
                        ),
                        StructFields::Tuple(fs) => (
                            true,
                            false,
                            fs.iter()
                                .enumerate()
                                .map(|(i, f)| (i.to_string(), type_base_name(&f.ty)))
                                .collect(),
                        ),
                        StructFields::Unit => (false, true, Vec::new()),
                    };
                    let info = StructInfo {
                        name: s.name.clone(),
                        qname: qname.clone(),
                        is_tuple,
                        is_unit,
                        fields,
                        derives,
                    };
                    self.structs.insert(qname, info.clone());
                    self.structs.entry(s.name.clone()).or_insert(info);
                }
                ItemKind::Enum(e) => {
                    let qname = qualify(mod_prefix, &e.name);
                    let mut variants = HashMap::new();
                    for v in &e.variants {
                        let vk = match &v.fields {
                            StructFields::Unit => VariantKind::Unit,
                            StructFields::Tuple(_) => VariantKind::Tuple,
                            StructFields::Named(_) => VariantKind::Struct,
                        };
                        variants.insert(v.name.clone(), vk);
                    }
                    let info = EnumInfo {
                        name: e.name.clone(),
                        qname: qname.clone(),
                        variants,
                        derives,
                    };
                    self.enums.insert(qname, info.clone());
                    self.enums.entry(e.name.clone()).or_insert(info);
                }
                ItemKind::Const(c) => {
                    let qname = qualify(mod_prefix, &c.name);
                    let slot = alloc_global(format!("__rs_const_{}", mangle(&qname)));
                    self.static_globals.insert(qname, slot);
                }
                ItemKind::Static(s) => {
                    let qname = qualify(mod_prefix, &s.name);
                    let slot = alloc_global(format!("__rs_static_{}", mangle(&qname)));
                    self.static_globals.insert(qname, slot);
                }
                ItemKind::Mod(m) => {
                    if let Some(sub_items) = &m.items {
                        let sub = qualify(mod_prefix, &m.name);
                        self.modules.insert(sub.clone());
                        self.collect_module(&sub, sub_items, is_test_mode, alloc_global);
                    }
                }
                ItemKind::Use(tree) => {
                    self.collect_use(mod_prefix, &[], tree);
                }
                ItemKind::MacroRules(mr) => {
                    Rc::make_mut(&mut self.macros).insert(mr.name.clone(), Rc::new(mr.rules.clone()));
                }
                ItemKind::TypeAlias(ta) => {
                    if let Some(Type {
                        kind: TypeKind::Path(p),
                        ..
                    }) = &ta.target
                    {
                        if !p.segments.is_empty()
                            && !matches!(ta.name.as_str(), "Result" | "Option")
                        {
                            let raw_segs: Vec<String> =
                                p.segments.iter().map(|s| s.ident.clone()).collect();
                            let rooted = matches!(
                                raw_segs.first().map(|s| s.as_str()),
                                Some("crate" | "self" | "super")
                            ) || self.lib_crate_name.as_deref()
                                == raw_segs.first().map(|s| s.as_str());
                            let resolved = resolve_mod_relative(
                                mod_prefix,
                                &raw_segs,
                                self.lib_crate_name.as_deref(),
                            );
                            self.use_aliases
                                .entry(mod_prefix.to_owned())
                                .or_default()
                                .entry(ta.name.clone())
                                .or_insert((rooted, resolved));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Types declared in a function are known by name like any other. Its
    /// functions and constants belong to the block.
    fn collect_bodies(
        &mut self,
        mod_prefix: &str,
        item: &Item,
        is_test_mode: bool,
        alloc_global: &mut dyn FnMut(String) -> u32,
    ) {
        super::types::for_each_body(item, &mut |b| {
            super::types::for_each_block_item(b, &mut |it| match &it.kind {
                ItemKind::Fn(_) => self.collect_bodies(mod_prefix, it, is_test_mode, alloc_global),
                ItemKind::Const(_) | ItemKind::Static(_) | ItemKind::Use(_) => {}
                _ => self.collect_module(mod_prefix, std::slice::from_ref(it), is_test_mode, alloc_global),
            })
        });
    }

    pub fn collect_use(&mut self, mod_prefix: &str, base: &[String], tree: &UseTree) {
        let mut full = base.to_vec();
        full.extend(tree.prefix.iter().cloned());
        match &tree.kind {
            UseTreeKind::Simple(alias) => {
                if full.is_empty() {
                    return;
                }
                let (target, local_name) = if full.last().map(|s| s.as_str()) == Some("self") {
                    let trimmed = full[..full.len() - 1].to_vec();
                    let name = alias
                        .clone()
                        .or_else(|| trimmed.last().cloned())
                        .unwrap_or_default();
                    (trimmed, name)
                } else {
                    let name = alias
                        .clone()
                        .or_else(|| full.last().cloned())
                        .unwrap_or_default();
                    (full, name)
                };
                if !local_name.is_empty() && !target.is_empty() {
                    let rooted = matches!(
                        target.first().map(|s| s.as_str()),
                        Some("crate" | "self" | "super")
                    ) || self.lib_crate_name.as_deref()
                        == target.first().map(|s| s.as_str());
                    let resolved = resolve_mod_relative(mod_prefix, &target, self.lib_crate_name.as_deref());
                    self.use_aliases
                        .entry(mod_prefix.to_owned())
                        .or_default()
                        .insert(local_name, (rooted, resolved));
                }
            }
            UseTreeKind::Glob => {
                let rooted = matches!(
                    full.first().map(|s| s.as_str()),
                    Some("crate" | "self" | "super")
                ) || self.lib_crate_name.as_deref()
                    == full.first().map(|s| s.as_str());
                let resolved = resolve_mod_relative(mod_prefix, &full, self.lib_crate_name.as_deref());
                self.use_globs
                    .entry(mod_prefix.to_owned())
                    .or_default()
                    .push((rooted, resolved));
            }
            UseTreeKind::Group(children) => {
                for ch in children {
                    self.collect_use(mod_prefix, &full, ch);
                }
            }
        }
    }

    fn expand_if_child_mod(&self, mp: &str, segs: &[String]) -> Vec<String> {
        if !mp.is_empty() && !segs.is_empty() {
            let child = qualify(mp, &segs[0]);
            if self.modules.contains(&child) {
                let mut out: Vec<String> = mp.split("::").map(str::to_owned).collect();
                out.extend_from_slice(segs);
                return out;
            }
        }
        segs.to_vec()
    }

    fn item_exists(&self, q: &str) -> bool {
        self.fn_globals.contains_key(q)
            || self.static_globals.contains_key(q)
            || self.structs.contains_key(q)
            || self.enums.contains_key(q)
            || self.modules.contains(q)
    }

    /// Resolve a path written inside `mod_prefix` through `use` aliases, `pub use`
    /// cross-module re-exports (named & glob), child submodules, `crate::`, `super::`, and `self::`.
    pub fn resolve_path(&self, mod_prefix: &str, raw: &[String]) -> Vec<String> {
        if raw.is_empty() {
            return Vec::new();
        }
        let mut cur = if let Some(aliases) = self.use_aliases.get(mod_prefix) {
            if let Some((rooted, target)) = aliases.get(&raw[0]) {
                let mut out = if *rooted {
                    target.clone()
                } else {
                    self.expand_if_child_mod(mod_prefix, target)
                };
                out.extend_from_slice(&raw[1..]);
                out
            } else {
                let r = resolve_mod_relative(mod_prefix, raw, self.lib_crate_name.as_deref());
                if !matches!(raw[0].as_str(), "crate" | "self" | "super") {
                    self.expand_if_child_mod(mod_prefix, &r)
                } else {
                    r
                }
            }
        } else {
            let r = resolve_mod_relative(mod_prefix, raw, self.lib_crate_name.as_deref());
            if !matches!(raw[0].as_str(), "crate" | "self" | "super") {
                self.expand_if_child_mod(mod_prefix, &r)
            } else {
                r
            }
        };

        // Check glob imports `use foo::*;` for single-segment names
        if raw.len() == 1 && cur.len() == 1 && cur[0] == raw[0] {
            if let Some(globs) = self.use_globs.get(mod_prefix) {
                for (rooted, g) in globs {
                    let g_exp = if *rooted {
                        g.clone()
                    } else {
                        self.expand_if_child_mod(mod_prefix, g)
                    };
                    let mut cand = g_exp.clone();
                    cand.push(raw[0].clone());
                    let q = cand.join("::");
                    if self.item_exists(&q) {
                        cur = cand;
                        break;
                    }
                    if is_std_const(&g_exp, &raw[0]) {
                        cur = cand;
                        break;
                    }
                    // A name that the module imports itself.
                    let module = g_exp.join("::");
                    if let Some((rooted, target)) = self.use_aliases.get(&module).and_then(|a| a.get(&raw[0])) {
                        cur = if *rooted { target.clone() } else { self.expand_if_child_mod(&module, target) };
                        break;
                    }
                    if let Some(e) = self.enum_at(mod_prefix, &g_exp) {
                        if e.variants.contains_key(&raw[0]) {
                            cur = e.qname.split("::").map(str::to_owned).collect();
                            cur.push(raw[0].clone());
                            break;
                        }
                    }
                }
            }
        }

        // Follow cross-module `pub use` re-exports (named & glob)! E.g. `models::User` -> `models::user::User`
        for _ in 0..8 {
            let mut changed = false;
            if cur.len() >= 2 {
                for k in (1..cur.len()).rev() {
                    let mp = cur[..k].join("::");
                    if let Some(mod_aliases) = self.use_aliases.get(&mp) {
                        if let Some((rooted, target)) = mod_aliases.get(&cur[k]) {
                            let mut next = if *rooted {
                                target.clone()
                            } else {
                                self.expand_if_child_mod(&mp, target)
                            };
                            next.extend_from_slice(&cur[k + 1..]);
                            if next != cur {
                                cur = next;
                                changed = true;
                                break;
                            }
                        }
                    }
                    if let Some(mod_globs) = self.use_globs.get(&mp) {
                        for (rooted, g) in mod_globs {
                            let g_exp = if *rooted {
                                g.clone()
                            } else {
                                self.expand_if_child_mod(&mp, g)
                            };
                            let mut cand = g_exp;
                            cand.push(cur[k].clone());
                            let q = cand.join("::");
                            if self.item_exists(&q) {
                                cand.extend_from_slice(&cur[k + 1..]);
                                if cand != cur {
                                    cur = cand;
                                    changed = true;
                                    break;
                                }
                            }
                        }
                        if changed {
                            break;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        cur
    }

    pub fn lookup_fn_global(&self, mod_prefix: &str, raw: &[String]) -> Option<(String, u32)> {
        let resolved = self.resolve_path(mod_prefix, raw);
        let q = resolved.join("::");
        if let Some(&slot) = self.fn_globals.get(&q) {
            return Some((q, slot));
        }
        if !mod_prefix.is_empty() && raw.len() == 1 {
            let local_q = qualify(mod_prefix, &raw[0]);
            if let Some(&slot) = self.fn_globals.get(&local_q) {
                return Some((local_q, slot));
            }
        }
        None
    }

    pub fn lookup_static_global(&self, mod_prefix: &str, raw: &[String]) -> Option<(String, u32)> {
        let resolved = self.resolve_path(mod_prefix, raw);
        let q = resolved.join("::");
        if let Some(&slot) = self.static_globals.get(&q) {
            return Some((q, slot));
        }
        if !mod_prefix.is_empty() && raw.len() == 1 {
            let local_q = qualify(mod_prefix, &raw[0]);
            if let Some(&slot) = self.static_globals.get(&local_q) {
                return Some((local_q, slot));
            }
        }
        None
    }

    pub fn lookup_enum_variant(&self, mod_prefix: &str, raw: &[String]) -> Option<(String, String, VariantKind)> {
        let resolved = self.resolve_path(mod_prefix, raw);
        if resolved.len() >= 2 {
            let var = resolved.last().unwrap();
            if let Some(info) = self.enum_at(mod_prefix, &resolved[..resolved.len() - 1]) {
                if let Some(&vk) = info.variants.get(var) {
                    return Some((info.name.clone(), var.clone(), vk));
                }
            }
        }
        None
    }

    /// Like `type_desc(ty)`, but resolves user-defined structs/enums in `mod_prefix`
    /// to their unique module-qualified name (e.g. `http::tasks::CreateBody`),
    /// preventing collisions when multiple modules define `Q`, `ListQ`, or `CreateBody`.
    pub fn type_desc_resolved(&self, mod_prefix: &str, ty: &Type) -> String {
        match &ty.kind {
            TypeKind::Path(p) => {
                let Some(last) = p.segments.last() else {
                    return String::new();
                };
                let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                let resolved = self.resolve_path(mod_prefix, &raw);
                let q = resolved.join("::");
                let base = if !mod_prefix.is_empty() && resolved.len() == 1 {
                    let local_q = qualify(mod_prefix, &resolved[0]);
                    if self.structs.contains_key(&local_q) || self.enums.contains_key(&local_q) {
                        local_q
                    } else if self.structs.contains_key(&q) || self.enums.contains_key(&q) {
                        q
                    } else {
                        last.ident.clone()
                    }
                } else if self.structs.contains_key(&q) || self.enums.contains_key(&q) {
                    q
                } else {
                    last.ident.clone()
                };
                if last.type_args.is_empty() {
                    base
                } else {
                    let inner: Vec<String> = last
                        .type_args
                        .iter()
                        .map(|t| self.type_desc_resolved(mod_prefix, t))
                        .collect();
                    format!("{base}<{}>", inner.join(", "))
                }
            }
            TypeKind::Ref { inner, .. } | TypeKind::Ptr { inner, .. } => {
                self.type_desc_resolved(mod_prefix, inner)
            }
            TypeKind::Tuple(v) if v.is_empty() => "()".to_owned(),
            TypeKind::Tuple(v) => {
                let inner: Vec<String> = v
                    .iter()
                    .map(|t| self.type_desc_resolved(mod_prefix, t))
                    .collect();
                format!("({})", inner.join(", "))
            }
            TypeKind::Array(elem, _) | TypeKind::Slice(elem) => {
                format!("Vec<{}>", self.type_desc_resolved(mod_prefix, elem))
            }
            _ => String::new(),
        }
    }
}

/// Record a `use` declaration written inside a block.
pub(super) fn record_use(
    uses: &mut HashMap<String, Vec<String>>,
    base: &[String],
    tree: &UseTree,
    module: &str,
    syms: &CrateSymbols,
) {
    let mut full = base.to_vec();
    full.extend(tree.prefix.iter().cloned());
    match &tree.kind {
        UseTreeKind::Simple(alias) => {
            if full.last().is_some_and(|s| s == "self") {
                full.pop();
            }
            if let Some(name) = alias.clone().or_else(|| full.last().cloned()) {
                uses.insert(name, full);
            }
        }
        UseTreeKind::Group(children) => {
            for ch in children {
                record_use(uses, &full, ch, module, syms);
            }
        }
        UseTreeKind::Glob => {
            // `use Enum::*` brings the variants into scope.
            let target = match full.first().and_then(|f| uses.get(f)) {
                Some(t) => t.iter().chain(&full[1..]).cloned().collect(),
                None => full.clone(),
            };
            let resolved = syms.resolve_path(module, &target);
            for name in STD_CONSTS.iter().chain(&ORDERINGS).chain(&ENTRIES).filter(|n| is_std_const(&resolved, n)) {
                let mut path = resolved.clone();
                path.push(name.to_string());
                uses.insert(name.to_string(), path);
            }
            if let Some(info) = syms.enum_at(module, &resolved) {
                for v in info.variants.keys() {
                    let mut path: Vec<String> = info.qname.split("::").map(str::to_owned).collect();
                    path.push(v.clone());
                    uses.insert(v.clone(), path);
                }
            }
        }
    }
}

/// Constants of `std::f64::consts` and `std::f32::consts`.
const STD_CONSTS: [&str; 19] = [
    "PI", "TAU", "E", "SQRT_2", "LN_2", "LN_10", "LOG2_E", "LOG10_E", "LOG2_10", "LOG10_2", "FRAC_PI_2", "FRAC_PI_3",
    "FRAC_PI_4", "FRAC_PI_6", "FRAC_PI_8", "FRAC_1_PI", "FRAC_2_PI", "FRAC_2_SQRT_PI", "FRAC_1_SQRT_2",
];

/// Whether `use path::*` brings the standard constant or variant `name` into
/// scope.
fn is_std_const(path: &[String], name: &str) -> bool {
    match path {
        [root, _, kind] if matches!(root.as_str(), "std" | "core") => match kind.as_str() {
            "consts" => STD_CONSTS.contains(&name),
            "Ordering" => ORDERINGS.contains(&name),
            _ => false,
        },
        [root, _, map, kind] if root == "std" && map.ends_with("_map") && kind == "Entry" => ENTRIES.contains(&name),
        _ => false,
    }
}

const ENTRIES: [&str; 2] = ["Occupied", "Vacant"];
const ORDERINGS: [&str; 3] = ["Less", "Equal", "Greater"];

pub(super) fn qualify(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}::{name}")
    }
}

pub(super) fn mangle(qname: &str) -> String {
    qname.replace("::", "__")
}

fn resolve_mod_relative(
    mod_prefix: &str,
    segs: &[String],
    lib_crate_name: Option<&str>,
) -> Vec<String> {
    if segs.is_empty() {
        return Vec::new();
    }
    match segs[0].as_str() {
        "crate" => {
            if let Some(lib_name) = lib_crate_name {
                if mod_prefix == lib_name
                    || mod_prefix
                        .strip_prefix(lib_name)
                        .is_some_and(|r| r.starts_with("::"))
                {
                    let mut out = vec![lib_name.to_owned()];
                    out.extend_from_slice(&segs[1..]);
                    return out;
                }
            }
            segs[1..].to_vec()
        }
        "self" => {
            let mut base: Vec<String> = if mod_prefix.is_empty() {
                Vec::new()
            } else {
                mod_prefix.split("::").map(str::to_owned).collect()
            };
            base.extend_from_slice(&segs[1..]);
            base
        }
        "super" => {
            let mut base: Vec<String> = if mod_prefix.is_empty() {
                Vec::new()
            } else {
                mod_prefix.split("::").map(str::to_owned).collect()
            };
            let mut idx = 0;
            while segs.get(idx).map(|s| s.as_str()) == Some("super") {
                base.pop();
                idx += 1;
            }
            base.extend_from_slice(&segs[idx..]);
            base
        }
        _ => segs.to_vec(),
    }
}

pub(super) fn extract_derives(attrs: &[Attribute]) -> Vec<String> {
    let mut out = Vec::new();
    for a in attrs {
        if a.path.last().map(|s| s.as_str()) == Some("derive") {
            if let AttrArgs::Delimited(toks) = &a.args {
                for t in toks {
                    if let zipp_rsparse::token::TokenKind::Ident(name) = &t.kind {
                        out.push(name.clone());
                    }
                }
            }
        }
    }
    out
}

pub(super) fn has_attr(attrs: &[Attribute], name: &str) -> bool {
    attrs.iter().any(|a| a.path.last().map(|s| s.as_str()) == Some(name))
}

pub(super) fn collect_pat_names(pat: &Pat, out: &mut HashSet<String>) {
    match &pat.kind {
        PatKind::Ident { name, subpat, .. } => {
            out.insert(name.clone());
            if let Some(sub) = subpat {
                collect_pat_names(sub, out);
            }
        }
        PatKind::Tuple(ps) | PatKind::Slice(ps) | PatKind::Or(ps) => {
            for p in ps {
                collect_pat_names(p, out);
            }
        }
        PatKind::TupleStruct { elems, .. } => {
            for p in elems {
                collect_pat_names(p, out);
            }
        }
        PatKind::Struct { fields, .. } => {
            for f in fields {
                collect_pat_names(&f.pat, out);
            }
        }
        PatKind::Ref { inner, .. } => collect_pat_names(inner, out),
        _ => {}
    }
}

/// Extract Rust 1.58+ inline format captures like `"{name}"`, `"{count:?}"` from a format string.
pub(super) fn extract_format_captures(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 2;
                continue;
            }
            if let Some(rel_end) = s[i + 1..].find('}') {
                let inside = &s[i + 1..i + 1 + rel_end];
                let key = inside.split(':').next().unwrap_or("");
                if !key.is_empty()
                    && !key.bytes().all(|b| b.is_ascii_digit())
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    out.push(key.to_owned());
                }
                // `{:>width$.prec$}`
                let spec = inside.split_once(':').map_or("", |(_, s)| s);
                for (at, _) in spec.match_indices('$') {
                    let start = spec[..at].rfind(|c: char| !c.is_alphanumeric() && c != '_').map_or(0, |i| {
                        i + spec[i..].chars().next().map_or(1, char::len_utf8)
                    });
                    let name = spec[start..at].trim_start_matches(|c: char| c.is_ascii_digit());
                    if !name.is_empty() {
                        out.push(name.to_owned());
                    }
                }
                i += 2 + rel_end;
                continue;
            }
        }
        i += 1;
    }
    out
}
