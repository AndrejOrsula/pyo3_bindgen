//! Versioned, Python-free ownership metadata for nested classes.
//!
//! It validates the standalone envelope extension and derives owner maps for
//! programmatic `SchemaIr` and captured live-module callers that explicitly opt in.

use crate::{ClassIr, ModuleIr, SchemaIr};
use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::Number;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub(crate) const EXTENSION_NAME: &str = "pyo3_bindgen.nested_classes";
pub(crate) const SCHEMA_HASH_ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";
pub(crate) const MAX_METADATA_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_RECORDS: usize = 100_000;
pub(crate) const MAX_PATH_BYTES: usize = 4_096;
pub(crate) const MAX_JSON_DEPTH: usize = 64;
pub(crate) const MAX_MODEL_NODES: usize = 100_000;
pub(crate) const MAX_MODULE_DEPTH: usize = 256;

/// Canonical nested class path -> immediate owning class path.
pub(crate) type NestedOwners = BTreeMap<String, String>;

/// Validated canonical owners and the generation-budget nodes they add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NestedOwnerValidation {
    pub(crate) owners: NestedOwners,
    pub(crate) model_nodes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NestedMetadataError {
    TooManyBytes,
    JsonTooDeep,
    InvalidJson,
    InvalidMetadata,
    SchemaMismatch,
    InvalidSchema,
    TooManyRecords,
    TooManyModelNodes,
    ModuleTooDeep,
}

impl fmt::Display for NestedMetadataError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyBytes => formatter.write_str("nested-class metadata exceeds 64 MiB"),
            Self::JsonTooDeep => formatter.write_str("nested-class metadata exceeds JSON depth 64"),
            Self::InvalidJson => {
                formatter.write_str("nested-class metadata is not valid closed JSON")
            }
            Self::InvalidMetadata => formatter
                .write_str("nested-class metadata does not match the schema class registry"),
            Self::SchemaMismatch => formatter.write_str(
                "nested-class metadata schema identity does not match the supplied SchemaIr",
            ),
            Self::InvalidSchema => formatter
                .write_str("SchemaIr has invalid nested class ownership or class references"),
            Self::TooManyRecords => {
                formatter.write_str("nested-class metadata exceeds 100,000 owner records")
            }
            Self::TooManyModelNodes => {
                formatter.write_str("nested-class ownership validation exceeds 100,000 model nodes")
            }
            Self::ModuleTooDeep => {
                formatter.write_str("nested-class ownership validation exceeds module depth 256")
            }
        }
    }
}

