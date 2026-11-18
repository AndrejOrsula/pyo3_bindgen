use super::{Change, ComparisonError, ComparisonOptions, Impact, reader};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::mem;
use syn::parse::Parser;
use syn::punctuated::Punctuated;

struct Changes<'a> {
    values: Vec<Change>,
    options: &'a ComparisonOptions,
    encoded_bytes: usize,
}

#[derive(Clone, Copy)]
struct Impacts {
    rust: Impact,
    python: Impact,
}

impl Changes<'_> {
    fn push(
        &mut self,
        path: &str,
        category: &'static str,
        detail: &str,
        impacts: Impacts,
        before: &Value,
        after: &Value,
    ) -> Result<(), ComparisonError> {
        if before == after {
            return Ok(());
        }
        if self.values.len() >= self.options.max_changes {
            return Err(ComparisonError::new(
                "comparison_change_limit",
                "comparison exceeds its change-count limit",
            ));
        }
        // Measure borrowed fields before cloning any retained change payload.
        let mut counter = Counter {
            bytes: self.encoded_bytes,
            maximum: self.options.max_output_bytes,
        };
        for value in [before, after] {
            serde_json::to_writer(&mut counter, value)
                .map_err(|_| super::writer::output_limit())?;
        }
        for value in [path, detail, category] {
            serde_json::to_writer(&mut counter, value)
                .map_err(|_| super::writer::output_limit())?;
        }
        self.encoded_bytes = counter.bytes;
        self.values.push(Change {
            path: path.to_owned(),
            category,
            detail: detail.to_owned(),
            rust: impacts.rust,
            python: impacts.python,
            before: before.clone(),
            after: after.clone(),
        });
        Ok(())
    }
}

struct Counter {
    bytes: usize,
    maximum: usize,
}
impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.maximum.saturating_sub(self.bytes) {
            return Err(io::Error::other("comparison output cap"));
        }
        self.bytes += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Index<'a> = BTreeMap<Vec<String>, &'a Value>;
