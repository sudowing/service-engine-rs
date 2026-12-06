//! Port of graphql-js 16.15 `execute`: operation selection, variable
//! coercion, `collectFields` (`@skip` / `@include`, fragments), field
//! execution (root fields through [`RootResolver`], everything else by
//! property access or introspection), `completeValue` with the built-in
//! serializers, `locatedError` and `CollectedErrors` (an error below a
//! position that already nulled is dropped).

use std::collections::HashMap;

use async_trait::async_trait;
use indexmap::IndexMap;
use service_engine_core::value::JsValue;

use super::ast::*;
use super::error::{GqlError, PathKey};
use super::schema::{
    DirectiveDef, EnumValueDef, FieldDef, InputValueDef, Schema, TypeDef, TypeKind, TypeRef,
};
use super::values::{
    Variables, get_argument_values, get_variable_values, print_default, serialize,
};

/// What a root resolver sees of `info`.
pub struct ResolveInfo<'a> {
    pub parent_type: &'a str,
    pub field_name: &'a str,
    pub field_nodes: &'a [&'a Field],
    pub fragments: &'a HashMap<String, &'a FragmentDefinition>,
    pub variables: &'a Variables,
}

/// The resolvers of the root (Query / Mutation) fields.
#[async_trait]
pub trait RootResolver: Send + Sync {
    /// `None` when the field has no resolver (the default resolver then
    /// reads `rootValue`, which is undefined).
    async fn resolve(
        &self,
        args: IndexMap<String, JsValue>,
        info: &ResolveInfo<'_>,
    ) -> Option<Result<JsValue, GqlError>>;
}

/// `ExecutionResult`: `data` is `None` when it is undefined (request
/// errors before execution).
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionResult {
    pub data: Option<JsValue>,
    pub errors: Vec<GqlError>,
}

/// A source value: JS data, or a schema element under introspection.
#[derive(Debug, Clone)]
enum Src {
    Js(JsValue),
    Schema,
    Type(TypeRef),
    Field(FieldDef),
    InputValue(InputValueDef),
    EnumValue(EnumValueDef),
    Directive(DirectiveDef),
    List(Vec<Src>),
}

impl Src {
    fn is_nullish(&self) -> bool {
        matches!(self, Src::Js(JsValue::Null | JsValue::Undefined))
    }
}

fn js(v: impl Into<JsValue>) -> Src {
    Src::Js(v.into())
}

fn opt_str(v: &Option<String>) -> Src {
    match v {
        Some(s) => js(s.as_str()),
        None => Src::Js(JsValue::Undefined),
    }
}

struct Exec<'a> {
    schema: &'a Schema,
    fragments: HashMap<String, &'a FragmentDefinition>,
    variables: Variables,
    errors: Vec<GqlError>,
    /// `CollectedErrors._errorPositions` (`None` = the root position)
    error_positions: Vec<Option<Vec<PathKey>>>,
}

/// A failure travelling up to the nearest nullable position.
struct FieldFailure(GqlError);

impl<'a> Exec<'a> {
    fn add_error(&mut self, error: GqlError, path: Option<&[PathKey]>) {
        let nulled = self.error_positions.iter().any(|p| match (p, path) {
            (None, _) => true,
            (Some(p), Some(path)) => path.starts_with(p),
            (Some(_), None) => false,
        });
        if nulled {
            return;
        }
        self.error_positions.push(path.map(<[PathKey]>::to_vec));
        self.errors.push(error);
    }

    /// `locatedError(error, fieldNodes, path)`
    fn located(error: GqlError, nodes: &[&Field], path: &[PathKey]) -> GqlError {
        if error.path.is_some() {
            return error;
        }
        let positions = if error.positions.is_empty() {
            nodes.iter().map(|n| n.pos).collect()
        } else {
            error.positions.clone()
        };
        GqlError {
            positions,
            path: Some(path.to_vec()),
            ..error
        }
    }