impl std::error::Error for NestedMetadataError {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_identity: SchemaIdentity,
    owners: Vec<OwnerRecord>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SchemaIdentity {
    algorithm: String,
    sha256: String,
    bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerRecord {
    class_path: String,
    owner_class_path: String,
}

/// Parse the value of `extensions["pyo3_bindgen.nested_classes"]` and bind it to
/// the exact compact `SchemaIr` serialization.
pub(crate) fn parse_extension(
    raw: &[u8],
    schema: &SchemaIr,
) -> Result<NestedOwnerValidation, NestedMetadataError> {
    if raw.len() > MAX_METADATA_BYTES {
        return Err(NestedMetadataError::TooManyBytes);
    }
    check_json_depth(raw)?;
    let json: UniqueJsonValue =
        serde_json::from_slice(raw).map_err(|_| NestedMetadataError::InvalidJson)?;
    let normalized = serde_json::to_vec(&json).map_err(|_| NestedMetadataError::InvalidJson)?;
    let manifest: Manifest =
        serde_json::from_slice(&normalized).map_err(|_| NestedMetadataError::InvalidJson)?;
    if manifest.owners.len() > MAX_RECORDS {
        return Err(NestedMetadataError::TooManyRecords);
    }
    let expected = derive_owner_map(schema)?;
    if !schema_identity_matches(schema, &manifest.schema_identity)? {
        return Err(NestedMetadataError::SchemaMismatch);
    }
    let mut owners = NestedOwners::new();
    let mut previous_path: Option<&str> = None;
    for record in &manifest.owners {
        validate_path(&record.class_path)?;
        validate_path(&record.owner_class_path)?;
        if previous_path.is_some_and(|previous| previous >= record.class_path.as_str()) {
            return Err(NestedMetadataError::InvalidMetadata);
        }
        previous_path = Some(&record.class_path);
        if owners
            .insert(record.class_path.clone(), record.owner_class_path.clone())
            .is_some()
        {
            return Err(NestedMetadataError::InvalidMetadata);
        }
    }
    if owners != expected.owners {
        return Err(NestedMetadataError::InvalidMetadata);
    }
    let model_nodes = owners.len();
    Ok(NestedOwnerValidation {
        owners,
        model_nodes,
    })
}

/// Derive ownership for direct programmatic IR. Call only when the nested-class
/// generation option is enabled; legacy/default validation remains strict.
pub(crate) fn derive_owner_map(
    schema: &SchemaIr,
) -> Result<NestedOwnerValidation, NestedMetadataError> {
    let mut modules = BTreeMap::<String, &ModuleIr>::new();
    let mut class_modules = BTreeMap::<String, String>::new();
    let mut classes = BTreeMap::<String, &ClassIr>::new();
    let mut pending = schema
        .modules
        .iter()
        .map(|module| (module, 0usize))
        .collect::<Vec<_>>();
    let mut model_nodes = 0usize;

    while let Some((module, depth)) = pending.pop() {
        if depth > MAX_MODULE_DEPTH {
            return Err(NestedMetadataError::ModuleTooDeep);
        }
        model_nodes = model_nodes
            .checked_add(1)
            .ok_or(NestedMetadataError::TooManyModelNodes)?;
        if model_nodes > MAX_MODEL_NODES {
            return Err(NestedMetadataError::TooManyModelNodes);
        }
        validate_path(&module.name)?;
        if modules.insert(module.name.clone(), module).is_some() {
            return Err(NestedMetadataError::InvalidSchema);
        }
        for class in &module.classes {
            model_nodes = model_nodes
                .checked_add(1)
                .ok_or(NestedMetadataError::TooManyModelNodes)?;
            if model_nodes > MAX_MODEL_NODES {
                return Err(NestedMetadataError::TooManyModelNodes);
            }
            validate_path(&class.name)?;
            if classes.insert(class.name.clone(), class).is_some()
                || class_modules
                    .insert(class.name.clone(), module.name.clone())
                    .is_some()
            {
                return Err(NestedMetadataError::InvalidSchema);
            }
        }
        pending.extend(
            module
                .submodules
                .iter()
                .map(|submodule| (submodule, depth + 1)),
        );
    }

    if modules.keys().any(|path| classes.contains_key(path)) {
        return Err(NestedMetadataError::InvalidSchema);
    }

    let mut owners = NestedOwners::new();
    for (class_path, module_path) in &class_modules {
        let parent = parent_path(class_path).ok_or(NestedMetadataError::InvalidSchema)?;
        if parent == module_path {
            continue;
        }
        let Some(owner_module) = class_modules.get(parent) else {
            return Err(NestedMetadataError::InvalidSchema);
        };
        if owner_module != module_path {
            return Err(NestedMetadataError::InvalidSchema);
        }
        owners.insert(class_path.clone(), parent.to_owned());

        // Every dotted owner segment must be a class in this same real module.
        let mut cursor = parent;
        loop {
            if class_modules.get(cursor).map(String::as_str) != Some(module_path.as_str()) {
                return Err(NestedMetadataError::InvalidSchema);
            }
            let next_parent = parent_path(cursor).ok_or(NestedMetadataError::InvalidSchema)?;
            if next_parent == module_path {
                break;
            }
            cursor = next_parent;
        }
    }

    validate_class_references(&modules, &classes, &class_modules)?;
    if owners.len() > MAX_RECORDS {
        return Err(NestedMetadataError::TooManyRecords);
    }
    model_nodes = model_nodes
        .checked_add(owners.len())
        .ok_or(NestedMetadataError::TooManyModelNodes)?;
    if model_nodes > MAX_MODEL_NODES {
        return Err(NestedMetadataError::TooManyModelNodes);
    }
    let model_nodes = owners.len();
    Ok(NestedOwnerValidation {
        owners,
        model_nodes,
    })
}

/// Derive nested ownership from live modules after acquisition, without consulting Python.
pub(crate) fn derive_live_owner_map(
    roots: &[crate::syntax::Module],
) -> Result<NestedOwners, NestedMetadataError> {
    let mut modules = BTreeSet::new();
    let mut class_modules = BTreeMap::<String, String>::new();
    let mut pending = roots
        .iter()
        .map(|module| (module, 0usize))
        .collect::<Vec<_>>();
    let mut model_nodes = 0usize;
    while let Some((module, depth)) = pending.pop() {
        if depth > MAX_MODULE_DEPTH {
            return Err(NestedMetadataError::ModuleTooDeep);
        }
        model_nodes = model_nodes
            .checked_add(1 + module.classes.len())
            .ok_or(NestedMetadataError::TooManyModelNodes)?;
        if model_nodes > MAX_MODEL_NODES {
            return Err(NestedMetadataError::TooManyModelNodes);
        }
        let module_path = module.name.to_py();
        if validate_path(&module_path).is_err() {
            continue;
        }
        if !modules.insert(module_path.clone()) {
            return Err(NestedMetadataError::InvalidSchema);
        }
        for class in &module.classes {
            let class_path = class.name.to_py();
            if validate_path(&class_path).is_err() {
                continue;
            }
            if class_modules
                .insert(class_path, module_path.clone())
                .is_some()
            {
                return Err(NestedMetadataError::InvalidSchema);
            }
        }
        pending.extend(
            module
                .submodules
                .iter()
                .map(|submodule| (submodule, depth + 1)),
        );
    }
    if modules.iter().any(|path| class_modules.contains_key(path)) {
        return Err(NestedMetadataError::InvalidSchema);
    }

    let mut owners = NestedOwners::new();
    for (class_path, module_path) in &class_modules {
        let parent = parent_path(class_path).ok_or(NestedMetadataError::InvalidSchema)?;
        if parent == module_path {
            continue;
        }
        if class_modules.get(parent).map(String::as_str) != Some(module_path.as_str()) {
            continue;
        }
        let mut cursor = parent;
        let mut complete = true;
        loop {
            if class_modules.get(cursor).map(String::as_str) != Some(module_path.as_str()) {
                complete = false;
                break;
            }
            let Some(next) = parent_path(cursor) else {
                complete = false;
                break;
            };
            if next == module_path {
                break;
            }
            cursor = next;
        }
        if complete {
            owners.insert(class_path.clone(), parent.to_owned());
        }
    }
    if owners.len() > MAX_RECORDS {
        return Err(NestedMetadataError::TooManyRecords);
    }
    Ok(owners)
}

/// Assign deterministic companion Rust paths to validated nested class definitions.
pub(crate) fn assign_companion_paths(
    roots: &mut [crate::syntax::Module],
    owners: &NestedOwners,
) -> Result<(), NestedMetadataError> {
    if owners.is_empty() {
        return Ok(());
    }
    let mut module_for_class = BTreeMap::<String, String>::new();
    let mut module_paths = BTreeMap::<String, Vec<crate::syntax::Ident>>::new();
    let mut pending = roots.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        let module_path = module.name.to_py();
        for class in &module.classes {
            module_for_class.insert(class.name.to_py(), module_path.clone());
        }
        let mut ordinary_type_names = module
            .classes
            .iter()
            .filter(|class| class.name.parent().as_ref() == Some(&module.name))
            .map(|class| class.name.name().clone())
            .chain(module.enums.iter().map(|item| item.name.name().clone()))
            .chain(
                module
                    .submodules
                    .iter()
                    .map(|item| item.name.name().clone()),
            )
            .chain(module.type_vars.iter().map(|item| item.name.name().clone()))
            .chain(module.imports.iter().map(|item| item.target.name().clone()))
            .chain(module.nested_reserved_names.iter().cloned())
            .chain(module.prelude.iter().cloned())
            .collect::<Vec<_>>();
        ordinary_type_names.sort();
        ordinary_type_names.dedup();
        module_paths.insert(module_path, ordinary_type_names);
        pending.extend(&module.submodules);
    }

    let mut namespace_nodes = BTreeSet::new();
    for (class_path, owner_path) in owners {
        if !module_for_class.contains_key(class_path) || !module_for_class.contains_key(owner_path)
        {
            return Err(NestedMetadataError::InvalidSchema);
        }
        namespace_nodes.insert(class_path.clone());
        let mut cursor = owner_path.as_str();
        while owners.contains_key(cursor) {
            namespace_nodes.insert(cursor.to_owned());
            cursor = owners
                .get(cursor)
                .ok_or(NestedMetadataError::InvalidSchema)?;
        }
        namespace_nodes.insert(cursor.to_owned());
    }

    let mut siblings = BTreeMap::<String, Vec<String>>::new();
    for path in &namespace_nodes {
        let parent = parent_path(path).ok_or(NestedMetadataError::InvalidSchema)?;
        siblings
            .entry(parent.to_owned())
            .or_default()
            .push(path.clone());
    }
    let mut segment_for_class = BTreeMap::new();
    for (owner, mut children) in siblings {
        children.sort();
        if !module_paths.contains_key(&owner) && !module_for_class.contains_key(&owner) {
            return Err(NestedMetadataError::InvalidSchema);
        }
        let mut allocator = crate::syntax::naming::NameAllocator::default();
        for child in children {
            let name = child
                .rsplit('.')
                .next()
                .ok_or(NestedMetadataError::InvalidSchema)?;
            let preferred = crate::syntax::naming::rust_ident(
                &crate::syntax::Ident::from_py(name),
                crate::syntax::naming::SymbolKind::Module,
            )
            .ok_or(NestedMetadataError::InvalidSchema)?
            .to_string();
            let allocated = allocator.allocate(&preferred).to_string();
            segment_for_class.insert(child, allocated);
        }
    }

    let mut companion_for_module = BTreeMap::new();
    for (module, names) in module_paths {
        let mut allocator = crate::syntax::naming::NameAllocator::default();
        let existing = crate::syntax::naming::NameAllocator::from_python_names(
            names.iter(),
            crate::syntax::naming::SymbolKind::Class,
        );
        allocator.reserve_allocator(&existing);
        companion_for_module.insert(module, allocator.allocate("__nested_classes").to_string());
    }

    let mut pending = roots.iter_mut().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        let module_path = module.name.to_py();
        for class in &mut module.classes {
            let class_path = class.name.to_py();
            if !owners.contains_key(&class_path) {
                continue;
            }
            let companion = companion_for_module
                .get(&module_path)
                .ok_or(NestedMetadataError::InvalidSchema)?
                .clone();
            let mut chain = Vec::new();
            let mut cursor = class_path.as_str();
            loop {
                chain.push(cursor.to_owned());
                let Some(owner) = owners.get(cursor) else {
                    break;
                };
                cursor = owner;
            }
            chain.reverse();
            let mut segments = vec![companion];
            for item in &chain {
                segments.push(
                    segment_for_class
                        .get(item)
                        .ok_or(NestedMetadataError::InvalidSchema)?
                        .clone(),
                );
            }
            let final_segment = segments
                .last()
                .ok_or(NestedMetadataError::InvalidSchema)?
                .trim_start_matches("r#")
                .to_owned();
            segments.push(format!("{final_segment}Class"));
            class.nested_rust_segments = Some(segments);
            class.nested_python_module = Some(module_path.clone());
        }
        pending.extend(&mut module.submodules);
    }
    Ok(())
}

