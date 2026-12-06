//! Input and output coercion: the built-in scalars' `serialize` /
//! `parseValue` / `parseLiteral`, graphql-scalars `JSON`,
//! `coerceInputValue`, `valueFromAST`, `getVariableValues`,
//! `getArgumentValues` and `astFromValue` (graphql-js 16.15).

use indexmap::IndexMap;
use service_engine_core::js::{js_ordered, to_number};
use service_engine_core::value::{JsValue, js_number_to_string};

use super::ast::{self, Value as AstValue};
use super::error::{GqlError, PathKey, print_path};
use super::jsutil::{
    did_you_mean, inspect, print_string, print_type, print_value, suggestion_list,
};
use super::schema::{InputValueDef, ScalarKind, Schema, TypeDef, TypeKind, TypeRef};

pub type Variables = IndexMap<String, JsValue>;

/// A scalar coercion failure: the message, and whether it is a
/// `GraphQLError` (scalar errors always are).
pub type ScalarError = String;

/// `serializeObject`: `valueOf()` then `toJSON()` for objects.
fn serialize_object(value: &JsValue) -> JsValue {
    match value {
        JsValue::Date(ms) => JsValue::Number(*ms),
        JsValue::Buffer(bytes) => JsValue::Object(
            [
                ("type".to_owned(), JsValue::from("Buffer")),
                (
                    "data".to_owned(),
                    JsValue::Array(
                        bytes
                            .iter()
                            .map(|b| JsValue::Number(f64::from(*b)))
                            .collect(),
                    ),
                ),
            ]
            .into_iter()
            .collect(),
        ),
        other => other.clone(),
    }
}

/// `scalar.serialize(value)`
pub fn serialize(scalar: &TypeDef, value: &JsValue) -> Result<JsValue, ScalarError> {
    match scalar.scalar {
        ScalarKind::String => {
            let coerced = serialize_object(value);
            match &coerced {
                JsValue::String(_) => Ok(coerced),
                JsValue::Bool(b) => Ok(JsValue::from(if *b { "true" } else { "false" })),
                JsValue::Number(n) if n.is_finite() => Ok(JsValue::String(js_number_to_string(*n))),
                _ => Err(format!("String cannot represent value: {}", inspect(value))),
            }
        }
        ScalarKind::Float => {
            let coerced = serialize_object(value);
            if let JsValue::Bool(b) = coerced {
                return Ok(JsValue::Number(if b { 1.0 } else { 0.0 }));
            }
            let num = match &coerced {
                JsValue::String(s) if !s.is_empty() => JsValue::Number(to_number(&coerced)),
                other => other.clone(),
            };
            match num {
                JsValue::Number(n) if n.is_finite() => Ok(JsValue::Number(n)),
                _ => Err(format!(
                    "Float cannot represent non numeric value: {}",
                    inspect(&coerced)
                )),
            }
        }
        ScalarKind::Boolean => {
            let coerced = serialize_object(value);
            match coerced {
                JsValue::Bool(b) => Ok(JsValue::Bool(b)),
                JsValue::Number(n) if n.is_finite() => Ok(JsValue::Bool(n != 0.0)),
                _ => Err(format!(
                    "Boolean cannot represent a non boolean value: {}",
                    inspect(&coerced)
                )),
            }
        }
        ScalarKind::Int => {
            let coerced = serialize_object(value);
            if let JsValue::Bool(b) = coerced {
                return Ok(JsValue::Number(if b { 1.0 } else { 0.0 }));
            }
            let num = match &coerced {
                JsValue::String(s) if !s.is_empty() => to_number(&coerced),
                JsValue::Number(n) => *n,
                _ => f64::NAN,
            };
            if !matches!(coerced, JsValue::Number(_) | JsValue::String(_))
                || num.fract() != 0.0
                || !num.is_finite()
            {
                return Err(format!(
                    "Int cannot represent non-integer value: {}",
                    inspect(&coerced)
                ));
            }
            if !(-2147483648.0..=2147483647.0).contains(&num) {
                return Err(format!(
                    "Int cannot represent non 32-bit signed integer value: {}",
                    inspect(&coerced)
                ));
            }
            Ok(JsValue::Number(num))
        }
        ScalarKind::Id => {
            let coerced = serialize_object(value);
            match &coerced {
                JsValue::String(_) => Ok(coerced),
                JsValue::Number(n) if n.fract() == 0.0 && n.is_finite() => {
                    Ok(JsValue::String(js_number_to_string(*n)))
                }
                _ => Err(format!("ID cannot represent value: {}", inspect(value))),
            }
        }
        ScalarKind::Json | ScalarKind::Custom => Ok(value.clone()),
    }
}

