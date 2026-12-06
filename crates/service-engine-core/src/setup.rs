//! `prepare()` (`src/setup.ts:49-271`, PARITY §2): survey the database,
//! refuse names GraphQL cannot represent, build the validators, apply
//! redaction, collect PostGIS geometry columns, build the resources and the
//! complex resources, and warn about unpublished complex resources. The
//! interfaces (GraphQL, gRPC, REST) and the gRPC bind follow in the facade.

use std::sync::Arc;

use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use crate::config::{ComplexResourceConfig, Metadata, SearchMiddleware};
use crate::constants::{BAD_CONFIG_COMPLEX_RESOURCE, STARTUP_FAILED, UNSUPPORTED_CHARACTER_IN_DB};
use crate::database::Aggregation;
use crate::error::{IgniteError, StartupError, StartupErrorCode};
use crate::js::to_js_string;
use crate::log::{Fields, Logger};
use crate::permissions::{ServicePermissions, publication_policy};
use crate::resource::{Db, GeoField, Resource, ResourceConfig, ResourceMap, SchemaResource};
use crate::service::{DbResources, SurveyRow};
use crate::validation::{ResourceValidator, gen_database_resource_validators};
use crate::value::JsValue;

/// What `prepare()` needs besides the database.
pub struct PrepareOptions<'a> {
    pub metadata: &'a mut Metadata,
    pub logger: &'a Logger,
    pub middleware: &'a IndexMap<String, SearchMiddleware>,
    pub supports_return: bool,
    pub complex_resources: &'a [ComplexResourceConfig],
    pub permissions: &'a ServicePermissions,
    pub page_limit: f64,
    pub redacted_fields: &'a IndexMap<String, Vec<String>>,
    /// knex `migrations.tableName` (`""` when absent)
    pub migration_table: &'a str,
}

/// What `prepare()` builds for the interfaces.
pub struct Prepared {
    pub survey_rows: Vec<SurveyRow>,
    pub validators: IndexMap<String, ResourceValidator>,
    /// redacted columns removed; complex `top:sub` names added (P-039)
    pub db_resources: DbResources,
    pub resources: ResourceMap,
}

const FIELDS_OF_CONCERN: [&str; 3] = ["resource_schema", "resource_name", "resource_column_name"];

fn fields(pairs: Vec<(&str, Value)>) -> Fields {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn field<'a>(row: &'a SurveyRow, key: &str) -> &'a JsValue {
    row.get(key).unwrap_or(&JsValue::Undefined)
}

/// `/[0-9a-zA-Z_]+/g` matches one run exactly (P-031).
fn one_legal_run(value: &str) -> bool {
    let runs = value
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|s| !s.is_empty())
        .count();
    runs == 1
}

fn startup_error(
    logger: &Logger,
    code: StartupErrorCode,
    message: &str,
    log: Fields,
    detail: Value,
) -> IgniteError {
    logger.fatal(log, STARTUP_FAILED);
    IgniteError::Startup(StartupError {
        code,
        message: message.to_owned(),
        detail,
    })
}

fn driver(e: crate::dialect::DriverError) -> IgniteError {
    IgniteError::Database(e.message)
}