    fn should_include(&self, directives: &[Directive]) -> Result<bool, GqlError> {
        for (name, skip_when) in [("skip", true), ("include", false)] {
            let Some(d) = directives.iter().find(|d| d.name.value == name) else {
                continue;
            };
            let def = self.schema.directive(name).expect("specified directive");
            let args =
                get_argument_values(self.schema, &def.args, &d.arguments, d.pos, &self.variables)?;
            if args.get("if") == Some(&JsValue::Bool(skip_when)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn fragment_condition_matches(&self, condition: Option<&NamedType>, runtime: &TypeDef) -> bool {
        let Some(condition) = condition else {
            return true;
        };
        let Some(conditional) = self.schema.get(&condition.name.value) else {
            return false;
        };
        if conditional.name == runtime.name {
            return true;
        }
        if conditional.is_abstract() {
            return self.schema.is_sub_type(conditional, runtime);
        }
        false
    }

    fn collect_fields_impl(
        &self,
        runtime: &TypeDef,
        set: &'a SelectionSet,
        fields: &mut IndexMap<String, Vec<&'a Field>>,
        visited: &mut Vec<String>,
    ) -> Result<(), GqlError> {
        for sel in &set.selections {
            match sel {
                Selection::Field(f) => {
                    if !self.should_include(&f.directives)? {
                        continue;
                    }
                    fields
                        .entry(f.response_key().to_owned())
                        .or_default()
                        .push(f);
                }
                Selection::InlineFragment(i) => {
                    if !self.should_include(&i.directives)?
                        || !self.fragment_condition_matches(i.type_condition.as_ref(), runtime)
                    {
                        continue;
                    }
                    self.collect_fields_impl(runtime, &i.selection_set, fields, visited)?;
                }
                Selection::FragmentSpread(s) => {
                    let name = &s.name.value;
                    if visited.contains(name) || !self.should_include(&s.directives)? {
                        continue;
                    }
                    visited.push(name.clone());
                    let Some(fragment) = self.fragments.get(name).copied() else {
                        continue;
                    };
                    if !self.fragment_condition_matches(Some(&fragment.type_condition), runtime) {
                        continue;
                    }
                    self.collect_fields_impl(runtime, &fragment.selection_set, fields, visited)?;
                }
            }
        }
        Ok(())
    }

    fn collect_subfields(
        &self,
        runtime: &TypeDef,
        nodes: &[&'a Field],
    ) -> Result<IndexMap<String, Vec<&'a Field>>, GqlError> {
        let mut fields = IndexMap::new();
        let mut visited = Vec::new();
        for node in nodes {
            if let Some(set) = &node.selection_set {
                self.collect_fields_impl(runtime, set, &mut fields, &mut visited)?;
            }
        }
        Ok(fields)
    }

    /// `handleFieldError`
    fn handle_field_error(
        &mut self,
        error: GqlError,
        ty: &TypeRef,
        path: &[PathKey],
    ) -> Result<JsValue, FieldFailure> {
        if ty.is_non_null() {
            return Err(FieldFailure(error));
        }
        self.add_error(error, Some(path));
        Ok(JsValue::Null)
    }

    /// `executeFields` for non-root objects (synchronous resolution).
    fn execute_fields(
        &mut self,
        parent: &TypeDef,
        source: &Src,
        path: &[PathKey],
        fields: IndexMap<String, Vec<&'a Field>>,
    ) -> Result<JsValue, FieldFailure> {
        let mut out: IndexMap<String, JsValue> = IndexMap::new();
        for (response_name, nodes) in fields {
            let mut field_path = path.to_vec();
            field_path.push(PathKey::Key(response_name.clone()));
            let Some(def) = self
                .schema
                .field_def(&parent.name, &nodes[0].name.value)
                .cloned()
            else {
                continue;
            };
            let resolved = match self.resolve_field(parent, source, &def, &nodes) {
                Ok(v) => v,
                Err(e) => {
                    let e = Self::located(e, &nodes, &field_path);
                    out.insert(
                        response_name,
                        self.handle_field_error(e, &def.ty, &field_path)?,
                    );
                    continue;
                }
            };
            let value = match self.complete_value(
                &def.ty,
                &nodes,
                parent,
                &def.name,
                &field_path,
                resolved,
            ) {
                Ok(v) => v,
                Err(FieldFailure(e)) => {
                    let e = Self::located(e, &nodes, &field_path);
                    self.handle_field_error(e, &def.ty, &field_path)?
                }
            };
            out.insert(response_name, value);
        }
        Ok(JsValue::Object(out))
    }

    /// Resolution of a non-root field: introspection, `__typename`, or the
    /// default resolver (`source[fieldName]`).
    fn resolve_field(
        &self,
        parent: &TypeDef,
        source: &Src,
        def: &FieldDef,
        nodes: &[&Field],
    ) -> Result<Src, GqlError> {
        let name = def.name.as_str();
        if name == "__typename" {
            return Ok(js(parent.name.as_str()));
        }
        let args = || {
            get_argument_values(
                self.schema,
                &def.args,
                &nodes[0].arguments,
                nodes[0].pos,
                &self.variables,
            )
        };
        let include_deprecated = |args: &IndexMap<String, JsValue>| {
            args.get("includeDeprecated") == Some(&JsValue::Bool(true))
        };
        let schema = self.schema;
        Ok(match source {
            Src::Js(value) => match value {
                JsValue::Object(map) => {
                    Src::Js(map.get(name).cloned().unwrap_or(JsValue::Undefined))
                }
                _ => Src::Js(JsValue::Undefined),
            },
            Src::Schema => match name {
                "description" => Src::Js(JsValue::Undefined),
                "types" => Src::List(
                    schema
                        .types
                        .keys()
                        .map(|n| Src::Type(TypeRef::Named(n.clone())))
                        .collect(),
                ),
                "queryType" => Src::Type(TypeRef::Named(schema.query.clone())),
                "mutationType" => schema
                    .mutation
                    .clone()
                    .map_or(Src::Js(JsValue::Null), |m| Src::Type(TypeRef::Named(m))),
                "subscriptionType" => schema
                    .subscription
                    .clone()
                    .map_or(Src::Js(JsValue::Null), |m| Src::Type(TypeRef::Named(m))),
                "directives" => {
                    args()?;
                    Src::List(
                        schema
                            .directives
                            .iter()
                            .cloned()
                            .map(Src::Directive)
                            .collect(),
                    )
                }
                _ => Src::Js(JsValue::Undefined),
            },
            Src::Type(ty) => {
                let named = match ty {
                    TypeRef::Named(n) => schema.get(n),
                    _ => None,
                };
                match name {
                    "kind" => js(match ty {
                        TypeRef::List(_) => "LIST",
                        TypeRef::NonNull(_) => "NON_NULL",
                        TypeRef::Named(_) => {
                            named.map_or("SCALAR", |t| t.kind.introspection_name())
                        }
                    }),
                    "name" => named.map_or(Src::Js(JsValue::Undefined), |t| js(t.name.as_str())),
                    "description" => {
                        named.map_or(Src::Js(JsValue::Undefined), |t| opt_str(&t.description))
                    }
                    "specifiedByURL" => named.map_or(Src::Js(JsValue::Undefined), |t| {
                        opt_str(&t.specified_by_url)
                    }),
                    "fields" => match named {
                        Some(t) if matches!(t.kind, TypeKind::Object | TypeKind::Interface) => {
                            let all = include_deprecated(&args()?);
                            Src::List(
                                t.fields
                                    .values()
                                    .filter(|f| all || f.deprecation_reason.is_none())
                                    .cloned()
                                    .map(Src::Field)
                                    .collect(),
                            )
                        }
                        _ => Src::Js(JsValue::Undefined),
                    },
                    "interfaces" => match named {
                        Some(t) if matches!(t.kind, TypeKind::Object | TypeKind::Interface) => {
                            Src::List(
                                t.interfaces
                                    .iter()
                                    .map(|i| Src::Type(TypeRef::Named(i.clone())))
                                    .collect(),
                            )
                        }
                        _ => Src::Js(JsValue::Undefined),
                    },
                    "possibleTypes" => match named {
                        Some(t) if t.is_abstract() => Src::List(
                            schema
                                .possible_types(t)
                                .iter()
                                .map(|p| Src::Type(TypeRef::Named(p.name.clone())))
                                .collect(),
                        ),
                        _ => Src::Js(JsValue::Undefined),
                    },
                    "enumValues" => match named {
                        Some(t) if t.kind == TypeKind::Enum => {
                            let all = include_deprecated(&args()?);
                            Src::List(
                                t.enum_values
                                    .iter()
                                    .filter(|v| all || v.deprecation_reason.is_none())
                                    .cloned()
                                    .map(Src::EnumValue)
                                    .collect(),
                            )
                        }
                        _ => Src::Js(JsValue::Undefined),
                    },
                    "inputFields" => match named {
                        Some(t) if t.kind == TypeKind::InputObject => {
                            let all = include_deprecated(&args()?);
                            Src::List(
                                t.input_fields
                                    .values()
                                    .filter(|v| all || v.deprecation_reason.is_none())
                                    .cloned()
                                    .map(Src::InputValue)
                                    .collect(),
                            )
                        }
                        _ => Src::Js(JsValue::Undefined),
                    },
                    "ofType" => match ty {
                        TypeRef::List(inner) | TypeRef::NonNull(inner) => {
                            Src::Type((**inner).clone())
                        }
                        _ => Src::Js(JsValue::Undefined),
                    },
                    "isOneOf" => match named {
                        Some(t) if t.kind == TypeKind::InputObject => js(t.is_one_of),
                        _ => Src::Js(JsValue::Undefined),
                    },
                    _ => Src::Js(JsValue::Undefined),
                }
            }
            Src::Field(f) => match name {
                "name" => js(f.name.as_str()),
                "description" => opt_str(&f.description),
                "args" => {
                    let all = include_deprecated(&args()?);
                    Src::List(
                        f.args
                            .iter()
                            .filter(|a| all || a.deprecation_reason.is_none())
                            .cloned()
                            .map(Src::InputValue)
                            .collect(),
                    )
                }
                "type" => Src::Type(f.ty.clone()),
                "isDeprecated" => js(f.deprecation_reason.is_some()),
                "deprecationReason" => opt_str(&f.deprecation_reason),
                _ => Src::Js(JsValue::Undefined),
            },
            Src::InputValue(v) => match name {
                "name" => js(v.name.as_str()),
                "description" => opt_str(&v.description),
                "type" => Src::Type(v.ty.clone()),
                "defaultValue" => match v
                    .default_value
                    .as_ref()
                    .and_then(|d| print_default(schema, d, &v.ty))
                {
                    Some(s) => js(s),
                    None => Src::Js(JsValue::Null),
                },
                "isDeprecated" => js(v.deprecation_reason.is_some()),
                "deprecationReason" => opt_str(&v.deprecation_reason),
                _ => Src::Js(JsValue::Undefined),
            },
            Src::EnumValue(v) => match name {
                "name" => js(v.name.as_str()),
                "description" => opt_str(&v.description),
                "isDeprecated" => js(v.deprecation_reason.is_some()),
                "deprecationReason" => opt_str(&v.deprecation_reason),
                _ => Src::Js(JsValue::Undefined),
            },
            Src::Directive(d) => match name {
                "name" => js(d.name.as_str()),
                "description" => opt_str(&d.description),
                "isRepeatable" => js(d.is_repeatable),
                "locations" => Src::List(d.locations.iter().map(|l| js(l.as_str())).collect()),
                "args" => {
                    let all = include_deprecated(&args()?);
                    Src::List(
                        d.args
                            .iter()
                            .filter(|a| all || a.deprecation_reason.is_none())
                            .cloned()
                            .map(Src::InputValue)
                            .collect(),
                    )
                }
                "isDeprecated" => js(false),
                "deprecationReason" => Src::Js(JsValue::Undefined),
                _ => Src::Js(JsValue::Undefined),
            },
            Src::List(_) => Src::Js(JsValue::Undefined),
        })
    }

    /// `completeValue`
    fn complete_value(
        &mut self,
        ty: &TypeRef,
        nodes: &[&'a Field],
        parent: &TypeDef,
        field_name: &str,
        path: &[PathKey],
        result: Src,
    ) -> Result<JsValue, FieldFailure> {
        if let TypeRef::NonNull(inner) = ty {
            let completed = self.complete_value(inner, nodes, parent, field_name, path, result)?;
            if completed == JsValue::Null {
                return Err(FieldFailure(
                    GqlError::new(format!(
                        "Cannot return null for non-nullable field {}.{field_name}.",
                        parent.name
                    ))
                    .with_class("Error"),
                ));
            }
            return Ok(completed);
        }
        if result.is_nullish() {
            return Ok(JsValue::Null);
        }
        if let TypeRef::List(item) = ty {
            let items: Vec<Src> = match result {
                Src::List(items) => items,
                Src::Js(JsValue::Array(items)) => items.into_iter().map(Src::Js).collect(),
                Src::Js(JsValue::Buffer(bytes)) => {
                    bytes.into_iter().map(|b| js(f64::from(b))).collect()
                }
                _ => {
                    return Err(FieldFailure(GqlError::new(format!(
                        "Expected Iterable, but did not find one for field \"{}.{field_name}\".",
                        parent.name
                    ))));
                }
            };
            let mut out = Vec::with_capacity(items.len());
            for (i, value) in items.into_iter().enumerate() {
                let mut item_path = path.to_vec();
                item_path.push(PathKey::Index(i));
                let completed =
                    match self.complete_value(item, nodes, parent, field_name, &item_path, value) {
                        Ok(v) => v,
                        Err(FieldFailure(e)) => {
                            let e = Self::located(e, nodes, &item_path);
                            self.handle_field_error(e, item, &item_path)?
                        }
                    };
                out.push(completed);
            }
            return Ok(JsValue::Array(out));
        }
        let Some(def) = self.schema.named(ty) else {
            return Ok(JsValue::Null);
        };
        if def.is_leaf() {
            let value = match result {
                Src::Js(v) => v,
                _ => JsValue::Undefined,
            };
            if def.kind == TypeKind::Enum {
                return match &value {
                    JsValue::String(s) if def.enum_values.iter().any(|v| &v.name == s) => Ok(value),
                    other => Err(FieldFailure(GqlError::new(format!(
                        "Enum \"{}\" cannot represent value: {}",
                        def.name,
                        super::jsutil::inspect(other)
                    )))),
                };
            }
            return match serialize(def, &value) {
                Ok(JsValue::Null | JsValue::Undefined) => Err(FieldFailure(
                    GqlError::new(format!(
                        "Expected `{}.serialize({})` to return non-nullable value, returned: {}",
                        def.name,
                        super::jsutil::inspect(&value),
                        "undefined"
                    ))
                    .with_class("Error"),
                )),
                Ok(v) => Ok(v),
                Err(message) => Err(FieldFailure(GqlError::new(message))),
            };
        }
        // object types (the schema has no abstract types)
        let def = def.clone();
        let fields = self.collect_subfields(&def, nodes).map_err(FieldFailure)?;
        self.execute_fields(&def, &result, path, fields)
    }
}

/// `getOperationAST(document, operationName)`
pub fn get_operation<'d>(
    document: &'d Document,
    operation_name: Option<&str>,
) -> Option<&'d OperationDefinition> {
    let mut found = None;
    for def in &document.definitions {
        if let Definition::Operation(op) = def {
            match operation_name {
                None => {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(op);
                }
                Some(name) => {
                    if op.name.as_ref().is_some_and(|n| n.value == name) {
                        return Some(op);
                    }
                }
            }
        }
    }
    found
}

/// `execute({ schema, document, variableValues, operationName })`
pub async fn execute(
    schema: &Schema,
    document: &Document,
    operation_name: Option<&str>,
    raw_variables: &IndexMap<String, JsValue>,
    resolver: &dyn RootResolver,
) -> ExecutionResult {
    // buildExecutionContext
    let mut operation: Option<&OperationDefinition> = None;
    let mut fragments: HashMap<String, &FragmentDefinition> = HashMap::new();
    for def in &document.definitions {
        match def {
            Definition::Operation(op) => match operation_name {
                None => {
                    if operation.is_some() {
                        return ExecutionResult {
                            data: None,
                            errors: vec![GqlError::new(
                                "Must provide operation name if query contains multiple operations.",
                            )],
                        };
                    }
                    operation = Some(op);
                }
                Some(name) => {
                    if op.name.as_ref().is_some_and(|n| n.value == name) {
                        operation = Some(op);
                    }
                }
            },
            Definition::Fragment(f) => {
                fragments.insert(f.name.value.clone(), f);
            }
            Definition::TypeSystem(_) => {}
        }
    }
    let Some(operation) = operation else {
        let message = match operation_name {
            Some(name) => format!("Unknown operation named \"{name}\"."),
            None => "Must provide an operation.".to_owned(),
        };
        return ExecutionResult {
            data: None,
            errors: vec![GqlError::new(message)],
        };
    };
    let variables =
        match get_variable_values(schema, &operation.variable_definitions, raw_variables) {
            Ok(v) => v,
            Err(errors) => return ExecutionResult { data: None, errors },
        };
    let mut exec = Exec {
        schema,
        fragments,
        variables,
        errors: Vec::new(),
        error_positions: Vec::new(),
    };

    // executeOperation
    let Some(root) = schema.root_type(operation.operation) else {
        let e = GqlError::new(format!(
            "Schema is not configured to execute {} operation.",
            operation.operation.as_str()
        ))
        .at([operation.pos]);
        exec.add_error(e, None);
        return ExecutionResult {
            data: Some(JsValue::Null),
            errors: exec.errors,
        };
    };
    let root = root.clone();
    let fields = {
        let mut fields = IndexMap::new();
        let mut visited = Vec::new();
        if let Err(e) =
            exec.collect_fields_impl(&root, &operation.selection_set, &mut fields, &mut visited)
        {
            exec.add_error(e, None);
            return ExecutionResult {
                data: Some(JsValue::Null),
                errors: exec.errors,
            };
        }
        fields
    };
    let fragment_refs: HashMap<String, &FragmentDefinition> = exec.fragments.clone();
    let mut data: IndexMap<String, JsValue> = IndexMap::new();
    for (response_name, nodes) in fields {
        let path = vec![PathKey::Key(response_name.clone())];
        let Some(def) = schema.field_def(&root.name, &nodes[0].name.value).cloned() else {
            continue;
        };
        let resolved: Result<Src, GqlError> = if def.name.starts_with("__") {
            match def.name.as_str() {
                "__typename" => Ok(js(root.name.as_str())),
                "__schema" => Ok(Src::Schema),
                _ => get_argument_values(
                    schema,
                    &def.args,
                    &nodes[0].arguments,
                    nodes[0].pos,
                    &exec.variables,
                )
                .map(|args| match args.get("name") {
                    Some(JsValue::String(n)) if schema.get(n).is_some() => {
                        Src::Type(TypeRef::Named(n.clone()))
                    }
                    _ => Src::Js(JsValue::Undefined),
                }),
            }
        } else {
            match get_argument_values(
                schema,
                &def.args,
                &nodes[0].arguments,
                nodes[0].pos,
                &exec.variables,
            ) {
                Err(e) => Err(e),
                Ok(args) => {
                    let info = ResolveInfo {
                        parent_type: &root.name,
                        field_name: &def.name,
                        field_nodes: &nodes,
                        fragments: &fragment_refs,
                        variables: &exec.variables,
                    };
                    match resolver.resolve(args, &info).await {
                        None => Ok(Src::Js(JsValue::Undefined)),
                        Some(r) => r.map(Src::Js),
                    }
                }
            }
        };
        let outcome = match resolved {
            Err(e) => {
                let e = Exec::located(e, &nodes, &path);
                exec.handle_field_error(e, &def.ty, &path)
            }
            Ok(value) => match exec.complete_value(&def.ty, &nodes, &root, &def.name, &path, value)
            {
                Ok(v) => Ok(v),
                Err(FieldFailure(e)) => {
                    let e = Exec::located(e, &nodes, &path);
                    exec.handle_field_error(e, &def.ty, &path)
                }
            },
        };
        match outcome {
            Ok(v) => {
                data.insert(response_name, v);
            }
            Err(FieldFailure(e)) => {
                exec.add_error(e, None);
                return ExecutionResult {
                    data: Some(JsValue::Null),
                    errors: exec.errors,
                };
            }
        }
    }
    ExecutionResult {
        data: Some(JsValue::Object(data)),
        errors: exec.errors,
    }
}