fn index<'a>(values: &'a Value, fields: &[&str]) -> Index<'a> {
    values
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| (reader::key(item, fields), item))
        .collect()
}
fn path<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or("")
}
/// A recorded callable signature with its elidable lifetime parameters elided.
///
/// A lifetime parameter without bounds that appears exactly once, in a parameter
/// type, declares the same late-bound lifetime as `'_` there. Rewriting both sides
/// into this form keeps `fn f<'py>(py: Python<'py>)` and `fn f(py: Python<'_>)` from
/// being reported as a signature change. Values that are not callable signatures are
/// returned unchanged.
fn elided_signature(value: &Value) -> Value {
    let Some(text) = value.as_str() else {
        return value.clone();
    };
    let Ok(mut signature) = syn::parse_str::<syn::Signature>(text) else {
        return value.clone();
    };
    let elidable = signature
        .generics
        .params
        .iter()
        .filter_map(|param| match param {
            syn::GenericParam::Lifetime(param) if param.bounds.is_empty() => {
                Some(param.lifetime.ident.to_string())
            }
            _ => None,
        })
        .filter(|name| {
            let inputs = &signature.inputs;
            let (output, generics, where_clause) = (
                &signature.output,
                &signature.generics.params,
                &signature.generics.where_clause,
            );
            lifetime_uses(&quote::quote!(#inputs), name) == 1
                && lifetime_uses(&quote::quote!(#output #where_clause), name) == 0
                // The declaration itself is the only use among the generic parameters.
                && lifetime_uses(&quote::quote!(#generics), name) == 1
        })
        .collect::<BTreeSet<_>>();
    if elidable.is_empty() {
        return value.clone();
    }
    signature.generics.params = mem::take(&mut signature.generics.params)
        .into_pairs()
        .filter(|pair| {
            !matches!(pair.value(), syn::GenericParam::Lifetime(param)
                if elidable.contains(&param.lifetime.ident.to_string()))
        })
        .collect();
    if signature.generics.params.is_empty() {
        signature.generics.lt_token = None;
        signature.generics.gt_token = None;
    }
    let inputs = &signature.inputs;
    let inputs = elide_lifetimes(quote::quote!(#inputs), &elidable);
    match Parser::parse2(
        Punctuated::<syn::FnArg, syn::Token![,]>::parse_terminated,
        inputs,
    ) {
        Ok(inputs) => {
            signature.inputs = inputs;
            Value::String(quote::ToTokens::to_token_stream(&signature).to_string())
        }
        Err(_) => value.clone(),
    }
}

/// How many times `tokens` mention the lifetime `'name`, at any nesting depth.
fn lifetime_uses(tokens: &proc_macro2::TokenStream, name: &str) -> usize {
    let mut uses = 0;
    let mut tokens = tokens.clone().into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            proc_macro2::TokenTree::Group(group) => uses += lifetime_uses(&group.stream(), name),
            proc_macro2::TokenTree::Punct(punct)
                if punct.as_char() == '\''
                    && matches!(tokens.peek(), Some(proc_macro2::TokenTree::Ident(ident)) if ident == name) =>
            {
                uses += 1;
            }
            _ => {}
        }
    }
    uses
}

/// `tokens` with each lifetime named in `names` replaced by `'_`.
fn elide_lifetimes(
    tokens: proc_macro2::TokenStream,
    names: &BTreeSet<String>,
) -> proc_macro2::TokenStream {
    let mut output = proc_macro2::TokenStream::new();
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            proc_macro2::TokenTree::Group(group) => {
                let mut elided = proc_macro2::Group::new(
                    group.delimiter(),
                    elide_lifetimes(group.stream(), names),
                );
                elided.set_span(group.span());
                output.extend([proc_macro2::TokenTree::Group(elided)]);
            }
            proc_macro2::TokenTree::Punct(punct) if punct.as_char() == '\'' => {
                output.extend([proc_macro2::TokenTree::Punct(punct)]);
                if let Some(proc_macro2::TokenTree::Ident(ident)) =
                    tokens.next_if(|next| matches!(next, proc_macro2::TokenTree::Ident(ident) if names.contains(&ident.to_string())))
                {
                    output.extend([proc_macro2::TokenTree::Ident(proc_macro2::Ident::new(
                        "_",
                        ident.span(),
                    ))]);
                }
            }
            token => output.extend([token]),
        }
    }
    output
}

fn stripped_docs(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(stripped_docs).collect()),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .filter(|(key, _)| key.as_str() != "docs")
                .map(|(key, value)| (key.clone(), stripped_docs(value)))
                .collect(),
        ),
        value => value.clone(),
    }
}

/// Compares values while ignoring every `docs` field at any nesting depth.
fn equal_ignoring_docs(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| equal_ignoring_docs(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            let left_len = left.len() - usize::from(left.contains_key("docs"));
            let right_len = right.len() - usize::from(right.contains_key("docs"));
            left_len == right_len
                && left
                    .iter()
                    .filter(|(key, _)| key.as_str() != "docs")
                    .all(|(key, left_value)| {
                        right
                            .get(key)
                            .is_some_and(|right_value| equal_ignoring_docs(left_value, right_value))
                    })
        }
        _ => left == right,
    }
}

/// Compares an interface after recursive docs removal and root-signature elision.
fn interfaces_equal_ignoring_docs(left: &Value, right: &Value) -> bool {
    let (Some(left), Some(right)) = (left.as_object(), right.as_object()) else {
        return equal_ignoring_docs(left, right);
    };
    let left_len = left.len() - usize::from(left.contains_key("docs"));
    let right_len = right.len() - usize::from(right.contains_key("docs"));
    left_len == right_len
        && left
            .iter()
            .filter(|(key, _)| key.as_str() != "docs")
            .all(|(key, left_value)| {
                right.get(key).is_some_and(|right_value| {
                    if key == "signature" {
                        elided_signature(left_value) == elided_signature(right_value)
                    } else {
                        equal_ignoring_docs(left_value, right_value)
                    }
                })
            })
}

fn sorted_strings(value: &Value) -> Value {
    let mut values = value.as_array().cloned().unwrap_or_default();
    values.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    values.dedup();
    Value::Array(values)
}
fn lost_strings(old: &Value, new: &Value) -> bool {
    let new: rustc_hash::FxHashSet<_> = new
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    old.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|value| !new.contains(value))
}

