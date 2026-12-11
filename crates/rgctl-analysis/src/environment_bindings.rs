//! Reconcile environment cells with the selected native adapter's source facts.
//! All source/visibility indexes are per file; reference queries reuse declarations.
use super::*;

pub(super) struct NativeBinding<'source> {
    name: &'source str,
    pub(super) at: OperandSpan,
    pub(super) scope: OperandSpan,
    pub(super) visibility: OperandSpan,
    pub(super) owner: Uuid,
    function_declaration: bool,
}

pub(super) struct NativeBindings<'index, 'source> {
    visibility: Option<&'index rgctl_plugin_api::BindingVisibility<'source>>,
    bindings: Vec<NativeBinding<'source>>,
    by_name: HashMap<&'source str, Vec<usize>>,
}

fn byte_span((start, end): (usize, usize)) -> Result<OperandSpan> {
    Ok(OperandSpan {
        start: u32::try_from(start)
            .map_err(|_| Error::SerdeError("native binding exceeds u32".into()))?,
        end: u32::try_from(end)
            .map_err(|_| Error::SerdeError("native binding exceeds u32".into()))?,
    })
}

impl<'index, 'source> NativeBindings<'index, 'source> {
    pub(super) fn build(
        scopes: &'index EnvironmentScopes<'source>,
        procedures: &HashMap<OperandSpan, Uuid>,
        module: Uuid,
        root: OperandSpan,
        directives: &HashMap<(Uuid, String), bool>,
    ) -> Result<Self> {
        let by_start: HashMap<_, _> = procedures
            .iter()
            .map(|(span, id)| (span.start as usize, *id))
            .collect();
        let redirected: HashSet<_> = directives
            .keys()
            .map(|(owner, name)| (*owner, name.as_str()))
            .collect();
        let mut bindings = Vec::with_capacity(scopes.native_bindings.len());
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for binding in &scopes.native_bindings {
            // Implicit receivers already have prepared formal-entry identities.
            let Some(identifier) = binding.identifier else {
                continue;
            };
            let at = byte_span(identifier)?;
            let mut owner = match binding.function {
                Some(start) => {
                    // Bodies not prepared by this query cannot supply a lexical
                    // environment identity; do not accidentally assign them to module.
                    let Some(&owner) = by_start.get(&start) else {
                        continue;
                    };
                    owner
                }
                None => scopes.owner_at(at.start),
            };
            if binding.function == Some(binding.declaration.0) && binding.function_declaration {
                if let Some(enclosing) =
                    scopes.named_definition_owner(byte_span(binding.declaration)?)
                {
                    owner = enclosing;
                }
            }
            if redirected.contains(&(owner, binding.name)) {
                continue;
            }
            let visibility = byte_span(binding.visibility)?;
            if !contains(root, visibility) {
                continue;
            }
            let scope = if owner == module && visibility.end == root.end {
                root
            } else {
                visibility
            };
            by_name
                .entry(binding.name)
                .or_default()
                .push(bindings.len());
            bindings.push(NativeBinding {
                name: binding.name,
                at,
                scope,
                visibility,
                owner,
                function_declaration: binding.function_declaration,
            });
        }
        for indices in by_name.values_mut() {
            indices.sort_unstable_by_key(|&i| (bindings[i].at.start, bindings[i].at.end));
        }
        Ok(Self {
            visibility: scopes.native_visibility.as_ref(),
            bindings,
            by_name,
        })
    }

    fn matching(
        &self,
        name: &str,
        at: OperandSpan,
    ) -> impl Iterator<Item = (usize, &NativeBinding<'source>)> {
        let indices = self.by_name.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let start = indices.partition_point(|&i| self.bindings[i].at.start < at.start);
        let end = indices.partition_point(|&i| self.bindings[i].at.start <= at.end);
        indices[start..end]
            .iter()
            .copied()
            .map(|i| (i, &self.bindings[i]))
            .filter(move |(_, binding)| contains(at, binding.at))
    }

    pub(super) fn winning(&self, name: &str, at: OperandSpan) -> Option<&NativeBinding<'source>> {
        let binding = self.visibility?.binding_at(name, at.start as usize)?;
        let identifier = byte_span(binding.identifier?).ok()?;
        let visibility = byte_span(binding.visibility).ok()?;
        if !contains(visibility, at) {
            return None;
        }
        self.matching(name, identifier)
            .map(|(_, binding)| binding)
            .find(|binding| binding.visibility == visibility)
    }

    pub(super) fn reconcile(
        &self,
        declarations: &mut Vec<Declaration>,
        writes: &mut [Write],
        limits: EnvironmentLimits,
    ) -> bool {
        let mut checks = 0usize;
        let mut handled = HashSet::new();
        let mut reconciled = Vec::with_capacity(declarations.len());
        for declaration in declarations.drain(..) {
            let mut matched = false;
            for (i, native) in self.matching(&declaration.name, declaration.at) {
                checks += 1;
                if checks >= limits.max_checks || reconciled.len() >= limits.max_declarations {
                    return false;
                }
                matched = true;
                handled.insert(i);
                let mut declaration = declaration.clone();
                if !declaration.field {
                    declaration.at = native.at;
                    declaration.scope = native.scope;
                    declaration.visibility = Some(native.visibility);
                    declaration.owner = native.owner;
                    declaration.function_declaration = native.function_declaration;
                }
                reconciled.push(declaration);
            }
            if !matched {
                // A native-visible binding means an ordinary store is an update
                // of that cell, rather than a new name introduced by assignment.
                if !declaration.field && self.winning(&declaration.name, declaration.at).is_some() {
                    continue;
                }
                reconciled.push(declaration);
            }
        }
        for (i, native) in self.bindings.iter().enumerate() {
            if handled.contains(&i) {
                continue;
            }
            if reconciled.len() >= limits.max_declarations {
                return false;
            }
            // Catch/destructuring/loop binders can have no explicit producer.
            // Keeping their declarations prevents joining reads to an outer cell.
            reconciled.push(Declaration {
                name: native.name.to_owned(),
                scope: native.scope,
                visibility: Some(native.visibility),
                owner: native.owner,
                at: native.at,
                field: false,
                class: None,
                function_declaration: native.function_declaration,
            });
        }
        for write in writes {
            if write.field {
                continue;
            }
            if let Some((_, native)) = self.matching(&write.name, write.at).next() {
                write.scope = native.scope;
            } else if write.declare && self.winning(&write.name, write.at).is_some() {
                write.declare = false;
            }
        }
        *declarations = reconciled;
        checks < limits.max_checks
    }
}
