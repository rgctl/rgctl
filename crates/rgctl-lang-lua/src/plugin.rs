use rgctl_plugin_api::*;
use std::path::Path;

pub struct Plugin;

impl Plugin {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }
}

impl LanguagePlugin for Plugin {
    fn semantics(&self) -> Option<&'static rgctl_plugin_api::LanguageSemantics> {
        Some(&crate::semantics::SEMANTICS)
    }
    fn language_id(&self) -> &str {
        "lua"
    }

    fn file_extensions(&self) -> Vec<&str> {
        vec!["lua"]
    }

    fn grammar(&self) -> Option<tree_sitter::Language> {
        Some(tree_sitter_lua::LANGUAGE.into())
    }

    fn extract_all(&self, file_path: &Path, source: &[u8]) -> Result<ExtractAllResult> {
        crate::single_pass::extract_all_single_pass(self, file_path, source)
    }

    fn extract_symbols(&self, file_path: &Path, source: &[u8]) -> Result<Vec<Symbol>> {
        self.extract_all(file_path, source)
            .map(|result| result.symbols)
    }

    fn extract_relations(
        &self,
        file_path: &Path,
        source: &[u8],
        _: &[Symbol],
    ) -> Result<Vec<Relation>> {
        self.extract_all(file_path, source)
            .map(|result| result.relations)
    }

    fn calculate_complexity(&self, symbol: &Symbol, _: &[u8]) -> Result<Option<ComplexityMetrics>> {
        Ok(complexity_from_metadata(symbol))
    }

    fn declared_ast_handlers(&self) -> Option<&AstHandlerTable> {
        Some(crate::single_pass::ast_handlers())
    }
}