pub(super) fn compare(
    old: &Value,
    new: &Value,
    options: &ComparisonOptions,
) -> Result<Vec<Change>, ComparisonError> {
    let mut changes = Changes {
        values: Vec::new(),
        options,
        encoded_bytes: 0,
    };
    for field in ["generator_version", "selected_model"] {
        changes.push(
            "",
            "generation_observation",
            field,
            Impacts {
                rust: Impact::None,
                python: Impact::None,
            },
            &old[field],
            &new[field],
        )?;
    }
    interfaces(old, new, &mut changes)?;
    for (name, keys, identity) in [
        ("wrappers", &["python_path"][..], "python_path"),
        ("enums", &["python_path"][..], "python_path"),
        ("properties", &["python_path"][..], "python_path"),
        ("callables", &["python_path", "kind"][..], "python_path"),
        ("builders", &["path"][..], "path"),
        ("exports", &["origin", "kind", "target"][..], "origin"),
        ("aliases", &["path"][..], "path"),
    ] {
        let left = index(&old[name], keys);
        let right = index(&new[name], keys);
        let identities: BTreeSet<_> = left.keys().chain(right.keys()).collect();
        for key in identities {
            match (left.get(key), right.get(key)) {
                (Some(before), Some(after)) => match name {
                    "callables" => callable(before, after, &mut changes)?,
                    "builders" => builder(before, after, &mut changes)?,
                    "wrappers" => wrapper(before, after, &mut changes)?,
                    "enums" => enum_surface(before, after, &mut changes)?,
                    "properties" => property(before, after, &mut changes)?,
                    "aliases" => {
                        changes.push(
                            path(before, identity),
                            "type_alias",
                            "target",
                            Impacts {
                                rust: Impact::Breaking,
                                python: Impact::None,
                            },
                            &before["target"],
                            &after["target"],
                        )?;
                        changes.push(
                            path(before, identity),
                            "documentation",
                            "alias docs",
                            Impacts {
                                rust: Impact::None,
                                python: Impact::None,
                            },
                            &before["docs"],
                            &after["docs"],
                        )?;
                        for field in ["python_path", "visibility"] {
                            changes.push(
                                path(before, identity),
                                "type_alias",
                                field,
                                Impacts {
                                    rust: Impact::Review,
                                    python: Impact::None,
                                },
                                &before[field],
                                &after[field],
                            )?;
                        }
                    }
                    _ => changes.push(
                        path(before, identity),
                        "export",
                        "export mapping",
                        Impacts {
                            rust: Impact::Breaking,
                            python: Impact::Review,
                        },
                        before,
                        after,
                    )?,
                },
                (Some(before), None) => changes.push(
                    path(before, identity),
                    "removal",
                    name,
                    Impacts {
                        rust: Impact::Breaking,
                        python: if name == "callables" {
                            Impact::Breaking
                        } else {
                            Impact::Review
                        },
                    },
                    before,
                    &Value::Null,
                )?,
                (None, Some(after)) => changes.push(
                    path(after, identity),
                    "addition",
                    name,
                    Impacts {
                        rust: Impact::Compatible,
                        python: Impact::Compatible,
                    },
                    &Value::Null,
                    after,
                )?,
                _ => {}
            }
        }
    }
    let left = fallback_index(&old["precision"]["fallbacks"]);
    let right = fallback_index(&new["precision"]["fallbacks"]);
    for (key, value) in &right {
        if !left.contains_key(key) {
            changes.push(
                path(&value["position"], "symbol"),
                "precision_loss",
                "selection fallback added",
                Impacts {
                    rust: Impact::Review,
                    python: Impact::None,
                },
                &Value::Null,
                value,
            )?;
        }
    }
    for (key, value) in &left {
        if !right.contains_key(key) {
            changes.push(
                path(&value["position"], "symbol"),
                "precision_gain",
                "selection fallback removed",
                Impacts {
                    rust: Impact::Compatible,
                    python: Impact::None,
                },
                value,
                &Value::Null,
            )?;
        }
    }
    changes
        .values
        .sort_by(|a, b| (&a.path, a.category, &a.detail).cmp(&(&b.path, b.category, &b.detail)));
    Ok(changes.values)
}

fn fallback_index(value: &Value) -> BTreeMap<String, &Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| (item.to_string(), item))
        .collect()
}

