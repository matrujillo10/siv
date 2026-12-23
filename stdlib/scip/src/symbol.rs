//! SCIP symbols: parsing (with the `scip` crate), canonical IDs, and classification into
//! `Module` / `Type` / `Function`.
//!
//! IDs are built from the symbol's *descriptors* (the part that names the code element), the
//! indexer's language, and the package name. They contain no file, no line and no package
//! version, so they survive line shifts, file moves inside a package and version bumps.

use scip::symbol::parse_symbol;
use scip::types::descriptor::Suffix;
use scip::types::symbol_information::Kind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lang {
    Python,
    TypeScript,
    Go,
}

impl Lang {
    pub fn from_scheme(scheme: &str) -> Option<Lang> {
        match scheme {
            "scip-python" => Some(Lang::Python),
            "scip-typescript" => Some(Lang::TypeScript),
            "scip-go" => Some(Lang::Go),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Lang::Python => "python",
            Lang::TypeScript => "typescript",
            Lang::Go => "go",
        }
    }

    /// The separator between the segments of a module name: Python names are dotted
    /// (`shop.orders`), TypeScript and Go names are paths (`src/orders.ts`,
    /// `example.com/shop/orders`).
    pub fn module_separator(self) -> char {
        match self {
            Lang::Python => '.',
            Lang::TypeScript | Lang::Go => '/',
        }
    }