fn validate_class_references(
    modules: &BTreeMap<String, &ModuleIr>,
    classes: &BTreeMap<String, &ClassIr>,
    class_modules: &BTreeMap<String, String>,
) -> Result<(), NestedMetadataError> {
    let mut import_targets = BTreeSet::new();
    let mut canonical_definitions = modules.keys().cloned().collect::<BTreeSet<_>>();
    let mut definition_nodes = 0usize;
    for (class_path, class) in classes {
        for base in &class.base_classes {
            validate_path(base)?;
            if !classes.contains_key(base) {
                return Err(NestedMetadataError::InvalidSchema);
            }
        }
        let module_path = class_modules
            .get(class_path)
            .ok_or(NestedMetadataError::InvalidSchema)?;
        let parent = parent_path(class_path).ok_or(NestedMetadataError::InvalidSchema)?;
        if parent != module_path && !classes.contains_key(parent) {
            return Err(NestedMetadataError::InvalidSchema);
        }
    }
    for (module_path, module) in modules {
        let definition_count = module.classes.len()
            + module.enums.len()
            + module.functions.len()
            + module.properties.len()
            + module.submodules.len()
            + module.type_vars.len()
            + module
                .classes
                .iter()
                .map(|class| class.methods.len() + class.properties.len())
                .sum::<usize>();
        definition_nodes = definition_nodes
            .saturating_add(definition_count)
            .saturating_add(module.imports.len());
        for class in &module.classes {
            definition_nodes = definition_nodes.saturating_add(class.base_classes.len());
            for method in &class.methods {
                definition_nodes = definition_nodes.saturating_add(method.params.len());
            }
        }
        for enum_ir in &module.enums {
            definition_nodes = definition_nodes
                .saturating_add(enum_ir.variants.len())
                .saturating_add(enum_ir.aliases.len());
        }
        for function in &module.functions {
            definition_nodes = definition_nodes.saturating_add(function.params.len());
        }
        if definition_nodes > MAX_MODEL_NODES {
            return Err(NestedMetadataError::TooManyModelNodes);
        }
        let definitions = module_definitions(module_path, module)?;
        if definitions.len() != definition_count {
            return Err(NestedMetadataError::InvalidSchema);
        }
        canonical_definitions.extend(definitions.iter().cloned());
    }
    for (module_path, module) in modules {
        let definitions = module_definitions(module_path, module)?;
        for import in &module.imports {
            validate_path(&import.origin)?;
            validate_path(&import.target)?;
            if parent_path(&import.target) != Some(module_path.as_str())
                || classes.contains_key(&import.target)
                || modules.contains_key(&import.target)
                || !import_targets.insert(import.target.as_str())
            {
                return Err(NestedMetadataError::InvalidSchema);
            }
            if definitions.contains(&import.target) {
                return Err(NestedMetadataError::InvalidSchema);
            }
            if !canonical_definitions.contains(&import.origin) {
                return Err(NestedMetadataError::InvalidSchema);
            }
        }
    }
    Ok(())
}