/// `prepare({ db, ... })` up to the interfaces (P-030..P-039).
pub async fn prepare(db: &Db, options: PrepareOptions<'_>) -> Result<Prepared, IgniteError> {
    let logger = options.logger;
    let dialect = &db.dialect;
    // Node runs both with Promise.all; the first failure rejects
    let survey_rows = db
        .connection
        .raw(&dialect.survey_query(options.migration_table))
        .await
        .map_err(driver)?;
    let version_rows = db
        .connection
        .raw(dialect.version_query())
        .await
        .map_err(driver)?;

    // `dbVersionRawRows[0].db_version`: no row is a TypeError, a row
    // without the column leaves `version` undefined (dropped from JSON)
    let Some(version_row) = version_rows.first() else {
        return Err(crate::error::IgniteError::Config(
            "Cannot read properties of undefined (reading 'db_version')".into(),
        ));
    };
    let mut db_info = serde_json::Map::new();
    db_info.insert("dialect".into(), json!(dialect.client().knex_name()));
    if let Some(version) = version_row.get("db_version").filter(|v| !v.is_undefined()) {
        db_info.insert("version".into(), version.to_json_value());
    }
    db_info.insert(
        "pageLimit".into(),
        crate::value::js_number_json(options.page_limit),
    );
    options
        .metadata
        .0
        .insert("db_info".into(), Value::Object(db_info));

    // names GraphQL cannot represent, on published resources (P-031)
    let used_by_complex: IndexSet<String> = options
        .complex_resources
        .iter()
        .flat_map(|c| [c.top_resource_name.clone(), c.sub_resource_name.clone()])
        .collect();
    let unpublished = |row: &SurveyRow| {
        let name = format!(
            "{}_{}",
            to_js_string(field(row, "resource_schema")),
            to_js_string(field(row, "resource_name"))
        );
        !used_by_complex.contains(&name)
            && !["create", "read", "update", "delete"]
                .iter()
                .any(|op| options.permissions.permitted(&name, op))
    };
    let flagged = |row: &SurveyRow| {
        row.iter().any(|(key, value)| {
            let text = to_js_string(value);
            FIELDS_OF_CONCERN.contains(&key.as_str()) && !text.is_empty() && !one_legal_run(&text)
        })
    };
    let problems: Vec<&SurveyRow> = survey_rows
        .iter()
        .filter(|r| !unpublished(r))
        .filter(|r| flagged(r))
        .collect();
    if !problems.is_empty() {
        let problem_resources: Vec<Value> = problems
            .iter()
            .map(|r| JsValue::Object((*r).clone()).to_json_value())
            .collect();
        let fields_of_concern = json!(FIELDS_OF_CONCERN);
        return Err(startup_error(
            logger,
            StartupErrorCode::UnsupportedCharacterInDb,
            UNSUPPORTED_CHARACTER_IN_DB,
            fields(vec![
                (
                    "summary",
                    json!("unsupported character breaking GraphqL Schema"),
                ),
                ("detail", json!(UNSUPPORTED_CHARACTER_IN_DB)),
                ("problemResources", json!(problem_resources)),
                ("fieldsOfConcern", fields_of_concern.clone()),
            ]),
            json!({ "problemResources": problem_resources, "fieldsOfConcern": fields_of_concern }),
        ));
    }

    let (validators, mut db_resources) =
        gen_database_resource_validators(&survey_rows, |t, resource_type| {
            dialect.joi_base_for(&to_js_string(t), &to_js_string(resource_type))
        });

    // redacted columns leave dbResources only (P-033)
    for (resource, columns) in options.redacted_fields {
        if let Some(cols) = db_resources.get_mut(resource) {
            for column in columns {
                cols.shift_remove(column);
            }
        }
    }

    // two resources can publish the same name (`a_b.c` and `a.b_c` are both
    // `a_b_c`). An edge case: warn and carry on (P16). Like Node, the
    // columns of all of them are merged (`gen_database_resource_validators`
    // groups by published name) and queries go to the last one surveyed
    // (`schema_resources` keeps the last value)
    for collision in resource_name_collisions(&survey_rows) {
        logger.warn(
            fields(vec![
                ("publishedName", json!(collision.published_name)),
                ("resources", json!(collision.resources)),
                ("used", json!(collision.used)),
            ]),
            &collision.message(),
        );
    }

    let mut schema_resources: IndexMap<String, SchemaResource> = IndexMap::new();
    for row in &survey_rows {
        let resource_schema = to_js_string(field(row, "resource_schema"));
        let resource_name = to_js_string(field(row, "resource_name"));
        schema_resources.insert(
            format!("{resource_schema}_{resource_name}"),
            SchemaResource {
                resource_schema,
                resource_name,
            },
        );
    }

    // PostGIS geometry columns (P-035)
    let mut geo_fields: IndexMap<String, IndexMap<String, GeoField>> = IndexMap::new();
    if let Some(query) = dialect.geometry_columns_query()
        && schema_resources.contains_key("public_geometry_columns")
    {
        for row in db.connection.raw(query).await.map_err(driver)? {
            let name = format!(
                "{}_{}",
                to_js_string(field(&row, "resource_schema")),
                to_js_string(field(&row, "resource_name"))
            );
            let column = to_js_string(field(&row, "resource_column_name"));
            geo_fields.entry(name).or_default().insert(
                column,
                GeoField {
                    geometry_type: to_js_string(field(&row, "type")),
                    srid: field(&row, "srid").clone(),
                },
            );
        }
    }

    let resource = |name: &str,
                    validator: ResourceValidator,
                    schema: SchemaResource,
                    sub: Option<String>,
                    aggregation: Option<Aggregation>| {
        Arc::new(Resource::new(ResourceConfig {
            db: db.clone(),
            logger: logger.clone(),
            name: name.to_owned(),
            validator,
            schema_resource: schema,
            middleware: options.middleware.get(name).cloned(),
            sub_resource_name: sub,
            aggregation,
            geo_fields: geo_fields.get(name).cloned(),
            supports_return: options.supports_return,
            page_limit: options.page_limit,
            redacted_fields: redacted_for(options.redacted_fields, name),
        }))
    };

    let mut resources: ResourceMap = IndexMap::new();
    for (name, validator) in &validators {
        let schema = schema_resources
            .get(name)
            .cloned()
            .expect("every validator comes from the survey");
        resources.insert(
            name.clone(),
            resource(name, validator.clone(), schema, None, None),
        );
    }

    for complex in options.complex_resources {
        let (top, sub) = (&complex.top_resource_name, &complex.sub_resource_name);
        if !db_resources.contains_key(top) || !db_resources.contains_key(sub) {
            let complex_query = json!({ "topResourceName": top, "subResourceName": sub });
            return Err(startup_error(
                logger,
                StartupErrorCode::BadConfigComplexResource,
                BAD_CONFIG_COMPLEX_RESOURCE,
                fields(vec![
                    ("summary", json!("bad configuration")),
                    ("detail", json!(BAD_CONFIG_COMPLEX_RESOURCE)),
                    ("complex_query", complex_query.clone()),
                ]),
                json!({ "complex_query": complex_query }),
            ));
        }
        let name = format!("{top}:{sub}");
        let aggregation = Aggregation {
            calculated_fields: complex.calculated_fields.clone(),
            group_by: complex.group_by.clone(),
        };
        let schema = schema_resources
            .get(top)
            .cloned()
            .expect("top resource was surveyed");
        resources.insert(
            name.clone(),
            resource(
                &name,
                validators[top].clone(),
                schema,
                Some(sub.clone()),
                Some(aggregation),
            ),
        );
    }

    // complex resources over an unreadable subresource (P-038)
    for name in resources.keys() {
        if !name.contains(':')
            || publication_policy(options.permissions, &db_resources, name).search
        {
            continue;
        }
        let sub_resource = name.split(':').nth(1).unwrap_or_default();
        if !options.permissions.resources.contains_key(name)
            && options.permissions.permitted(name, "read")
            && !publication_policy(options.permissions, &db_resources, sub_resource).search
        {
            logger.warn(
                fields(vec![("complexResource", json!(name)), ("subResource", json!(sub_resource))]),
                &format!(
                    "complex resource not published: its subresource is not readable. Grant it explicitly to publish it: resourcePermissions: {{ \"{name}\": permit().read() }}"
                ),
            );
        }
    }

    // the GraphQL / gRPC schema builders point `top:sub` at the top
    // resource's columns (P-039)
    for name in resources.keys().filter(|n| n.contains(':')) {
        let top = crate::naming::get_first_if_separated(name, ":");
        if let Some(columns) = db_resources.get(top).cloned() {
            db_resources.insert(name.clone(), columns);
        }
    }

    Ok(Prepared {
        survey_rows,
        validators,
        db_resources,
        resources,
    })
}

