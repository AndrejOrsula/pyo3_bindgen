//! Report entry collection and input fingerprints for a parsed module tree.

use super::{GenerationStats, Module};
use crate::report::{DomainDiagnostic, GeneratedCounts, ModuleReport};
use crate::{Config, Result};
use serde::Serialize;

const IMPORTED_MODULE_FINGERPRINT_KIND: &str = "pyo3_bindgen.imported_module";

#[derive(Serialize)]
struct ImportedModuleFingerprint<'a> {
    kind: &'static str,
    module: &'a Module,
}

impl Module {
    pub(crate) fn collect_report_entries(
        &self,
        cfg: &Config,
        stats: &GenerationStats,
        parent_emitted: bool,
        modules: &mut Vec<ModuleReport>,
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) -> Result<()> {
        let emitted = parent_emitted && stats.emitted_modules.contains(&self.name);
        modules.push(ModuleReport {
            name: self.name.to_py(),
            input_kind: if self.ir_input_hash.is_some() {
                "external_ir".to_owned()
            } else if self.source_code.is_some() {
                "embedded_source".to_owned()
            } else {
                "imported_module".to_owned()
            },
            input_hash: match stats.input_hashes.get(&self.name) {
                Some(cached) => cached.clone(),
                None => self.input_hash()?,
            },
            source_hash: self
                .source_code
                .as_ref()
                .map(|source_code| crate::report::stable_hash(source_code.as_bytes())),
            enums: if emitted {
                self.enums
                    .iter()
                    .filter(|py_enum| stats.emitted_enums.contains(&py_enum.name))
                    .map(crate::syntax::PyEnum::report)
                    .collect()
            } else {
                Vec::new()
            },
            counts: if emitted {
                stats.counts.get(&self.name).cloned().unwrap_or_default()
            } else {
                GeneratedCounts::default()
            },
        });
        diagnostics.extend(self.diagnostics.iter().cloned());
        if cfg.traverse_submodules {
            for submodule in &self.submodules {
                submodule.collect_report_entries(cfg, stats, emitted, modules, diagnostics)?;
            }
        }
        Ok(())
    }

    pub(crate) fn input_hash(&self) -> Result<String> {
        if let Some(ir_input_hash) = &self.ir_input_hash {
            Ok(ir_input_hash.clone())
        } else if let Some(source_code) = &self.source_code {
            Ok(crate::report::stable_hash(source_code.as_bytes()))
        } else {
            self.imported_module_fingerprint()
        }
    }

    pub(super) fn imported_module_fingerprint(&self) -> Result<String> {
        let fingerprint = ImportedModuleFingerprint {
            kind: IMPORTED_MODULE_FINGERPRINT_KIND,
            module: self,
        };
        let bytes = serde_json::to_vec(&fingerprint).map_err(|error| {
            crate::PyBindgenError::CodegenError(format!(
                "failed to serialize imported-module fingerprint for '{}': {error}",
                self.name
            ))
        })?;
        Ok(crate::report::stable_hash(bytes))
    }
}