/// `scalar.parseValue(value)`; `Ok(Undefined)` means invalid without an
/// error message.
pub fn parse_value(scalar: &TypeDef, value: &JsValue) -> Result<JsValue, ScalarError> {
    match scalar.scalar {
        ScalarKind::String => match value {
            JsValue::String(_) => Ok(value.clone()),
            _ => Err(format!(
                "String cannot represent a non string value: {}",
                inspect(value)
            )),
        },
        ScalarKind::Float => match value {
            JsValue::Number(n) if n.is_finite() => Ok(value.clone()),
            _ => Err(format!(
                "Float cannot represent non numeric value: {}",
                inspect(value)
            )),
        },
        ScalarKind::Boolean => match value {
            JsValue::Bool(_) => Ok(value.clone()),
            _ => Err(format!(
                "Boolean cannot represent a non boolean value: {}",
                inspect(value)
            )),
        },
        ScalarKind::Int => match value {
            JsValue::Number(n) if n.fract() == 0.0 && n.is_finite() => {
                if (-2147483648.0..=2147483647.0).contains(n) {
                    Ok(value.clone())
                } else {
                    Err(format!(
                        "Int cannot represent non 32-bit signed integer value: {}",
                        js_number_to_string(*n)
                    ))
                }
            }
            _ => Err(format!(
                "Int cannot represent non-integer value: {}",
                inspect(value)
            )),
        },
        ScalarKind::Id => match value {
            JsValue::String(_) => Ok(value.clone()),
            JsValue::Number(n) if n.fract() == 0.0 && n.is_finite() => {
                Ok(JsValue::String(js_number_to_string(*n)))
            }
            _ => Err(format!("ID cannot represent value: {}", inspect(value))),
        },
        ScalarKind::Json | ScalarKind::Custom => Ok(value.clone()),
    }
}

/// graphql-scalars `parseLiteral` / graphql-js `valueFromASTUntyped`.
fn parse_untyped(node: &AstValue, variables: Option<&Variables>, json: bool) -> JsValue {
    match node {
        AstValue::String { value, .. } => JsValue::String(value.clone()),
        AstValue::Boolean(b, _) => JsValue::Bool(*b),
        AstValue::Int(s, _) => {
            if json {
                JsValue::Number(s.parse().unwrap_or(f64::NAN))
            } else {
                // parseInt(value, 10)
                JsValue::Number(s.parse::<f64>().map(f64::trunc).unwrap_or(f64::NAN))
            }
        }
        AstValue::Float(s, _) => JsValue::Number(s.parse().unwrap_or(f64::NAN)),
        AstValue::Object(fields, _) => JsValue::Object(
            fields
                .iter()
                .map(|f| {
                    (
                        f.name.value.clone(),
                        parse_untyped(&f.value, variables, json),
                    )
                })
                .collect(),
        ),
        AstValue::List(items, _) => JsValue::Array(
            items
                .iter()
                .map(|i| parse_untyped(i, variables, json))
                .collect(),
        ),
        AstValue::Null(_) => JsValue::Null,
        AstValue::Variable(v) => variables
            .and_then(|vars| vars.get(&v.name.value).cloned())
            .unwrap_or(JsValue::Undefined),
        AstValue::Enum(s, _) => {
            if json {
                JsValue::Undefined
            } else {
                JsValue::String(s.clone())
            }
        }
    }
}