/// Database resources published under the same name (P16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameCollision {
    /// `${schema}_${table}`
    pub published_name: String,
    /// the qualified `schema.table` names, in survey order
    pub resources: Vec<String>,
    /// the one queries go to (the last surveyed)
    pub used: String,
}

impl NameCollision {
    /// The startup warning's message.
    pub fn message(&self) -> String {
        format!(
            "resource name collision: {} are both published as \"{}\". Queries go to {} and the columns of all of them are merged. Rename one, or keep it out of the service with permissions.",
            self.resources.join(" and "),
            self.published_name,
            self.used
        )
    }
}

/// `resourceNameCollisions(rows)`: names are `${schema}_${table}`, so
/// `a_b.c` and `a.b_c` are both `a_b_c`. For each name claimed by more than
/// one resource: the resources in survey order and the one used (the last).
pub fn resource_name_collisions(rows: &[SurveyRow]) -> Vec<NameCollision> {
    let mut by_name: IndexMap<String, Vec<String>> = IndexMap::new();
    for row in rows {
        let schema = to_js_string(field(row, "resource_schema"));
        let table = to_js_string(field(row, "resource_name"));
        let qualified = if schema.is_empty() {
            table.clone()
        } else {
            format!("{schema}.{table}")
        };
        let resources = by_name.entry(format!("{schema}_{table}")).or_default();
        if !resources.contains(&qualified) {
            resources.push(qualified);
        }
    }
    by_name
        .into_iter()
        .filter(|(_, resources)| resources.len() > 1)
        .map(|(published_name, resources)| NameCollision {
            used: resources.last().cloned().unwrap_or_default(),
            published_name,
            resources,
        })
        .collect()
}

