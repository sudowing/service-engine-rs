//! Per-operation validators and reports (`src/utils.ts:105-271,526-597,
//! 661-733`, PARITY §8.2).

use indexmap::IndexMap;

use super::{FieldReport, GeoqueryType, Marker, Report, ResourceValidator, Schema};
use crate::context::Context;
use crate::js::{to_js_string, truthy};
use crate::search::{SearchParse, search_query_parser};
use crate::service::{DbResources, SurveyRow};
use crate::value::JsValue;

/// `modifyValidator(validator, operation)` (P-141..P-143, P25). Removed
/// fields leave both `$_terms.keys` and `_ids` (see the module docs of
/// [`super`]); `required` is set on the child schema, so it affects
/// validation too. Delete's schema is `.unknown(true)`.
pub fn modify_validator(validator: &ResourceValidator, operation: &str) -> ResourceValidator {
    let mut out = validator.clone();
    let mut removed = Vec::new();
    for id in validator.ids.iter() {
        let Some(schema) = out.fields.get_mut(id) else {
            continue;
        };
        let mut delete = false;
        match operation {
            "create" => {
                if schema.has(Marker::CreateDisabled) {
                    delete = true;
                }
                if schema.has(Marker::CreateRequired) {
                    schema.required = true;
                }
            }
            "update" => {
                if schema.has(Marker::UniqueKeyComponent) {
                    schema.required = true;
                }
                if schema.has(Marker::UpdateDisabled) {
                    delete = true;
                }
            }
            "read" => {
                if schema.has(Marker::UniqueKeyComponent) {
                    schema.required = true;
                }
            }
            "delete" => {
                if schema.has(Marker::UniqueKeyComponent) {
                    schema.required = true;
                } else {
                    delete = true;
                }
            }
            _ => {}
        }
        if delete {
            removed.push(id.clone());
        }
    }
    // Joi keeps an object's keys in two places and validates from
    // `$_terms.keys`: removing a field only from `_ids._byKey` (as 1.x did)
    // left it accepted (P25). Both are pruned.
    for id in &removed {
        out.fields.shift_remove(id);
        out.ids.shift_remove(id);
    }
    // delete uses only the key; other fields have always been accepted and
    // ignored (a REST DELETE may carry a body), so they stay accepted
    if operation == "delete" {
        out.allow_unknown = true;
    }
    out
}

/// The exported `validate` helpers: `create`, `read`, `update` modify the
/// validator; `delete` uses the **read** modifier (P-148); `search` returns
/// it unchanged.
pub fn validate_for(validator: &ResourceValidator, operation: &str) -> ResourceValidator {
    match operation {
        "delete" => modify_validator(validator, "read"),
        "search" => validator.clone(),
        other => modify_validator(validator, other),
    }
}

/// `reducerValidatorInspector` for one field.
fn inspect(schema: &Schema) -> FieldReport {
    FieldReport {
        field_type: schema.kind,
        required: schema.required,
        key_component: schema.has(Marker::UniqueKeyComponent),
        geoquery_type: schema.has(Marker::GeoQuery).then(|| {
            if schema.has(Marker::GeoPoint) {
                GeoqueryType::Point
            } else {
                GeoqueryType::Polygon
            }
        }),
        json_type: schema.has(Marker::Json),
        soft_delete_flag: schema.has(Marker::SoftDelete),
        update_disabled: schema.has(Marker::UpdateDisabled),
        create_required: schema.has(Marker::CreateRequired),
        create_disabled: schema.has(Marker::CreateDisabled),
    }
}

/// `validatorInspector(validator, redactedFields)` (P-145): the `_ids`
/// fields minus the redacted ones.
pub fn validator_inspector(validator: &ResourceValidator, redacted_fields: &[String]) -> Report {
    validator
        .entries()
        .filter(|(id, _)| !redacted_fields.contains(id))
        .map(|(id, schema)| (id.clone(), inspect(schema)))
        .collect()
}

/// One value per operation (`IValidationExpanderSchema` /
/// `IValidationExpanderReport`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Operations<T> {
    pub create: T,
    pub read: T,
    pub update: T,
    pub delete: T,
    pub search: T,
}

impl<T> Operations<T> {
    pub fn get(&self, operation: &str) -> Option<&T> {
        match operation {
            "create" => Some(&self.create),
            "read" => Some(&self.read),
            "update" => Some(&self.update),
            "delete" => Some(&self.delete),
            "search" => Some(&self.search),
            _ => None,
        }
    }