fn interfaces(old: &Value, new: &Value, changes: &mut Changes<'_>) -> Result<(), ComparisonError> {
    let left: Index<'_> = old["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| (reader::interface_key(item), item))
        .collect();
    let right: Index<'_> = new["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| (reader::interface_key(item), item))
        .collect();
    let keys: BTreeSet<_> = left.keys().chain(right.keys()).collect();
    for key in keys {
        match (left.get(key), right.get(key)) {
            (Some(before), Some(after)) => {
                let name = path(before, "path");
                if interfaces_equal_ignoring_docs(before, after) {
                    changes.push(
                        name,
                        "documentation",
                        "Rust declaration docs",
                        Impacts {
                            rust: Impact::None,
                            python: Impact::None,
                        },
                        before,
                        after,
                    )?;
                    continue;
                }
                for field in [
                    "signature",
                    "visibility",
                    "fields",
                    "tuple_shape",
                    "value",
                    "variants",
                    "repr",
                    "target",
                ] {
                    if (field == "signature"
                        && elided_signature(&before[field]) == elided_signature(&after[field]))
                        || equal_ignoring_docs(&before[field], &after[field])
                    {
                        continue;
                    }
                    let bare_before = stripped_docs(&before[field]);
                    let bare_after = stripped_docs(&after[field]);
                    let category = match field {
                        "signature" => "signature",
                        "value" | "variants" | "repr" => "value_or_enum",
                        "visibility" => "availability",
                        _ => "type_or_layout",
                    };
                    changes.push(
                        name,
                        category,
                        field,
                        Impacts {
                            rust: Impact::Breaking,
                            python: Impact::None,
                        },
                        &bare_before,
                        &bare_after,
                    )?;
                }
                for field in ["exposure", "derives", "supertraits"] {
                    let impact = if lost_strings(&before[field], &after[field]) {
                        Impact::Breaking
                    } else {
                        Impact::Review
                    };
                    changes.push(
                        name,
                        "availability",
                        field,
                        Impacts {
                            rust: impact,
                            python: Impact::None,
                        },
                        &sorted_strings(&before[field]),
                        &sorted_strings(&after[field]),
                    )?;
                }
                changes.push(
                    name,
                    "documentation",
                    "Rust declaration docs",
                    Impacts {
                        rust: Impact::None,
                        python: Impact::None,
                    },
                    &before["docs"],
                    &after["docs"],
                )?;
            }
            (Some(before), None) => changes.push(
                path(before, "path"),
                "removal",
                "Rust declaration",
                Impacts {
                    rust: Impact::Breaking,
                    python: Impact::None,
                },
                before,
                &Value::Null,
            )?,
            (None, Some(after)) => {
                let impact =
                    if ["trait_fn", "trait_type", "trait_const"].contains(&path(after, "kind")) {
                        Impact::Breaking
                    } else {
                        Impact::Compatible
                    };
                changes.push(
                    path(after, "path"),
                    "addition",
                    "Rust declaration",
                    Impacts {
                        rust: impact,
                        python: Impact::None,
                    },
                    &Value::Null,
                    after,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn callable(
    before: &Value,
    after: &Value,
    changes: &mut Changes<'_>,
) -> Result<(), ComparisonError> {
    let name = path(before, "python_path");
    let old_paths = sorted_strings(&before["rust_paths"]);
    let new_paths = sorted_strings(&after["rust_paths"]);
    let rename = old_paths.as_array().is_some_and(|values| values.len() == 1)
        && new_paths.as_array().is_some_and(|values| values.len() == 1);
    changes.push(
        name,
        if rename { "rename" } else { "availability" },
        "Rust callable paths",
        Impacts {
            rust: if lost_strings(&old_paths, &new_paths) {
                Impact::Breaking
            } else {
                Impact::Review
            },
            python: Impact::None,
        },
        &old_paths,
        &new_paths,
    )?;
    for field in ["signature_readable", "source_member", "exposures"] {
        let (left, right) = if field == "exposures" {
            (
                sorted_strings(&before[field]),
                sorted_strings(&after[field]),
            )
        } else {
            (before[field].clone(), after[field].clone())
        };
        changes.push(
            name,
            "calling_requirements",
            field,
            Impacts {
                rust: Impact::Review,
                python: Impact::Review,
            },
            &left,
            &right,
        )?;
    }
    let uncertain_parameters = !before["signature_readable"].as_bool().unwrap_or(false)
        || !after["signature_readable"].as_bool().unwrap_or(false)
        || has_synthetic_parameters(&before["parameters"])
        || has_synthetic_parameters(&after["parameters"]);
    parameters(
        name,
        &before["parameters"],
        &after["parameters"],
        ParameterSurface::Callable,
        PythonSignatureConfidence::from_uncertain(uncertain_parameters),
        changes,
    )
}

fn has_synthetic_parameters(parameters: &Value) -> bool {
    parameters
        .as_array()
        .into_iter()
        .flatten()
        .any(|parameter| parameter["kind"] == "synthetic")
}

fn required(parameter: &Value) -> bool {
    parameter["has_default"] == false
        && !["VarPositional", "VarKeyword"].contains(&path(parameter, "kind"))
}

#[derive(Clone, Copy)]
enum ParameterSurface {
    Callable,
    Builder,
}

#[derive(Clone, Copy)]
enum PythonSignatureConfidence {
    Known,
    Uncertain,
}

impl PythonSignatureConfidence {
    fn from_uncertain(uncertain: bool) -> Self {
        if uncertain {
            Self::Uncertain
        } else {
            Self::Known
        }
    }

    const fn is_uncertain(self) -> bool {
        matches!(self, Self::Uncertain)
    }
}

fn parameters(
    name: &str,
    before: &Value,
    after: &Value,
    surface: ParameterSurface,
    python_confidence: PythonSignatureConfidence,
    changes: &mut Changes<'_>,
) -> Result<(), ComparisonError> {
    let names = |value: &Value| -> Value {
        Value::Array(
            value
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| item["python_name"].clone())
                .collect(),
        )
    };
    let old_names = names(before);
    let new_names = names(after);
    if sorted_strings(&old_names) == sorted_strings(&new_names) {
        changes.push(
            name,
            if matches!(surface, ParameterSurface::Builder) {
                "builder_requirement"
            } else {
                "calling_requirements"
            },
            "parameter order",
            Impacts {
                rust: if matches!(surface, ParameterSurface::Builder) {
                    Impact::Breaking
                } else {
                    Impact::None
                },
                python: if python_confidence.is_uncertain() {
                    Impact::Review
                } else {
                    Impact::Breaking
                },
            },
            &old_names,
            &new_names,
        )?;
    }
    let left = index(before, &["python_name"]);
    let right = index(after, &["python_name"]);
    let old_accepts_arbitrary_keywords = before
        .as_array()
        .into_iter()
        .flatten()
        .any(|parameter| parameter["kind"] == "VarKeyword");
    let keys: BTreeSet<_> = left.keys().chain(right.keys()).collect();
    for key in keys {
        match (left.get(key), right.get(key)) {
            (Some(old), Some(new)) => {
                for field in if matches!(surface, ParameterSurface::Builder) {
                    &["kind", "has_default", "required"][..]
                } else {
                    &[
                        "kind",
                        "has_default",
                        "ordinal",
                        "original_ordinal",
                        "rust_name",
                    ][..]
                } {
                    let detail = format!("{} {field}", path(old, "python_name"));
                    let positional_kind_change = if *field == "kind" {
                        match (path(old, "kind"), path(new, "kind")) {
                            ("PositionalOnly", "PositionalOrKeyword") => {
                                Some(if old_accepts_arbitrary_keywords {
                                    Impact::Breaking
                                } else {
                                    Impact::Compatible
                                })
                            }
                            ("PositionalOrKeyword", "PositionalOnly") => Some(Impact::Breaking),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let impact = if (*field == "has_default" && new[*field] == true)
                        || (*field == "required" && new[*field] == false)
                    {
                        Impact::Compatible
                    } else {
                        Impact::Breaking
                    };
                    changes.push(
                        name,
                        if matches!(surface, ParameterSurface::Builder) {
                            "builder_requirement"
                        } else if *field == "has_default" {
                            "default_presence"
                        } else {
                            "calling_requirements"
                        },
                        &detail,
                        Impacts {
                            rust: if positional_kind_change.is_some()
                                || matches!(surface, ParameterSurface::Callable)
                            {
                                Impact::None
                            } else {
                                impact
                            },
                            python: if let Some(positional_impact) = positional_kind_change {
                                if python_confidence.is_uncertain() {
                                    Impact::Review
                                } else {
                                    positional_impact
                                }
                            } else if *field == "rust_name" {
                                Impact::None
                            } else if python_confidence.is_uncertain() {
                                Impact::Review
                            } else {
                                impact
                            },
                        },
                        &old[*field],
                        &new[*field],
                    )?;
                }
            }
            (None, Some(new)) => {
                let impact = if required(new) {
                    Impact::Breaking
                } else {
                    Impact::Compatible
                };
                changes.push(
                    name,
                    if matches!(surface, ParameterSurface::Builder) {
                        "builder_requirement"
                    } else if required(new) {
                        "required_argument_added"
                    } else {
                        "optional_argument_added"
                    },
                    path(new, "python_name"),
                    Impacts {
                        rust: if matches!(surface, ParameterSurface::Builder) {
                            impact
                        } else {
                            Impact::None
                        },
                        python: if python_confidence.is_uncertain() {
                            Impact::Review
                        } else {
                            impact
                        },
                    },
                    &Value::Null,
                    new,
                )?;
            }
            (Some(old), None) => changes.push(
                name,
                if matches!(surface, ParameterSurface::Builder) {
                    "builder_requirement"
                } else {
                    "argument_removed"
                },
                path(old, "python_name"),
                Impacts {
                    rust: if matches!(surface, ParameterSurface::Builder) {
                        Impact::Breaking
                    } else {
                        Impact::None
                    },
                    python: if python_confidence.is_uncertain() {
                        Impact::Review
                    } else {
                        Impact::Breaking
                    },
                },
                old,
                &Value::Null,
            )?,
            _ => {}
        }
    }
    Ok(())
}

fn builder(
    before: &Value,
    after: &Value,
    changes: &mut Changes<'_>,
) -> Result<(), ComparisonError> {
    let name = path(before, "path");
    parameters(
        name,
        &before["parameters"],
        &after["parameters"],
        ParameterSurface::Builder,
        PythonSignatureConfidence::Known,
        changes,
    )?;
    for field in [
        "rust_type",
        "visibility",
        "entry_functions",
        "setters",
        "call",
        "exposures",
        "python_path",
        "source_member",
        "class",
        "dispatcher",
    ] {
        let sequence = ["entry_functions", "setters", "exposures"].contains(&field);
        let (left, right) = if sequence {
            (
                sorted_strings(&before[field]),
                sorted_strings(&after[field]),
            )
        } else {
            (before[field].clone(), after[field].clone())
        };
        changes.push(
            name,
            "builder_surface",
            field,
            Impacts {
                rust: if sequence && !lost_strings(&left, &right) {
                    Impact::Review
                } else {
                    Impact::Breaking
                },
                python: Impact::Review,
            },
            &left,
            &right,
        )?;
    }
    Ok(())
}
fn wrapper(
    before: &Value,
    after: &Value,
    changes: &mut Changes<'_>,
) -> Result<(), ComparisonError> {
    let name = path(before, "python_path");
    changes.push(
        name,
        "rename",
        "Rust wrapper path",
        Impacts {
            rust: Impact::Breaking,
            python: Impact::None,
        },
        &before["rust_path"],
        &after["rust_path"],
    )?;
    for field in [
        "direct_bases",
        "ancestors",
        "hierarchy_complete",
        "actual_supertraits",
    ] {
        let (left, right) = if field == "actual_supertraits" {
            (
                sorted_strings(&before[field]),
                sorted_strings(&after[field]),
            )
        } else {
            (before[field].clone(), after[field].clone())
        };
        changes.push(
            name,
            "wrapper_inheritance",
            field,
            Impacts {
                rust: if field == "actual_supertraits" && lost_strings(&left, &right) {
                    Impact::Breaking
                } else {
                    Impact::Review
                },
                python: Impact::Review,
            },
            &left,
            &right,
        )?;
    }
    Ok(())
}
fn enum_surface(
    before: &Value,
    after: &Value,
    changes: &mut Changes<'_>,
) -> Result<(), ComparisonError> {
    let name = path(before, "python_path");
    for field in [
        "rust_path",
        "kind",
        "string_backed",
        "variants",
        "aliases",
        "value_semantics",
        "repr",
        "ordered",
        "source",
    ] {
        let impact = if field == "rust_path"
            || field == "repr"
            || (field == "variants" && before["value_semantics"] == "named_enum")
        {
            Impact::Breaking
        } else {
            Impact::Review
        };
        changes.push(
            name,
            if field == "rust_path" {
                "rename"
            } else {
                "enum_semantics"
            },
            field,
            Impacts {
                rust: impact,
                python: Impact::Review,
            },
            &before[field],
            &after[field],
        )?;
    }
    Ok(())
}
fn property(
    before: &Value,
    after: &Value,
    changes: &mut Changes<'_>,
) -> Result<(), ComparisonError> {
    let name = path(before, "python_path");
    for field in ["getters", "setters", "mutable", "exposures"] {
        let (left, right, impact) = if field == "mutable" {
            (
                before[field].clone(),
                after[field].clone(),
                if after[field] == false {
                    Impact::Breaking
                } else {
                    Impact::Compatible
                },
            )
        } else {
            (
                sorted_strings(&before[field]),
                sorted_strings(&after[field]),
                if lost_strings(&before[field], &after[field]) {
                    Impact::Breaking
                } else {
                    Impact::Compatible
                },
            )
        };
        changes.push(
            name,
            "property_access",
            field,
            Impacts {
                rust: impact,
                python: if field == "mutable" {
                    impact
                } else {
                    Impact::None
                },
            },
            &left,
            &right,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(tokens: proc_macro2::TokenStream) -> Value {
        Value::String(tokens.to_string())
    }

    #[test]
    fn elision_equivalent_signatures_compare_equal() {
        let named = signature(quote::quote! {
            fn value<'py>(&self, py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<i64>
        });
        let elided = signature(quote::quote! {
            fn value(&self, py: ::pyo3::marker::Python<'_>) -> ::pyo3::PyResult<i64>
        });
        assert_eq!(elided_signature(&named), elided_signature(&elided));
        assert_eq!(elided_signature(&elided), elided);
    }

    #[test]
    fn borrowed_and_bounded_lifetimes_stay_named() {
        for tokens in [
            quote::quote! {
                fn bind<'py>(&self, py: Python<'py>) -> &Bound<'py, PyAny>
            },
            quote::quote! {
                fn call<'py>(py: Python<'py>, value: impl IntoPyObject<'py>) -> PyResult<()>
            },
            quote::quote! {
                fn get<'py, T>(py: Python<'py>) -> PyResult<T> where T: FromPyObjectOwned<'py>
            },
            quote::quote! { fn outlives<'a, 'b: 'a>(value: &'b str) -> &'a str },
        ] {
            let value = signature(tokens);
            assert_eq!(elided_signature(&value), value);
        }
        let not_a_signature = Value::String("pub fn keep(value: u64) -> i64".to_owned());
        assert_eq!(elided_signature(&not_a_signature), not_a_signature);
    }

    #[test]
    fn real_signature_changes_remain_distinct_after_elision() {
        let before = signature(quote::quote! {
            fn value<'py>(py: Python<'py>, amount: i32) -> PyResult<i64>
        });
        let after = signature(quote::quote! {
            fn value(py: Python<'_>, amount: i64) -> PyResult<i64>
        });
        assert_ne!(elided_signature(&before), elided_signature(&after));
    }

    #[test]
    fn one_interface_field_edit_emits_one_change() {
        let mut before = serde_json::json!({
            "interfaces": [{
                "path": "crate::Thing",
                "kind": "struct",
                "visibility": "pub",
                "docs": [],
                "exposure": [],
                "fields": [],
                "variants": [],
                "derives": [],
                "supertraits": []
            }],
            "precision": {"fallbacks": []}
        });
        let mut after = before.clone();
        before["interfaces"][0]["visibility"] = "pub(crate)".into();
        after["interfaces"][0]["visibility"] = "pub".into();

        let changes = compare(&before, &after, &ComparisonOptions::default()).unwrap();

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].detail, "visibility");
    }
}