/// `scalar.parseLiteral(node, variables)`
pub fn parse_literal(
    scalar: &TypeDef,
    node: &AstValue,
    variables: Option<&Variables>,
) -> Result<JsValue, ScalarError> {
    match scalar.scalar {
        ScalarKind::String => match node {
            AstValue::String { value, .. } => Ok(JsValue::String(value.clone())),
            _ => Err(format!(
                "String cannot represent a non string value: {}",
                print_value(node)
            )),
        },
        ScalarKind::Float => match node {
            AstValue::Float(s, _) | AstValue::Int(s, _) => {
                Ok(JsValue::Number(s.parse().unwrap_or(f64::NAN)))
            }
            _ => Err(format!(
                "Float cannot represent non numeric value: {}",
                print_value(node)
            )),
        },
        ScalarKind::Boolean => match node {
            AstValue::Boolean(b, _) => Ok(JsValue::Bool(*b)),
            _ => Err(format!(
                "Boolean cannot represent a non boolean value: {}",
                print_value(node)
            )),
        },
        ScalarKind::Int => match node {
            AstValue::Int(s, _) => {
                let n: f64 = s.parse().unwrap_or(f64::NAN);
                if (-2147483648.0..=2147483647.0).contains(&n) {
                    Ok(JsValue::Number(n))
                } else {
                    Err(format!(
                        "Int cannot represent non 32-bit signed integer value: {s}"
                    ))
                }
            }
            _ => Err(format!(
                "Int cannot represent non-integer value: {}",
                print_value(node)
            )),
        },
        ScalarKind::Id => match node {
            AstValue::String { value, .. } => Ok(JsValue::String(value.clone())),
            AstValue::Int(s, _) => Ok(JsValue::String(s.clone())),
            _ => Err(format!(
                "ID cannot represent a non-string and non-integer value: {}",
                print_value(node)
            )),
        },
        ScalarKind::Json => Ok(parse_untyped(node, variables, true)),
        ScalarKind::Custom => Ok(parse_untyped(node, variables, false)),
    }
}

/// `coerceInputValue` with an error callback receiving
/// `(path, invalidValue, message)`.
pub fn coerce_input_value(
    schema: &Schema,
    value: &JsValue,
    ty: &TypeRef,
    path: &mut Vec<PathKey>,
    on_error: &mut dyn FnMut(&[PathKey], &JsValue, String),
) -> JsValue {
    match ty {
        TypeRef::NonNull(inner) => {
            if !matches!(value, JsValue::Null | JsValue::Undefined) {
                return coerce_input_value(schema, value, inner, path, on_error);
            }
            on_error(
                path,
                value,
                format!("Expected non-nullable type \"{ty}\" not to be null."),
            );
            JsValue::Undefined
        }
        _ if matches!(value, JsValue::Null | JsValue::Undefined) => JsValue::Null,
        TypeRef::List(item) => match value {
            JsValue::Array(items) => JsValue::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        path.push(PathKey::Index(i));
                        let out = coerce_input_value(schema, v, item, path, on_error);
                        path.pop();
                        out
                    })
                    .collect(),
            ),
            other => JsValue::Array(vec![coerce_input_value(
                schema, other, item, path, on_error,
            )]),
        },
        TypeRef::Named(name) => {
            let Some(def) = schema.get(name) else {
                return JsValue::Undefined;
            };
            if def.kind == TypeKind::InputObject {
                let JsValue::Object(input) = value else {
                    on_error(
                        path,
                        value,
                        format!("Expected type \"{name}\" to be an object."),
                    );
                    return JsValue::Undefined;
                };
                let mut coerced: IndexMap<String, JsValue> = IndexMap::new();
                for field in def.input_fields.values() {
                    let field_value = input
                        .get(&field.name)
                        .cloned()
                        .unwrap_or(JsValue::Undefined);
                    if field_value.is_undefined() {
                        if let Some(default) = &field.default_value {
                            coerced.insert(field.name.clone(), default.clone());
                        } else if field.ty.is_non_null() {
                            on_error(
                                path,
                                value,
                                format!(
                                    "Field \"{}\" of required type \"{}\" was not provided.",
                                    field.name, field.ty
                                ),
                            );
                        }
                        continue;
                    }
                    path.push(PathKey::Key(field.name.clone()));
                    let out = coerce_input_value(schema, &field_value, &field.ty, path, on_error);
                    path.pop();
                    coerced.insert(field.name.clone(), out);
                }
                for (key, _) in js_ordered(input) {
                    if !def.input_fields.contains_key(key) {
                        let names: Vec<&String> = def.input_fields.keys().collect();
                        let suggestions = suggestion_list(key, &names);
                        on_error(
                            path,
                            value,
                            format!(
                                "Field \"{key}\" is not defined by type \"{name}\".{}",
                                did_you_mean(None, &suggestions)
                            ),
                        );
                    }
                }
                if def.is_one_of {
                    let keys: Vec<String> = coerced.keys().cloned().collect();
                    if keys.len() != 1 {
                        on_error(
                            path,
                            value,
                            format!("Exactly one key must be specified for OneOf type \"{name}\"."),
                        );
                    }
                    if let Some(key) = keys.first()
                        && coerced[key] == JsValue::Null
                    {
                        let mut p = path.clone();
                        p.push(PathKey::Key(key.clone()));
                        on_error(
                            &p,
                            &JsValue::Null,
                            format!("Field \"{key}\" must be non-null."),
                        );
                    }
                }
                return JsValue::Object(coerced);
            }
            if def.kind == TypeKind::Enum {
                return match value {
                    JsValue::String(s) if def.enum_values.iter().any(|v| &v.name == s) => {
                        value.clone()
                    }
                    JsValue::String(s) => {
                        let names: Vec<&String> = def.enum_values.iter().map(|v| &v.name).collect();
                        let suggestions = suggestion_list(s, &names);
                        on_error(
                            path,
                            value,
                            format!(
                                "Value \"{s}\" does not exist in \"{name}\" enum.{}",
                                did_you_mean(None, &suggestions)
                            ),
                        );
                        JsValue::Undefined
                    }
                    other => {
                        on_error(
                            path,
                            value,
                            format!(
                                "Enum \"{name}\" cannot represent non-string value: {}.",
                                inspect(other)
                            ),
                        );
                        JsValue::Undefined
                    }
                };
            }
            match parse_value(def, value) {
                Ok(JsValue::Undefined) => {
                    on_error(path, value, format!("Expected type \"{name}\"."));
                    JsValue::Undefined
                }
                Ok(v) => v,
                Err(message) => {
                    on_error(path, value, message);
                    JsValue::Undefined
                }
            }
        }
    }
}