    fn map<U>(&self, f: impl Fn(&T) -> U) -> Operations<U> {
        Operations {
            create: f(&self.create),
            read: f(&self.read),
            update: f(&self.update),
            delete: f(&self.delete),
            search: f(&self.search),
        }
    }
}

/// `IValidationExpanderMeta` (the `searchQueryParser` member is
/// [`ValidationExpander::search_query_parser`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ValidationMeta {
    /// deprecated: always empty in practice (soft delete was removed)
    pub soft_delete_fields: Vec<String>,
    /// fields `required` in the read report (P-146)
    pub unique_key_components: Vec<String>,
}

/// `validationExpander(validator, redactedFields)` (P-141..P-146).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ValidationExpander {
    pub schema: Operations<ResourceValidator>,
    pub report: Operations<Report>,
    pub meta: ValidationMeta,
}

pub fn validation_expander(
    validator: &ResourceValidator,
    redacted_fields: &[String],
) -> ValidationExpander {
    let schema = Operations {
        create: modify_validator(validator, "create"),
        read: modify_validator(validator, "read"),
        update: modify_validator(validator, "update"),
        delete: modify_validator(validator, "delete"),
        search: modify_validator(validator, "search"),
    };
    let report = schema.map(|v| validator_inspector(v, redacted_fields));
    let meta = ValidationMeta {
        soft_delete_fields: report
            .read
            .iter()
            .filter(|(_, r)| r.soft_delete_flag)
            .map(|(k, _)| k.clone())
            .collect(),
        unique_key_components: report
            .read
            .iter()
            .filter(|(_, r)| r.required)
            .map(|(k, _)| k.clone())
            .collect(),
    };
    ValidationExpander {
        schema,
        report,
        meta,
    }
}

impl ValidationExpander {
    /// `meta.searchQueryParser(query, apiType, context)`: parses against
    /// the unmodified validator (P-104) with the context's separator
    /// (`context.separator || context.seperator`).
    pub fn search_query_parser(
        &self,
        query: &IndexMap<String, JsValue>,
        context: Option<&Context>,
    ) -> Result<SearchParse, crate::js::JsThrow> {
        let separator = context.and_then(|c| {
            let pick = |k: &str| c.get(k).filter(|v| truthy(v)).map(to_js_string);
            pick("separator").or_else(|| pick("seperator"))
        });
        search_query_parser(&self.schema.search, query, separator.as_deref())
    }
}

/// `joiKeyComponent(joi, keyComponent)`.
pub fn joi_key_component(schema: Schema, key_component: bool) -> Schema {
    if key_component {
        schema.invalid([Marker::UniqueKeyComponent])
    } else {
        schema
    }
}

/// `joiRequired(joi, required)`: disabled in Node; the identity.
pub fn joi_required(schema: Schema, _required: bool) -> Schema {
    schema
}

/// `genDatabaseResourceValidators({ dbResourceRawRows, joiBase })`: one
/// validator per `<schema>_<name>` resource (columns keyed with
/// [`joi_key_component`] when `primarykey` is truthy), and `dbResources`
/// (the same rows grouped by resource and column). Both are JS objects in
/// Node, so their keys follow JS enumeration order.
pub fn gen_database_resource_validators(
    rows: &[SurveyRow],
    joi_base: impl Fn(&JsValue, &JsValue) -> Schema,
) -> (IndexMap<String, ResourceValidator>, DbResources) {
    let field = |row: &SurveyRow, key: &str| row.get(key).cloned().unwrap_or_default();
    let resource_name = |row: &SurveyRow| {
        format!(
            "{}_{}",
            to_js_string(&field(row, "resource_schema")),
            to_js_string(&field(row, "resource_name"))
        )
    };

    let mut catalog: IndexMap<String, IndexMap<String, Schema>> = IndexMap::new();
    let mut db_resources: DbResources = IndexMap::new();
    for row in rows {
        let name = resource_name(row);
        let column = to_js_string(&field(row, "resource_column_name"));
        let schema = joi_key_component(
            joi_base(&field(row, "type"), &field(row, "resource_type")),
            truthy(&field(row, "primarykey")),
        );
        catalog
            .entry(name.clone())
            .or_default()
            .insert(column.clone(), schema);
        db_resources
            .entry(name)
            .or_default()
            .insert(column, row.clone());
    }

    let validators = crate::js::js_key_order(catalog)
        .into_iter()
        .map(|(name, columns)| {
            (
                name,
                ResourceValidator::new(crate::js::js_key_order(columns)),
            )
        })
        .collect();
    let db_resources = crate::js::js_key_order(db_resources)
        .into_iter()
        .map(|(name, columns)| (name, crate::js::js_key_order(columns)))
        .collect();
    (validators, db_resources)
}