fn module_definitions(
    module_path: &str,
    module: &ModuleIr,
) -> Result<BTreeSet<String>, NestedMetadataError> {
    let mut definitions = BTreeSet::new();
    for class in &module.classes {
        definitions.insert(class.name.clone());
    }
    for enum_ir in &module.enums {
        validate_path(&enum_ir.name)?;
        definitions.insert(enum_ir.name.clone());
    }
    for function in &module.functions {
        validate_path(&function.name)?;
        definitions.insert(function.name.clone());
    }
    for property in &module.properties {
        definitions.insert(join_member_path(module_path, &property.name)?);
    }
    for submodule in &module.submodules {
        validate_path(&submodule.name)?;
        definitions.insert(submodule.name.clone());
    }
    for name in &module.type_vars {
        definitions.insert(join_member_path(module_path, name)?);
    }
    for class in &module.classes {
        for method in &class.methods {
            validate_path(&method.name)?;
            definitions.insert(method.name.clone());
        }
        for property in &class.properties {
            definitions.insert(join_member_path(&class.name, &property.name)?);
        }
    }
    Ok(definitions)
}

fn join_member_path(parent: &str, member: &str) -> Result<String, NestedMetadataError> {
    if member.is_empty() || parent.len() + 1 + member.len() > MAX_PATH_BYTES {
        return Err(NestedMetadataError::InvalidSchema);
    }
    let path = format!("{parent}.{member}");
    validate_path(&path)?;
    Ok(path)
}

