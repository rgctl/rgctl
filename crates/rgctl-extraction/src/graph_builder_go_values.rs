//! Shared candidate sets for Go function values with unavailable provenance.
//! The sets are file-independent so a delta can add a candidate without
//! re-extracting every caller. Directly named calls do not point at a set.
use super::{EdgeType, GraphBuilder, Node, NodeType, Uuid};
use rgctl_plugin_api::{GoValueCall, Relation, Symbol};

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) enum Arity {
    Fixed(usize),
    Variadic,
    ReflectAdapter,
    Any,
}

impl GraphBuilder {
    pub(super) fn resolve_go_aliases(&mut self) {
        for (id, file, target) in std::mem::take(&mut self.go_aliases) {
            if let Some(base) = self.go_alias_target(file, &target) {
                self.override_resolver.add_base(
                    id,
                    base,
                    rgctl_plugin_api::HeritageKind::Embedding,
                );
                self.dispatch_ready = false;
            }
        }
    }

    pub(super) fn go_body_at_offset(
        &self,
        relation: &Relation,
        offset: u32,
        name: &str,
    ) -> Option<Uuid> {
        let file = self.lookup_file_id(&relation.location.file)?;
        let leaf = name.rsplit('.').next().unwrap_or(name);
        self.go_body_offsets
            .get(&(file, offset))?
            .iter()
            .find_map(|(name, id)| (name.as_ref() == leaf).then_some(*id))
    }

    /// Package-private selectors use the declaration's package, including when promoted.
    pub(super) fn go_package_ids(&self) -> rustc_hash::FxHashMap<u32, u32> {
        let mut ids = rustc_hash::FxHashMap::default();
        let mut files = rustc_hash::FxHashMap::default();
        for (&file, lang) in &self.import_file_languages {
            if lang.as_ref() != "go" {
                continue;
            }
            if let Some(dir) = self
                .file_str(file)
                .and_then(|path| std::path::Path::new(path).parent())
            {
                let package = *ids
                    .entry((dir, self.import_file_modules.get(&file)))
                    .or_insert(file);
                files.insert(file, package);
            }
        }
        files
    }

    fn go_set(&mut self, arity: Arity) -> Uuid {
        if let Some(id) = self.go_value_sets.get(&arity) {
            return *id;
        }
        let name = match arity {
            Arity::Any => "<go:callable:any>".to_owned(),
            Arity::ReflectAdapter => "<go:callable:reflect-adapter>".to_owned(),
            Arity::Variadic => "<go:callable:variadic>".to_owned(),
            Arity::Fixed(n) => format!("<go:callable:{n}>"),
        };
        let mut node = Node::new(NodeType::CallableSet, name.as_str())
            .with_qualified_name(name.as_str())
            .with_label("go_callable_candidates".into());
        node.id = rgctl_graph::stable_key::deterministic_node_id(
            Some("<go:callable>"),
            &name,
            NodeType::CallableSet,
            Some(&name),
        );
        let id = node.id;
        self.commit_node(node);
        self.go_value_sets.insert(arity, id);
        if matches!(arity, Arity::Fixed(_) | Arity::Variadic) {
            let adapters = self.go_set(Arity::ReflectAdapter);
            self.add_edge(id, adapters, EdgeType::Calls);
            let any = self.go_set(Arity::Any);
            self.add_edge(any, id, EdgeType::Calls);
        }
        id
    }

    pub(super) fn index_go_value(&mut self, symbol: &Symbol, id: Uuid) {
        // Package init declarations have no callable Go value.
        if symbol.name == "init" && symbol.dispatch_owner.is_none() {
            return;
        }
        let Some(sig) = symbol.callable_signature.as_deref() else {
            return;
        };
        let n = sig.parameters.len();
        if sig.parameters.last().is_some_and(|p| p.variadic) {
            let set = self.go_set(Arity::Variadic);
            self.add_edge(set, id, EdgeType::Calls);
        } else {
            let set = self.go_set(Arity::Fixed(n));
            self.add_edge(set, id, EdgeType::Calls);
            // A method expression takes the receiver as an explicit first argument.
            if symbol.dispatch_owner.is_some() {
                let expression = self.go_set(Arity::Fixed(n + 1));
                self.add_edge(expression, id, EdgeType::Calls);
            }
        }
    }

    fn go_factory_target(&self, factory: &str, relation: &Relation) -> Option<Uuid> {
        let free_function = |qualified: &str| {
            let mut ids = self
                .symbols_by_qualified
                .get(qualified)?
                .iter()
                .filter(|id| {
                    self.callable_signatures.contains_key(id)
                        && !self.member_method_ids.contains(id)
                        && self.call_language_compatible(id, relation)
                });
            let id = *ids.next()?;
            ids.next().is_none().then_some(id)
        };
        let producer = free_function(factory)?;
        let returned = self
            .callable_signatures
            .get(&producer)?
            .go_returned_function
            .as_deref()?;
        let (package, _) = factory.rsplit_once('.')?;
        free_function(&format!("{package}.{returned}"))
    }

    /// MakeFunc adapts any declared function type to a unary implementation.
    /// Its source site owns the registration so an edit can retract that path.
    pub(super) fn register_go_reflect_adapter(&mut self, file: &str) {
        let index = self.intern_file(file);
        if !self.go_adapter_files.insert(index) {
            return;
        }
        let name = "<go:reflect:MakeFunc>";
        let mut site = Node::new(NodeType::CallableSet, name)
            .with_qualified_name(name)
            .with_file_path(file);
        site.id = rgctl_graph::stable_key::deterministic_node_id(
            Some(file),
            name,
            NodeType::CallableSet,
            Some(name),
        );
        let owner = site.id;
        self.commit_node(site);
        let adapters = self.go_set(Arity::ReflectAdapter);
        let implementations = self.go_set(Arity::Fixed(1));
        self.add_edge(adapters, owner, EdgeType::Calls);
        self.add_edge(owner, implementations, EdgeType::Calls);
    }

    pub(super) fn add_go_value_call(
        &mut self,
        caller: Uuid,
        relation: &Relation,
        call: &GoValueCall,
    ) {
        if call.iterator {
            // Go iterators can yield zero, one or two values regardless of how
            // many iteration variables the loop declares. The enclosing body
            // owns the source calls made by that implicit continuation.
            for count in 0..=2 {
                let yield_targets = self.go_set(Arity::Fixed(count));
                self.add_edge(yield_targets, caller, EdgeType::Calls);
            }
        }
        if let Some(offset) = call.literal_start {
            if let Some(id) = self.go_body_at_offset(relation, offset, &relation.to) {
                self.add_edge(caller, id, EdgeType::Calls);
                return;
            }
        }
        if let Some(factory) = call.factory.as_deref()
            && let Some(target) = self.go_factory_target(factory, relation)
        {
            self.add_edge(caller, target, EdgeType::Calls);
            return;
        }
        if let Some(count) = call.arity {
            let set = self.go_set(Arity::Fixed(count));
            self.add_edge(caller, set, EdgeType::Calls);
            let variadic = self.go_set(Arity::Variadic);
            self.add_edge(caller, variadic, EdgeType::Calls);
        } else {
            let set = self.go_set(Arity::Any);
            self.add_edge(caller, set, EdgeType::Calls);
        }
    }
}