fn is_missing_variable(node: &AstValue, variables: Option<&Variables>) -> bool {
    match node {
        AstValue::Variable(v) => variables
            .and_then(|vars| vars.get(&v.name.value))
            .is_none_or(JsValue::is_undefined),
        _ => false,
    }
}

/// `valueFromAST(node, type, variables)`; `None` is JS `undefined`
/// (invalid).
pub fn value_from_ast(
    schema: &Schema,
    node: &AstValue,
    ty: &TypeRef,
    variables: Option<&Variables>,
) -> Option<JsValue> {
    if let AstValue::Variable(v) = node {
        let value = variables.and_then(|vars| vars.get(&v.name.value))?;
        if value.is_undefined() {
            return None;
        }
        if *value == JsValue::Null && ty.is_non_null() {
            return None;
        }
        return Some(value.clone());
    }
    match ty {
        TypeRef::NonNull(inner) => {
            if matches!(node, AstValue::Null(_)) {
                return None;
            }
            value_from_ast(schema, node, inner, variables)
        }
        _ if matches!(node, AstValue::Null(_)) => Some(JsValue::Null),
        TypeRef::List(item) => {
            if let AstValue::List(items, _) = node {
                let mut out = Vec::new();
                for item_node in items {
                    if is_missing_variable(item_node, variables) {
                        if item.is_non_null() {
                            return None;
                        }
                        out.push(JsValue::Null);
                    } else {
                        out.push(value_from_ast(schema, item_node, item, variables)?);
                    }
                }
                return Some(JsValue::Array(out));
            }
            Some(JsValue::Array(vec![value_from_ast(
                schema, node, item, variables,
            )?]))
        }
        TypeRef::Named(name) => {
            let def = schema.get(name)?;
            match def.kind {
                TypeKind::InputObject => {
                    let AstValue::Object(fields, _) = node else {
                        return None;
                    };
                    // keyMap: the last field node of a name wins
                    let mut by_name: IndexMap<&str, &ast::ObjectField> = IndexMap::new();
                    for f in fields {
                        by_name.insert(f.name.value.as_str(), f);
                    }
                    let mut out: IndexMap<String, JsValue> = IndexMap::new();
                    for field in def.input_fields.values() {
                        let field_node = by_name.get(field.name.as_str());
                        match field_node {
                            Some(f) if !is_missing_variable(&f.value, variables) => {
                                out.insert(
                                    field.name.clone(),
                                    value_from_ast(schema, &f.value, &field.ty, variables)?,
                                );
                            }
                            _ => {
                                if let Some(default) = &field.default_value {
                                    out.insert(field.name.clone(), default.clone());
                                } else if field.ty.is_non_null() {
                                    return None;
                                }
                            }
                        }
                    }
                    if def.is_one_of
                        && (out.len() != 1 || out.values().next() == Some(&JsValue::Null))
                    {
                        return None;
                    }
                    Some(JsValue::Object(out))
                }
                TypeKind::Enum => match node {
                    AstValue::Enum(v, _) if def.enum_values.iter().any(|e| &e.name == v) => {
                        Some(JsValue::String(v.clone()))
                    }
                    _ => None,
                },
                TypeKind::Scalar => match parse_literal(def, node, variables) {
                    Ok(JsValue::Undefined) | Err(_) => None,
                    Ok(v) => Some(v),
                },
                _ => None,
            }
        }
    }
}