    /// Every prefix of a module name that ends at a segment boundary, shortest first, the
    /// whole name last: `shop.domain.order` gives `shop`, `shop.domain`, `shop.domain.order`.
    /// A prefix is never empty.
    pub fn name_prefixes(self, name: &str) -> Vec<String> {
        let sep = self.module_separator();
        let mut out: Vec<String> = name
            .match_indices(sep)
            .map(|(i, _)| &name[..i])
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if !name.is_empty() {
            out.push(name.to_string());
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desc {
    pub name: String,
    pub disambiguator: String,
    pub suffix: Suffix,
}

impl Desc {
    fn is_namespace(&self) -> bool {
        matches!(self.suffix, Suffix::Namespace | Suffix::Package)
    }
}

/// A parsed global symbol of a supported indexer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sym {
    pub lang: Lang,
    pub package: String,
    pub descs: Vec<Desc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// `local N`: only meaningful inside one document.
    Local,
    /// A symbol of an indexer this extractor does not model.
    Unsupported(String),
    Global(Sym),
}

/// Parses `raw`. Anything the `scip` crate cannot parse is an error (never skipped).
pub fn resolve(raw: &str) -> Result<Resolved, String> {
    if scip::symbol::is_local_symbol(raw) {
        return Ok(Resolved::Local);
    }
    let parsed =
        parse_symbol(raw).map_err(|e| format!("cannot parse SCIP symbol {raw:?}: {e:?}"))?;
    let Some(lang) = Lang::from_scheme(&parsed.scheme) else {
        return Ok(Resolved::Unsupported(parsed.scheme));
    };
    let mut descs = Vec::with_capacity(parsed.descriptors.len());
    for d in &parsed.descriptors {
        let suffix = d
            .suffix
            .enum_value()
            .map_err(|n| format!("SCIP symbol {raw:?} has unknown descriptor suffix {n}"))?;
        descs.push(Desc {
            name: d.name.clone(),
            disambiguator: d.disambiguator.clone(),
            suffix,
        });
    }
    if descs.is_empty() {
        return Err(format!("SCIP symbol {raw:?} has no descriptors"));
    }
    Ok(Resolved::Global(Sym {
        lang,
        package: parsed.package.name.clone(),
        descs,
    }))
}

fn escape_name(name: &str) -> String {
    if name
        .chars()
        .all(|c| c == '_' || c == '+' || c == '-' || c == '$' || c.is_ascii_alphanumeric())
    {
        name.to_string()
    } else {
        format!("`{}`", name.replace('`', "``"))
    }
}

/// Renders descriptors in SCIP's own syntax (`` `pkg.mod`/Class#method(). ``).
pub fn render(descs: &[Desc]) -> String {
    let mut out = String::new();
    for d in descs {
        let name = escape_name(&d.name);
        match d.suffix {
            Suffix::Package | Suffix::Namespace => out.push_str(&format!("{name}/")),
            Suffix::Type => out.push_str(&format!("{name}#")),
            Suffix::Term => out.push_str(&format!("{name}.")),
            Suffix::Method => out.push_str(&format!("{name}({}).", d.disambiguator)),
            Suffix::TypeParameter => out.push_str(&format!("[{name}]")),
            Suffix::Parameter => out.push_str(&format!("({name})")),
            Suffix::Macro => out.push_str(&format!("{name}!")),
            Suffix::Meta => out.push_str(&format!("{name}:")),
            Suffix::Local => out.push_str(&name),
            Suffix::UnspecifiedSuffix => {}
        }
    }
    out
}

fn unquote(name: &str) -> Option<&str> {
    name.strip_prefix('"')?.strip_suffix('"')
}

impl Sym {
    /// `<language>:<package>:<descriptors>`: the canonical ID of a defined code element.
    pub fn id(&self) -> String {
        format!(
            "{}:{}:{}",
            self.lang.name(),
            self.package,
            render(&self.descs)
        )
    }

    /// The descriptors before the first non-namespace one: the module path of the symbol.
    pub fn leading_namespaces(&self) -> &[Desc] {
        let n = self.descs.iter().take_while(|d| d.is_namespace()).count();
        &self.descs[..n]
    }

    /// True for a symbol that *is* a module: only namespace descriptors, plus Python's
    /// `__init__:` meta descriptor that scip-python adds to a module's own symbol.
    pub fn is_module_like(&self) -> bool {
        let ns = self.leading_namespaces().len();
        let rest = &self.descs[ns..];
        let module_shaped = ns > 0
            && match rest {
                [] => true,
                [m] => {
                    self.lang == Lang::Python && m.suffix == Suffix::Meta && m.name == "__init__"
                }
                _ => false,
            };
        // TypeScript: a quoted segment (`"fs"`) is an ambient module; anything nested below it
        // (`"path"/path/`) is a namespace *inside* the module, not a module.
        module_shaped && !self.has_nested_below_quoted()
    }

    fn has_nested_below_quoted(&self) -> bool {
        let ns = self.leading_namespaces();
        self.lang == Lang::TypeScript
            && ns
                .split_last()
                .is_some_and(|(_, init)| init.iter().any(|d| unquote(&d.name).is_some()))
    }

    /// Module name for the first `len` leading namespace descriptors: the `/`-joined path
    /// (`src/ports.ts`, `example.com/shop/ports`; Python's single dotted descriptor stays
    /// `shop.ports`). A TypeScript ambient module is its unquoted name.
    pub fn module_name(&self, len: usize) -> String {
        let ns = &self.leading_namespaces()[..len];
        if self.lang == Lang::TypeScript
            && let Some(q) = ns.iter().find_map(|d| unquote(&d.name))
        {
            return q.to_string();
        }
        ns.iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Number of leading namespace descriptors that name the *external* module (TypeScript:
    /// up to the ambient `"module"` segment; otherwise all of them).
    pub fn external_module_len(&self) -> usize {
        let ns = self.leading_namespaces();
        if self.lang == Lang::TypeScript
            && let Some(i) = ns.iter().position(|d| unquote(&d.name).is_some())
        {
            return i + 1;
        }
        ns.len()
    }

    pub fn module_id(&self, name: &str) -> String {
        format!("{}:{}:{}", self.lang.name(), self.package, name)
    }

    pub fn external_module_id(&self, name: &str) -> String {
        format!("external:{}:{}:{}", self.lang.name(), self.package, name)
    }

    /// `Type` ID of the type that directly owns this symbol (`Class#method().`), if any.
    pub fn owner_type_id(&self) -> Option<String> {
        let n = self.descs.len();
        if n >= 2 && self.descs[n - 2].suffix == Suffix::Type {
            Some(format!(
                "{}:{}:{}",
                self.lang.name(),
                self.package,
                render(&self.descs[..n - 1])
            ))
        } else {
            None
        }
    }

    /// Dotted member path below the module: `EmailNotifier.send`.
    pub fn member_path(&self) -> String {
        self.descs[self.leading_namespaces().len()..]
            .iter()
            .filter(|d| matches!(d.suffix, Suffix::Type | Suffix::Term | Suffix::Method))
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>()
            .join(".")
    }

    pub fn last(&self) -> &Desc {
        self.descs.last().expect("descs is non-empty")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Module,
    Type,
    Function,
}

pub fn is_function_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Function
            | Kind::Method
            | Kind::Constructor
            | Kind::StaticMethod
            | Kind::AbstractMethod
            | Kind::MethodSpecification
            | Kind::MethodAlias
            | Kind::PureVirtualMethod
            | Kind::ProtocolMethod
            | Kind::SingletonMethod
            | Kind::Getter
            | Kind::Setter
    )
}

pub fn is_abstract_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::AbstractMethod
            | Kind::MethodSpecification
            | Kind::PureVirtualMethod
            | Kind::ProtocolMethod
    )
}

fn is_type_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Class
            | Kind::Interface
            | Kind::Struct
            | Kind::Enum
            | Kind::Protocol
            | Kind::Trait
            | Kind::Type
            | Kind::TypeAlias
            | Kind::Union
            | Kind::SingletonClass
            | Kind::Object
            | Kind::Mixin
            | Kind::Contract
            | Kind::Extension
            | Kind::Delegate
    )
}

