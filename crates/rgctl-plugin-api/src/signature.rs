//! Typed source signature evidence, independent of declaration identity.
use serde::{Deserialize, Serialize};

/// A declared generic variable and its stable declaration owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureTypeParameter {
    pub name: Box<str>,
    pub owner: Box<str>,
    pub bounds: Vec<Box<str>>,
}
/// A written or inferred type; empty generic references denote a nominal type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeEvidence {
    pub spelling: Box<str>,
    pub type_parameters: Vec<SignatureTypeParameter>,
}
impl TypeEvidence {
    pub fn named(name: impl Into<Box<str>>) -> Self {
        Self {
            spelling: name.into(),
            type_parameters: Vec::new(),
        }
    }
    pub fn parameter(name: impl Into<Box<str>>, owner: impl Into<Box<str>>) -> Self {
        let name = name.into();
        Self {
            spelling: name.clone(),
            type_parameters: vec![SignatureTypeParameter {
                name,
                owner: owner.into(),
                bounds: Vec::new(),
            }],
        }
    }
    pub fn in_scope(name: impl Into<Box<str>>, parameters: &[SignatureTypeParameter]) -> Self {
        let spelling = name.into();
        let type_parameters = parameters
            .iter()
            .filter(|p| {
                spelling
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '.' && c != ':')
                    .any(|part| part == p.name.as_ref())
            })
            .cloned()
            .collect();
        Self {
            spelling,
            type_parameters,
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureParameter {
    pub name: Option<Box<str>>,
    pub label: Option<Box<str>>,
    pub ty: Option<TypeEvidence>,
    pub optional: bool,
    pub variadic: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallableSignature {
    pub type_parameters: Vec<SignatureTypeParameter>,
    pub owner_type_parameters: Vec<SignatureTypeParameter>,
    pub parameters: Vec<SignatureParameter>,
    pub return_type: Option<TypeEvidence>,
    /// Unshadowed package function named by the sole return of a Go factory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_returned_function: Option<Box<str>>,
    /// Source build constraint shared by Go method declarations compiled together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_build_constraint: Option<Box<str>>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureArgument {
    pub name: Option<Box<str>>,
    pub ty: Option<TypeEvidence>,
    pub spread: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSignature {
    /// Source order, including a pipeline's implicit leading argument.
    pub arguments: Vec<SignatureArgument>,
    /// None means no explicit type argument list was written.
    pub type_arguments: Option<Vec<TypeEvidence>>,
    pub result_type: Option<TypeEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_value_call: Option<Box<GoValueCall>>,
    /// Source declaration offset for same-named init bodies, literals and variable initializers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_source_start: Option<u32>,
}
/// Invocation of an opaque Go callable. A single multi-result argument or a
/// spread can supply a different number of values than the number of AST arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoValueCall {
    pub arity: Option<usize>,
    /// Package-qualified producer of an immediately invoked function result.
    pub factory: Option<Box<str>>,
    /// An immediately invoked literal identifies its exact body in the same file.
    pub literal_start: Option<u32>,
    /// A function range supplies the loop body as its implicit yield callback.
    pub iterator: bool,
}
/// Language-selected rules; no name lookup or receiver inference occurs here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureDialect {
    Java,
    CSharp,
    Kotlin,
    Go,
    Groovy,
    Swift,
    Elixir,
    Sql,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SignatureRank {
    pub phase: u8,
    pub conversions: u16,
    pub generic: u16,
    pub variadic: u16,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureMatch {
    Inapplicable,
    Applicable(SignatureRank),
    Possible(SignatureRank),
}
pub type SignatureMatcher = fn(&CallableSignature, &CallSignature) -> SignatureMatch;

fn canonical(dialect: SignatureDialect, name: &str) -> String {
    // Quoted SQL type names preserve case and internal spaces.
    if dialect == SignatureDialect::Sql && name.contains('"') {
        return name.trim().to_owned();
    }
    let compact: String = name.chars().filter(|c| !c.is_whitespace()).collect();
    if dialect == SignatureDialect::Sql {
        return match compact.to_ascii_lowercase().as_str() {
            "int" | "int4" | "integer" => "integer".into(),
            "varchar" | "charactervarying" => "varchar".into(),
            "text" => "text".into(),
            other => other.to_owned(),
        };
    }
    compact
}
fn primitive(name: &str) -> bool {
    matches!(
        name,
        "int" | "long" | "short" | "byte" | "float" | "double" | "boolean" | "char"
    )
}
fn boxed(name: &str) -> Option<&'static str> {
    Some(match name {
        "int" => "java.lang.Integer",
        "long" => "java.lang.Long",
        "short" => "java.lang.Short",
        "byte" => "java.lang.Byte",
        "float" => "java.lang.Float",
        "double" => "java.lang.Double",
        "boolean" => "java.lang.Boolean",
        "char" => "java.lang.Character",
        _ => return None,
    })
}
fn type_cost(
    dialect: SignatureDialect,
    formal: &TypeEvidence,
    actual: &TypeEvidence,
    substitutions: &mut std::collections::HashMap<(Box<str>, Box<str>), TypeEvidence>,
) -> Option<(u8, u16, bool)> {
    let expected = canonical(dialect, &formal.spelling);
    let found = canonical(dialect, &actual.spelling);
    if let Some(parameter) = formal
        .type_parameters
        .iter()
        .find(|p| p.name.as_ref() == expected)
    {
        let key = (parameter.owner.clone(), parameter.name.clone());
        if let Some(previous) = substitutions.get(&key) {
            if previous == actual {
                return Some((0, 0, false));
            }
            // A common supertype cannot be proven from unrelated source spellings.
            return Some((0, 0, true));
        }
        substitutions.insert(key, actual.clone());
        let uncertain = !parameter.bounds.is_empty();
        return Some((
            if dialect == SignatureDialect::Java && primitive(&found) {
                1
            } else {
                0
            },
            0,
            uncertain,
        ));
    }
    if expected == found && formal.type_parameters == actual.type_parameters {
        return Some((0, 0, false));
    }
    if !formal.type_parameters.is_empty() {
        // Match compound written generic types structurally, preserving nominal tokens.
        let tokens = |s: &str| -> Vec<String> {
            let mut result = Vec::new();
            let mut word = String::new();
            for ch in s.chars() {
                if ch.is_alphanumeric() || ch == '_' || ch == '.' {
                    word.push(ch);
                } else {
                    if !word.is_empty() {
                        result.push(std::mem::take(&mut word));
                    }
                    result.push(ch.to_string());
                }
            }
            if !word.is_empty() {
                result.push(word);
            }
            result
        };
        let left = tokens(&expected);
        let right = tokens(&found);
        if left.len() != right.len() {
            return None;
        }
        let mut uncertain = false;
        for (left, right) in left.iter().zip(&right) {
            if let Some(p) = formal
                .type_parameters
                .iter()
                .find(|p| p.name.as_ref() == left)
            {
                let part = TypeEvidence {
                    spelling: left.clone().into(),
                    type_parameters: vec![p.clone()],
                };
                let (phase, _, unknown) = type_cost(
                    dialect,
                    &part,
                    &TypeEvidence::in_scope(right.clone(), &actual.type_parameters),
                    substitutions,
                )?;
                // Java arrays and generic containers do not box element types.
                if dialect == SignatureDialect::Java && phase > 0 {
                    return None;
                }
                uncertain |= unknown;
            } else if left != right {
                return None;
            }
        }
        return Some((0, 0, uncertain));
    }
    // Caller type variables never equal an unrelated concrete nominal name.
    if !actual.type_parameters.is_empty() {
        return None;
    }
    // C# keyword types establish this reference conversion without guessing
    // the identity or inheritance of a user-defined nominal type.
    if dialect == SignatureDialect::CSharp && expected == "object" && found == "string" {
        return Some((0, 1, false));
    }
    if dialect == SignatureDialect::Java {
        if expected == "java.lang.Object" && !primitive(&found) {
            return Some((0, 1, false));
        }
        if boxed(&found) == Some(expected.as_str()) {
            return Some((1, 1, false));
        }
        if expected == "java.lang.Object" && primitive(&found) {
            return Some((1, 2, false));
        }
        if boxed(&expected) == Some(found.as_str()) {
            return Some((1, 1, false));
        }
    }
    None
}
fn specialize_written_type(
    formal: &TypeEvidence,
    declaration: &CallableSignature,
    call: &CallSignature,
) -> TypeEvidence {
    let Some(explicit) = &call.type_arguments else {
        return formal.clone();
    };
    let mut formal = formal.clone();
    let mut spelling = String::new();
    let mut token = String::new();
    let flush = |token: &mut String, spelling: &mut String| {
        if token.is_empty() {
            return;
        }
        if let Some((_, replacement)) =
            declaration
                .type_parameters
                .iter()
                .zip(explicit)
                .find(|(p, _)| {
                    p.name.as_ref() == token.as_str()
                        && formal
                            .type_parameters
                            .iter()
                            .any(|reference| reference == *p)
                })
        {
            spelling.push_str(&replacement.spelling);
        } else {
            spelling.push_str(token);
        }
        token.clear();
    };
    for ch in formal.spelling.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            token.push(ch);
        } else {
            flush(&mut token, &mut spelling);
            spelling.push(ch);
        }
    }
    flush(&mut token, &mut spelling);
    let mut references = formal
        .type_parameters
        .iter()
        .filter(|reference| {
            !declaration
                .type_parameters
                .iter()
                .take(explicit.len())
                .any(|p| p == *reference)
        })
        .cloned()
        .collect::<Vec<_>>();
    for (parameter, actual) in declaration.type_parameters.iter().zip(explicit) {
        if formal.type_parameters.contains(parameter) {
            references.extend(actual.type_parameters.iter().cloned());
        }
    }
    formal.spelling = spelling.into();
    formal.type_parameters = references;
    formal
}

/// Match a known lexical/receiver/import family using language-selected rules.
pub fn match_call(
    dialect: SignatureDialect,
    declaration: &CallableSignature,
    call: &CallSignature,
) -> SignatureMatch {
    let mut substitutions = std::collections::HashMap::new();
    if let Some(explicit) = &call.type_arguments {
        let count = declaration.type_parameters.len();
        if explicit.len() > count || (dialect != SignatureDialect::Go && explicit.len() != count) {
            return SignatureMatch::Inapplicable;
        }
        for (parameter, actual) in declaration.type_parameters.iter().zip(explicit) {
            substitutions.insert(
                (parameter.owner.clone(), parameter.name.clone()),
                actual.clone(),
            );
        }
    }
    let parameters = &declaration.parameters;
    let variadic = parameters.last().is_some_and(|p| p.variadic);
    let mut best = None;
    for expanded in [false, true] {
        if expanded && !variadic {
            continue;
        }
        let mut assigned = vec![false; parameters.len()];
        let mut next = 0;
        let mut rank = SignatureRank {
            phase: if expanded && dialect == SignatureDialect::Java {
                2
            } else {
                0
            },
            conversions: 0,
            generic: declaration.type_parameters.len() as u16,
            variadic: u16::from(expanded),
        };
        let mut possible = false;
        let mut valid = true;
        let mut inferred = substitutions.clone();
        for argument in &call.arguments {
            let index = if let Some(label) = &argument.name {
                parameters
                    .iter()
                    .position(|p| p.label.as_deref().or(p.name.as_deref()) == Some(label.as_ref()))
            } else {
                while next < assigned.len() && assigned[next] {
                    next += 1;
                }
                if next < parameters.len() {
                    let found = next;
                    next += 1;
                    Some(found)
                } else if expanded {
                    parameters.len().checked_sub(1)
                } else {
                    None
                }
            };
            let Some(index) = index else {
                valid = false;
                break;
            };
            if assigned[index] && !(expanded && index + 1 == parameters.len()) {
                valid = false;
                break;
            }
            assigned[index] = true;
            let parameter = &parameters[index];
            let mut formal = parameter.ty.clone();
            if expanded
                && index + 1 == parameters.len()
                && let Some(formal) = &mut formal
            {
                if let Some(element) = formal.spelling.strip_suffix("[]") {
                    formal.spelling = element.into();
                }
            }
            let formal = formal
                .as_ref()
                .map(|formal| specialize_written_type(formal, declaration, call));
            match (formal.as_ref(), argument.ty.as_ref()) {
                (Some(formal), Some(actual)) => {
                    match type_cost(dialect, formal, actual, &mut inferred) {
                        Some((phase, cost, unknown)) => {
                            rank.phase = rank.phase.max(phase);
                            rank.conversions += cost;
                            possible |= unknown;
                        }
                        None => {
                            valid = false;
                            break;
                        }
                    }
                }
                _ => possible = true,
            }
        }
        if parameters
            .iter()
            .enumerate()
            .any(|(i, p)| !assigned[i] && !p.optional && !(expanded && p.variadic))
        {
            valid = false;
        }
        if !valid {
            continue;
        }
        if let (Some(formal), Some(actual)) = (&declaration.return_type, &call.result_type) {
            let formal = specialize_written_type(formal, declaration, call);
            match type_cost(dialect, &formal, actual, &mut inferred) {
                Some((phase, cost, unknown)) => {
                    rank.phase = rank.phase.max(phase);
                    rank.conversions += cost;
                    possible |= unknown;
                }
                None => continue,
            }
        }
        if best.is_none_or(|(previous, _)| rank < previous) {
            best = Some((rank, possible));
        }
    }
    match best {
        None => SignatureMatch::Inapplicable,
        Some((rank, true)) => SignatureMatch::Possible(rank),
        Some((rank, false)) => SignatureMatch::Applicable(rank),
    }
}