/// `coerceVariableValues` (via `getVariableValues`, at most 50 errors).
pub fn get_variable_values(
    schema: &Schema,
    definitions: &[ast::VariableDefinition],
    inputs: &IndexMap<String, JsValue>,
) -> Result<Variables, Vec<GqlError>> {
    let mut errors: Vec<GqlError> = Vec::new();
    let mut coerced = Variables::new();
    let max_errors = 50;
    let push = |errors: &mut Vec<GqlError>, e: GqlError| -> bool {
        if errors.len() >= max_errors {
            errors.push(GqlError::new(
                "Too many errors processing variables, error limit reached. Execution aborted.",
            ));
            return false;
        }
        errors.push(e);
        true
    };
    for def in definitions {
        let var_name = &def.variable.name.value;
        let var_type = match schema.type_from_ast(&def.ty) {
            Some(t) if schema.is_input_type(&t) => t,
            _ => {
                let e = GqlError::new(format!(
                    "Variable \"${var_name}\" expected value of type \"{}\" which cannot be used as an input type.",
                    print_type(&def.ty)
                ))
                .at([def.ty.pos()]);
                if !push(&mut errors, e) {
                    return Err(errors);
                }
                continue;
            }
        };
        let Some(value) = inputs.get(var_name) else {
            if let Some(default) = &def.default_value {
                if let Some(v) = value_from_ast(schema, default, &var_type, None) {
                    coerced.insert(var_name.clone(), v);
                }
            } else if var_type.is_non_null() {
                let e = GqlError::new(format!(
                    "Variable \"${var_name}\" of required type \"{var_type}\" was not provided."
                ))
                .at([def.pos])
                .with_class("GraphQLError");
                if !push(&mut errors, e) {
                    return Err(errors);
                }
            }
            continue;
        };
        if *value == JsValue::Null && var_type.is_non_null() {
            let e = GqlError::new(format!(
                "Variable \"${var_name}\" of non-null type \"{var_type}\" must not be null."
            ))
            .at([def.pos]);
            if !push(&mut errors, e) {
                return Err(errors);
            }
            continue;
        }
        let mut local: Vec<GqlError> = Vec::new();
        let out = coerce_input_value(
            schema,
            value,
            &var_type,
            &mut Vec::new(),
            &mut |path, invalid, message| {
                let mut prefix = format!(
                    "Variable \"${var_name}\" got invalid value {}",
                    inspect(invalid)
                );
                if !path.is_empty() {
                    prefix.push_str(&format!(" at \"{var_name}{}\"", print_path(path)));
                }
                local.push(GqlError::new(format!("{prefix}; {message}")).at([def.pos]));
            },
        );
        for e in local {
            if !push(&mut errors, e) {
                return Err(errors);
            }
        }
        if !out.is_undefined() {
            coerced.insert(var_name.clone(), out);
        } else {
            coerced.insert(var_name.clone(), JsValue::Undefined);
        }
    }
    if errors.is_empty() {
        Ok(coerced)
    } else {
        Err(errors)
    }
}