fn schema_identity_matches(
    schema: &SchemaIr,
    identity: &SchemaIdentity,
) -> Result<bool, NestedMetadataError> {
    if identity.algorithm != SCHEMA_HASH_ALGORITHM
        || identity.sha256.len() != 64
        || !identity
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Ok(false);
    }
    let mut sink = SchemaHash::default();
    serde_json::to_writer(&mut sink, schema).map_err(|_| NestedMetadataError::InvalidSchema)?;
    Ok(identity.bytes == sink.bytes && identity.sha256 == format!("{:x}", sink.hash.finalize()))
}

#[derive(Default)]
struct SchemaHash {
    hash: Sha256,
    bytes: u64,
}

impl std::io::Write for SchemaHash {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(u64::try_from(bytes.len()).map_err(std::io::Error::other)?)
            .ok_or_else(|| std::io::Error::other("schema length overflow"))?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn validate_path(path: &str) -> Result<(), NestedMetadataError> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.contains('\0')
        || path.contains("::")
        || path.split('.').any(str::is_empty)
    {
        return Err(NestedMetadataError::InvalidSchema);
    }
    Ok(())
}

fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('.').map(|(parent, _)| parent)
}

fn check_json_depth(raw: &[u8]) -> Result<(), NestedMetadataError> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in raw {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return Err(NestedMetadataError::JsonTooDeep);
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum UniqueJsonValue {
    Null(()),
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<UniqueJsonValue>),
    Object(BTreeMap<String, UniqueJsonValue>),
}