/// Classifies a *defined* symbol. `kind` is `SymbolInformation.kind` (`None` when the indexer
/// left it unspecified, as scip-python does). Without a kind the descriptor suffixes decide:
/// `#` is a type, `().` a function or method, a namespace chain a module. A term (`name.`) is
/// only a function when the indexer says so by kind (Go interface methods), because without
/// it a term could equally be a field or variable.
pub fn classify(sym: &Sym, kind: Option<Kind>) -> Option<Class> {
    if sym.is_module_like() {
        return Some(Class::Module);
    }
    let last = sym.last();
    match last.suffix {
        Suffix::Type => match kind {
            Some(k) if !is_type_kind(k) => None,
            _ => Some(Class::Type),
        },
        Suffix::Method => Some(Class::Function),
        Suffix::Term => match kind {
            Some(k) if is_function_kind(k) => Some(Class::Function),
            _ => None,
        },
        _ => None,
    }
}

/// The `kind` attribute of a `Type`.
pub fn type_kind(kind: Option<Kind>, is_protocol: bool, lang: Lang) -> &'static str {
    match kind {
        Some(Kind::Class | Kind::SingletonClass | Kind::Object | Kind::Mixin) => "class",
        Some(Kind::Interface | Kind::Protocol | Kind::Trait) => "interface",
        Some(Kind::Struct) => "struct",
        Some(Kind::Enum) => "enum",
        Some(Kind::Type | Kind::TypeAlias | Kind::Union) => "type_alias",
        Some(_) => "other",
        // No kind from the indexer: scip-python marks a protocol by the base class
        // `typing.Protocol`; every other Python type is a class. Elsewhere it is unknown.
        None if is_protocol => "interface",
        None if lang == Lang::Python => "class",
        None => "other",
    }
}

/// The `kind` attribute of a `Function`.
pub fn function_kind(kind: Option<Kind>, has_owner_type: bool) -> &'static str {
    match kind {
        Some(Kind::Constructor) => "constructor",
        Some(Kind::Function) => "function",
        Some(k) if is_function_kind(k) => "method",
        _ if has_owner_type => "method",
        _ => "function",
    }
}