/// `getArgumentValues(def, node, variableValues)`
pub fn get_argument_values(
    schema: &Schema,
    defs: &[InputValueDef],
    arguments: &[ast::Argument],
    node_pos: usize,
    variables: &Variables,
) -> Result<IndexMap<String, JsValue>, GqlError> {
    let mut by_name: IndexMap<&str, &ast::Argument> = IndexMap::new();
    for a in arguments {
        by_name.insert(a.name.value.as_str(), a);
    }
    let mut coerced: IndexMap<String, JsValue> = IndexMap::new();
    for def in defs {
        let Some(arg) = by_name.get(def.name.as_str()) else {
            if let Some(default) = &def.default_value {
                coerced.insert(def.name.clone(), default.clone());
            } else if def.ty.is_non_null() {
                return Err(GqlError::new(format!(
                    "Argument \"{}\" of required type \"{}\" was not provided.",
                    def.name, def.ty
                ))
                .at([node_pos]));
            }
            continue;
        };
        let value_node = &arg.value;
        let mut is_null = matches!(value_node, AstValue::Null(_));
        if let AstValue::Variable(v) = value_node {
            let var = &v.name.value;
            match variables.get(var) {
                None => {
                    if let Some(default) = &def.default_value {
                        coerced.insert(def.name.clone(), default.clone());
                    } else if def.ty.is_non_null() {
                        return Err(GqlError::new(format!(
                            "Argument \"{}\" of required type \"{}\" was provided the variable \"${var}\" which was not provided a runtime value.",
                            def.name, def.ty
                        ))
                        .at([value_node.pos()]));
                    }
                    continue;
                }
                Some(value) => is_null = matches!(value, JsValue::Null | JsValue::Undefined),
            }
        }
        if is_null && def.ty.is_non_null() {
            return Err(GqlError::new(format!(
                "Argument \"{}\" of non-null type \"{}\" must not be null.",
                def.name, def.ty
            ))
            .at([value_node.pos()]));
        }
        match value_from_ast(schema, value_node, &def.ty, Some(variables)) {
            Some(v) => {
                coerced.insert(def.name.clone(), v);
            }
            None => {
                return Err(GqlError::new(format!(
                    "Argument \"{}\" has invalid value {}.",
                    def.name,
                    print_value(value_node)
                ))
                .at([value_node.pos()]));
            }
        }
    }
    Ok(coerced)
}

/// `print(astFromValue(value, type))` for introspection `defaultValue`.
pub fn print_default(schema: &Schema, value: &JsValue, ty: &TypeRef) -> Option<String> {
    match ty {
        TypeRef::NonNull(inner) => {
            if *value == JsValue::Null {
                return None;
            }
            print_default(schema, value, inner)
        }
        _ if *value == JsValue::Null => Some("null".into()),
        _ if value.is_undefined() => None,
        TypeRef::List(item) => match value {
            JsValue::Array(items) => {
                let parts: Vec<String> = items
                    .iter()
                    .filter_map(|v| print_default(schema, v, item))
                    .collect();
                Some(format!("[{}]", parts.join(", ")))
            }
            other => print_default(schema, other, item),
        },
        TypeRef::Named(name) => {
            let def = schema.get(name)?;
            if def.kind == TypeKind::InputObject {
                let JsValue::Object(map) = value else {
                    return None;
                };
                let parts: Vec<String> = def
                    .input_fields
                    .values()
                    .filter_map(|f| {
                        map.get(&f.name)
                            .and_then(|v| print_default(schema, v, &f.ty))
                            .map(|s| format!("{}: {s}", f.name))
                    })
                    .collect();
                return Some(format!("{{{}}}", parts.join(", ")));
            }
            let serialized = serialize(def, value).ok()?;
            Some(match serialized {
                JsValue::Bool(b) => b.to_string(),
                JsValue::Number(n) => js_number_to_string(n),
                JsValue::String(s) if def.kind == TypeKind::Enum => s,
                JsValue::String(s) => print_string(&s),
                _ => return None,
            })
        }
    }
}
