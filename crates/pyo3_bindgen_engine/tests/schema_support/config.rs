//! Exhaustive configuration shared by wire fixtures.
pub fn config() -> crate::Config {
    crate::Config {
        traverse_submodules: true,
        generate_preludes: true,
        generate_imports: true,
        generate_classes: true,
        generate_enums: true,
        enum_raw_fallback_paths: vec!["parity".into()],
        enum_ir_class_fallback: true,
        enum_ir_string_backed: true,
        generate_type_vars: true,
        generate_functions: true,
        generate_properties: true,
        generate_docs: true,
        generate_provenance: true,
        blocklist_names: vec!["parity".into()],
        include_private: true,
        deduplicate_inherited_members: true,
        generate_inherent_forwarders: true,
        lenient_external_ir: true,
        generate_dependencies: true,
        strict_completeness: true,
        suppress_python_stdout: true,
        suppress_python_stderr: true,
    }
}