/// True for the symbol `typing.Protocol` / `typing_extensions.Protocol`.
pub fn is_python_protocol(sym: &Sym) -> bool {
    sym.lang == Lang::Python
        && matches!(
            sym.descs.as_slice(),
            [ns, t] if matches!(ns.name.as_str(), "typing" | "typing_extensions")
                && ns.is_namespace()
                && t.suffix == Suffix::Type
                && t.name == "Protocol"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(raw: &str) -> Sym {
        match resolve(raw).unwrap() {
            Resolved::Global(s) => s,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn name_prefixes_end_at_segment_boundaries() {
        assert_eq!(
            Lang::Python.name_prefixes("shop.domain.order"),
            ["shop", "shop.domain", "shop.domain.order"]
        );
        assert_eq!(Lang::Python.name_prefixes("main"), ["main"]);
        // A path separator is not a Python separator, and the other way round.
        assert_eq!(Lang::Python.name_prefixes("a/b.c"), ["a/b", "a/b.c"]);
        assert_eq!(
            Lang::TypeScript.name_prefixes("src/domain/order.ts"),
            ["src", "src/domain", "src/domain/order.ts"]
        );
        assert_eq!(
            Lang::Go.name_prefixes("example.com/shop/store"),
            ["example.com", "example.com/shop", "example.com/shop/store"]
        );
        // Never an empty prefix, whatever the name.
        assert_eq!(Lang::Go.name_prefixes("/a"), ["/a"]);
        assert!(Lang::Go.name_prefixes("").is_empty());
    }

    #[test]
    fn ids_have_no_version_and_match_the_scip_crate_rendering() {
        let raw = "scip-python python shop 1.0.0 `shop.adapters`/EmailNotifier#send().";
        let a = sym(raw);
        assert_eq!(a.id(), "python:shop:`shop.adapters`/EmailNotifier#send().");
        let b = sym(&raw.replace("1.0.0", "2.5.1"));
        assert_eq!(a.id(), b.id());
        // The scip crate's own formatter agrees with `render` on the descriptors.
        let parsed = parse_symbol(raw).unwrap();
        let formatted = scip::symbol::format_symbol_with(
            parsed,
            scip::symbol::SymbolFormatOptions {
                include_scheme: false,
                include_package_manager: false,
                include_package_name: false,
                include_package_version: false,
                include_descriptor: true,
            },
        );
        assert!(formatted.ends_with(&render(&a.descs)), "{formatted}");
    }

    #[test]
    fn classifies_without_kind_by_descriptor_suffix() {
        let m = sym("scip-python python shop 1.0.0 `shop.util`/__init__:");
        assert!(m.is_module_like());
        assert_eq!(classify(&m, None), Some(Class::Module));
        let ns = sym("scip-python python shop 1.0.0 main/");
        assert_eq!(classify(&ns, None), Some(Class::Module));
        let t = sym("scip-python python shop 1.0.0 `shop.ports`/Notifier#");
        assert_eq!(classify(&t, None), Some(Class::Type));
        let f = sym("scip-python python shop 1.0.0 `shop.ports`/Notifier#send().");
        assert_eq!(classify(&f, None), Some(Class::Function));
        let p = sym("scip-python python shop 1.0.0 `shop.ports`/Notifier#send().(to)");
        assert_eq!(classify(&p, None), None);
        let field = sym("scip-go gomod x . `x/orders`/OrderService#notifier.");
        assert_eq!(classify(&field, None), None);
        assert_eq!(
            classify(&field, Some(Kind::MethodSpecification)),
            Some(Class::Function)
        );
        assert_eq!(classify(&field, Some(Kind::Field)), None);
    }

    #[test]
    fn typescript_modules_and_ambient_modules() {
        let file = sym("scip-typescript npm shop 1.0.0 src/`ports.ts`/");
        assert!(file.is_module_like());
        assert_eq!(file.module_name(2), "src/ports.ts");
        let ambient = sym("scip-typescript npm @types/node 22.0.0 `fs.d.ts`/`\"fs\"`/");
        assert!(ambient.is_module_like());
        assert_eq!(ambient.module_name(ambient.external_module_len()), "fs");
        let nested = sym("scip-typescript npm @types/node 22.0.0 `path.d.ts`/`\"path\"`/path/");
        assert!(!nested.is_module_like());
        assert_eq!(nested.module_name(nested.external_module_len()), "path");
        let owner =
            sym("scip-typescript npm @types/node 22.0.0 `fs.d.ts`/`\"fs\"`/readFileSync().");
        assert_eq!(owner.module_name(owner.external_module_len()), "fs");
    }

    #[test]
    fn locals_unsupported_and_garbage() {
        assert_eq!(resolve("local 3").unwrap(), Resolved::Local);
        assert_eq!(
            resolve("scip-java maven g 1 a/B#").unwrap(),
            Resolved::Unsupported("scip-java".to_string())
        );
        assert!(resolve("not a symbol").is_err());
    }

    #[test]
    fn owner_member_and_kinds() {
        let m =
            sym("scip-go gomod example.com/shop . `example.com/shop/orders`/OrderService#Place().");
        assert_eq!(
            m.owner_type_id().as_deref(),
            Some("go:example.com/shop:`example.com/shop/orders`/OrderService#")
        );
        assert_eq!(m.member_path(), "OrderService.Place");
        assert_eq!(function_kind(Some(Kind::Method), true), "method");
        assert_eq!(function_kind(None, false), "function");
        assert_eq!(function_kind(Some(Kind::Constructor), true), "constructor");
        assert_eq!(type_kind(None, true, Lang::Python), "interface");
        assert_eq!(type_kind(None, false, Lang::Python), "class");
        assert_eq!(type_kind(None, false, Lang::Go), "other");
        assert_eq!(type_kind(Some(Kind::Struct), false, Lang::Go), "struct");
        let proto = sym("scip-python python python-stdlib 3.11 typing/Protocol#");
        assert!(is_python_protocol(&proto));
    }
}