impl<'de> Deserialize<'de> for UniqueJsonValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = UniqueJsonValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JSON with unique object keys")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(UniqueJsonValue::Null(()))
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.visit_unit()
    }
    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(UniqueJsonValue::Bool(value))
    }
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(UniqueJsonValue::Number(Number::from(value)))
    }
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(UniqueJsonValue::Number(Number::from(value)))
    }
    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        Number::from_f64(value)
            .map(UniqueJsonValue::Number)
            .ok_or_else(|| E::custom("invalid JSON number"))
    }
    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        if value.len() > MAX_PATH_BYTES {
            return Err(E::custom("JSON string exceeds 4096 UTF-8 bytes"));
        }
        Ok(UniqueJsonValue::String(value.to_owned()))
    }
    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        if value.len() > MAX_PATH_BYTES {
            return Err(E::custom("JSON string exceeds 4096 UTF-8 bytes"));
        }
        Ok(UniqueJsonValue::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element()? {
            if values.len() == MAX_RECORDS {
                return Err(de::Error::custom("JSON array exceeds 100,000 entries"));
            }
            values.push(value);
        }
        Ok(UniqueJsonValue::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut values = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if key.len() > MAX_PATH_BYTES
                || values.len() == 7
                || !matches!(
                    key.as_str(),
                    "schema_identity"
                        | "algorithm"
                        | "sha256"
                        | "bytes"
                        | "owners"
                        | "class_path"
                        | "owner_class_path"
                )
            {
                return Err(de::Error::custom(
                    "JSON object exceeds bounded key or field limits",
                ));
            }
            if values.contains_key(&key) {
                return Err(de::Error::custom("duplicate JSON object key"));
            }
            let value = map.next_value::<UniqueJsonValue>()?;
            values.insert(key, value);
        }
        Ok(UniqueJsonValue::Object(values))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        EnumIr, EnumKindIr, FunctionIr, FunctionKindIr, ImportIr, MethodKindIr, ModuleIr,
        ParameterIr, ParameterKindIr,
    };

    fn fixture() -> SchemaIr {
        SchemaIr {
            modules: vec![ModuleIr {
                name: "pkg".into(),
                docstring: None,
                is_package: true,
                classes: vec![
                    class("pkg.Outer", vec![]),
                    class("pkg.Outer.Inner", vec!["pkg.Base.Inner".into()]),
                    class("pkg.Base", vec![]),
                    class("pkg.Base.Inner", vec![]),
                ],
                enums: vec![],
                properties: vec![],
                submodules: vec![],
                prelude: vec!["Alias".into()],
                imports: vec![
                    ImportIr {
                        origin: "pkg.Outer.Inner".into(),
                        target: "pkg.Alias".into(),
                    },
                    ImportIr {
                        origin: "pkg.generic_function".into(),
                        target: "pkg.GenericAlias".into(),
                    },
                ],
                functions: vec![FunctionIr {
                    name: "pkg.generic_function".into(),
                    kind: FunctionKindIr::Function,
                    params: vec![],
                    return_type: String::new(),
                    docstring: None,
                }],
                type_vars: vec![],
            }],
        }
    }

    fn empty_module(name: String) -> ModuleIr {
        ModuleIr {
            name,
            docstring: None,
            is_package: true,
            classes: vec![],
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }
    }

    fn schema_with_module_depth(depth: usize) -> SchemaIr {
        let mut child = empty_module(format!("pkg.M{depth}"));
        for index in (0..depth).rev() {
            let mut parent = empty_module(format!("pkg.M{index}"));
            parent.submodules.push(child);
            child = parent;
        }
        SchemaIr {
            modules: vec![child],
        }
    }

    fn class(name: &str, base_classes: Vec<String>) -> ClassIr {
        ClassIr {
            name: name.into(),
            base_classes,
            docstring: None,
            methods: vec![],
            properties: vec![],
        }
    }

    fn extension(schema: &SchemaIr) -> Vec<u8> {
        let mut sink = SchemaHash::default();
        serde_json::to_writer(&mut sink, schema).unwrap();
        let sha256 = format!("{:x}", sink.hash.finalize());
        let owners = derive_owner_map(schema).unwrap().owners;
        serde_json::to_vec(&serde_json::json!({
            "schema_identity": {"algorithm": SCHEMA_HASH_ALGORITHM, "sha256": sha256, "bytes": sink.bytes},
            "owners": owners.into_iter().map(|(class_path, owner_class_path)| serde_json::json!({"class_path":class_path,"owner_class_path":owner_class_path})).collect::<Vec<_>>(),
        })).unwrap()
    }

    #[test]
    fn derives_and_parses_complete_owner_chain_with_alias_and_nested_base() {
        let schema = fixture();
        let owners = derive_owner_map(&schema).unwrap();
        assert_eq!(owners.model_nodes, owners.owners.len());
        assert_eq!(
            owners.owners.get("pkg.Outer.Inner").map(String::as_str),
            Some("pkg.Outer")
        );
        assert_eq!(
            owners.owners.get("pkg.Base.Inner").map(String::as_str),
            Some("pkg.Base")
        );
        let parsed = parse_extension(&extension(&schema), &schema).unwrap();
        assert_eq!(parsed.owners, owners.owners);
        assert_eq!(parsed.model_nodes, owners.model_nodes);
    }

    #[test]
    fn rejects_duplicate_keys_and_closed_fields() {
        let schema = fixture();
        assert_eq!(
            parse_extension(br#"{"owners":[],"owners":[]}"#, &schema),
            Err(NestedMetadataError::InvalidJson)
        );
        let good = String::from_utf8(extension(&schema)).unwrap();
        let with_unknown = format!("{{\"extra\":true,{}", &good[1..]);
        assert_eq!(
            parse_extension(with_unknown.as_bytes(), &schema),
            Err(NestedMetadataError::InvalidJson)
        );
        let mut invalid = schema.clone();
        invalid.modules[0].imports[1].origin = "pkg.missing_definition".into();
        assert_eq!(
            derive_owner_map(&invalid),
            Err(NestedMetadataError::InvalidSchema)
        );
    }

    #[test]
    fn independent_schema_oracle_accepts_valid_and_rejects_invalid_metadata() {
        let schema = jsonschema::validator_for(
            &serde_json::from_str(include_str!("../../../schemas/nested_classes.json")).unwrap(),
        )
        .unwrap();
        let fixture = fixture();
        let valid: serde_json::Value = serde_json::from_slice(&extension(&fixture)).unwrap();
        assert!(schema.is_valid(&valid));

        let mut invalid = valid;
        invalid["owners"][0]["unexpected"] = serde_json::json!(true);
        assert!(!schema.is_valid(&invalid));

        let mut multibyte: serde_json::Value =
            serde_json::from_slice(&extension(&fixture)).unwrap();
        multibyte["owners"][0]["class_path"] = serde_json::json!("é".repeat(2_049));
        assert!(schema.is_valid(&multibyte));
        assert_eq!(
            parse_extension(&serde_json::to_vec(&multibyte).unwrap(), &fixture),
            Err(NestedMetadataError::InvalidJson)
        );
    }

    #[test]
    fn rejects_duplicate_records_missing_records_and_non_class_owners() {
        let schema = fixture();
        let valid = extension(&schema);
        let mut duplicate: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        let first = duplicate["owners"][0].clone();
        duplicate["owners"].as_array_mut().unwrap().insert(1, first);
        assert_eq!(
            parse_extension(&serde_json::to_vec(&duplicate).unwrap(), &schema),
            Err(NestedMetadataError::InvalidMetadata),
        );

        let mut missing: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        missing["owners"].as_array_mut().unwrap().pop();
        assert_eq!(
            parse_extension(&serde_json::to_vec(&missing).unwrap(), &schema),
            Err(NestedMetadataError::InvalidMetadata),
        );

        let mut non_class: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        non_class["owners"][0]["owner_class_path"] = serde_json::json!("pkg");
        assert_eq!(
            parse_extension(&serde_json::to_vec(&non_class).unwrap(), &schema),
            Err(NestedMetadataError::InvalidMetadata),
        );
    }

    #[test]
    fn rejects_hash_mismatch_missing_owner_and_incomplete_chain() {
        let schema = fixture();
        let mut bytes = extension(&schema);
        let position = bytes
            .windows(64)
            .position(|window| window.iter().all(u8::is_ascii_hexdigit))
            .unwrap();
        bytes[position] = if bytes[position] == b'0' { b'1' } else { b'0' };
        assert_eq!(
            parse_extension(&bytes, &schema),
            Err(NestedMetadataError::SchemaMismatch)
        );

        let mut missing = fixture();
        missing.modules[0]
            .classes
            .retain(|class| class.name != "pkg.Outer");
        assert_eq!(
            derive_owner_map(&missing),
            Err(NestedMetadataError::InvalidSchema)
        );

        let mut dangling_base = fixture();
        dangling_base.modules[0].classes[1].base_classes = vec!["pkg.NoSuch.Inner".into()];
        assert_eq!(
            derive_owner_map(&dangling_base),
            Err(NestedMetadataError::InvalidSchema)
        );
    }

    #[test]
    fn rejects_direct_class_owner_records_and_wrong_owner_module() {
        let schema = fixture();
        let mut bytes: serde_json::Value = serde_json::from_slice(&extension(&schema)).unwrap();
        bytes["owners"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"class_path":"pkg.Outer","owner_class_path":"pkg"}));
        bytes["owners"]
            .as_array_mut()
            .unwrap()
            .sort_by_key(|value| value["class_path"].as_str().unwrap().to_owned());
        assert_eq!(
            parse_extension(&serde_json::to_vec(&bytes).unwrap(), &schema),
            Err(NestedMetadataError::InvalidMetadata)
        );

        let mut wrong_module = fixture();
        wrong_module.modules[0].classes[1].name = "other.Outer.Inner".into();
        assert_eq!(
            derive_owner_map(&wrong_module),
            Err(NestedMetadataError::InvalidSchema)
        );
    }

    #[test]
    fn rejects_duplicate_module_identities_and_alias_definition_collisions() {
        let mut duplicate_modules = fixture();
        duplicate_modules
            .modules
            .push(duplicate_modules.modules[0].clone());
        assert_eq!(
            derive_owner_map(&duplicate_modules),
            Err(NestedMetadataError::InvalidSchema)
        );

        let mut collision = fixture();
        collision.modules[0].imports[0].target = "pkg.Existing".into();
        collision.modules[0]
            .classes
            .push(class("pkg.Existing", vec![]));
        assert_eq!(
            derive_owner_map(&collision),
            Err(NestedMetadataError::InvalidSchema)
        );

        let mut wrong_kind_owner = fixture();
        wrong_kind_owner.modules[0]
            .classes
            .retain(|class| class.name != "pkg.Outer");
        wrong_kind_owner.modules[0].enums.push(EnumIr {
            name: "pkg.Outer".into(),
            kind: EnumKindIr::Enum,
            variants: vec![],
            aliases: vec![],
            docstring: None,
            is_flag: false,
            is_open: false,
            string_backed: false,
            plain_mirror: false,
        });
        assert_eq!(
            derive_owner_map(&wrong_kind_owner),
            Err(NestedMetadataError::InvalidSchema)
        );
    }

    #[test]
    fn checks_module_depth_before_schema_hashing_and_accepts_the_ceiling() {
        assert!(derive_owner_map(&schema_with_module_depth(MAX_MODULE_DEPTH)).is_ok());

        let mut too_deep =
            std::mem::ManuallyDrop::new(schema_with_module_depth(MAX_MODULE_DEPTH + 1));
        let metadata = br#"{"schema_identity":{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"0000000000000000000000000000000000000000000000000000000000000000","bytes":0},"owners":[]}"#;
        assert_eq!(
            parse_extension(metadata, &too_deep),
            Err(NestedMetadataError::ModuleTooDeep)
        );

        let mut pending = std::mem::take(&mut too_deep.modules);
        while let Some(mut module) = pending.pop() {
            pending.append(&mut module.submodules);
        }
    }

    #[test]
    fn enforces_byte_record_path_and_model_limits() {
        let schema = fixture();
        assert_eq!(
            parse_extension(&vec![b' '; MAX_METADATA_BYTES + 1], &schema),
            Err(NestedMetadataError::TooManyBytes)
        );
        let deep = format!("{{\"x\":{}}}", "[".repeat(MAX_JSON_DEPTH));
        assert_eq!(
            parse_extension(deep.as_bytes(), &schema),
            Err(NestedMetadataError::JsonTooDeep)
        );
        let oversized_text = format!("{{\"text\":\"{}\"}}", "x".repeat(MAX_PATH_BYTES + 1));
        assert_eq!(
            parse_extension(oversized_text.as_bytes(), &schema),
            Err(NestedMetadataError::InvalidJson)
        );
        let oversized_records = format!("{{\"owners\":[{}]}}", "{},".repeat(MAX_RECORDS) + "{}");
        assert_eq!(
            parse_extension(oversized_records.as_bytes(), &schema),
            Err(NestedMetadataError::InvalidJson)
        );
        assert_eq!(
            validate_path(&"x".repeat(MAX_PATH_BYTES + 1)),
            Err(NestedMetadataError::InvalidSchema)
        );
        let mut large = SchemaIr {
            modules: Vec::new(),
        };
        large.modules.push(ModuleIr {
            name: "pkg".into(),
            docstring: None,
            is_package: true,
            classes: (0..MAX_MODEL_NODES)
                .map(|index| class(&format!("pkg.C{index}"), vec![]))
                .collect(),
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        });
        assert_eq!(
            derive_owner_map(&large),
            Err(NestedMetadataError::TooManyModelNodes)
        );
    }

    #[allow(dead_code)]
    fn _keep_public_ir_fixtures_typechecked(
        _: FunctionIr,
        _: FunctionKindIr,
        _: MethodKindIr,
        _: ParameterIr,
        _: ParameterKindIr,
    ) {
    }
}