/// The redacted columns of resource `name`: a complex resource `top:sub`
/// renders its top resource's columns, so it inherits
/// `redactedFields[top] ∪ redactedFields["top:sub"]` (in that order, without
/// duplicates; Node `b0b8946`, P10). Without them a column redacted on the
/// top resource could be returned through the complex resource, and
/// OpenAPI generation crashed looking it up (this was PARITY P-250, a
/// deliberate divergence until Node fixed it).
fn redacted_for(redacted: &IndexMap<String, Vec<String>>, name: &str) -> Vec<String> {
    let top = name.split_once(':').map(|(top, _)| top).unwrap_or(name);
    let mut columns: Vec<String> = Vec::new();
    for column in redacted
        .get(top)
        .into_iter()
        .chain(redacted.get(name))
        .flatten()
    {
        if !columns.contains(column) {
            columns.push(column.clone());
        }
    }
    columns
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P10: the top resource's redactions come first, then the complex
    /// resource's own entry, without duplicates
    /// (`[...new Set([...redactedFields[top], ...redactedFields[name]])]`).
    #[test]
    fn complex_redactions_are_the_top_resources_then_their_own() {
        let redacted = IndexMap::from([
            ("t:s".to_owned(), vec!["b".to_owned(), "a".to_owned()]),
            ("t".to_owned(), vec!["a".to_owned(), "c".to_owned()]),
        ]);
        assert_eq!(redacted_for(&redacted, "t:s"), ["a", "c", "b"]);
        assert_eq!(redacted_for(&redacted, "t"), ["a", "c"]);
        assert!(redacted_for(&redacted, "other").is_empty());
    }

    fn row(schema: &str, table: &str) -> SurveyRow {
        IndexMap::from([
            ("resource_schema".to_owned(), JsValue::from(schema)),
            ("resource_name".to_owned(), JsValue::from(table)),
        ])
    }

    /// P16: `${schema}_${table}` names can collide; startup only warns
    #[test]
    fn reports_resources_published_under_the_same_name_and_which_is_used() {
        let collisions = resource_name_collisions(&[
            // one row per column: a resource appears many times
            row("a_b", "c"),
            row("a_b", "c"),
            row("public", "users"),
            row("a", "b_c"),
            row("a", "b_c"),
        ]);
        assert_eq!(
            collisions,
            [NameCollision {
                published_name: "a_b_c".into(),
                resources: vec!["a_b.c".into(), "a.b_c".into()],
                used: "a.b_c".into(),
            }]
        );
        assert_eq!(
            collisions[0].message(),
            "resource name collision: a_b.c and a.b_c are both published as \"a_b_c\". Queries go to a.b_c and the columns of all of them are merged. Rename one, or keep it out of the service with permissions."
        );
    }

    #[test]
    fn reports_no_collision_when_every_name_is_unique() {
        assert!(
            resource_name_collisions(&[
                row("public", "users"),
                row("public", "posts"),
                row("", "logs"), // sqlite: no schema
            ])
            .is_empty()
        );
    }
}
