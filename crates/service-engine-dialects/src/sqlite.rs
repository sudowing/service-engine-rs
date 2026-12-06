//! Port of `src/dialects/sqlite3.ts` (knex client `sqlite3`): survey and
//! version SQL (verbatim, P-220..P-224) and the Joi / GraphQL / proto type
//! maps (P-225).

use service_engine_core::config::Client;
use service_engine_core::constants::REGEX_CHAR;
use service_engine_core::dialect::{CompiledQuery, Dialect, KnexError};
use service_engine_core::query::Query;
use service_engine_core::validation::Schema;
use service_engine_core::value::JsValue;

use crate::knex::{self, KnexOptions};

pub struct SqliteDialect {
    pub options: KnexOptions,
}

const INTEGERS: [&str; 9] = [
    "int",
    "integer",
    "tinyint",
    "smallint",
    "mediumint",
    "bigint",
    "unsigned big int",
    "int2",
    "int8",
];
const REALS: [&str; 4] = ["real", "double", "double precision", "float"];

/// `joiBase(type)`
pub fn joi_base(t: &str) -> Schema {
    joi_base_for(t, None)
}

/// `joiBase(type, resourceType)`. SQLite reports no declared type for an
/// expression column in a view (`count(id) as n`); validated as a string, a
/// filter compared `n >= '2'`, never true (P29). In views (read-only on
/// SQLite) canonical numbers (`"2"`, `"-1"`, `"2.5"`) become numbers; anything
/// else (`"007"`, `"abc"`) stays a string. The type stays `string`.
pub fn joi_base_for(t: &str, resource_type: Option<&str>) -> Schema {
    match t {
        t if INTEGERS.contains(&t) => Schema::number().integer(),
        "" if resource_type == Some("view") => Schema::string().canonical_numbers(),
        "text" | "clob" | "blob" | "" => Schema::string(),
        t if REALS.contains(&t) => Schema::number(),
        // stored as 0/1; 1/0/"1"/"0" are accepted too
        "boolean" => Schema::boolean()
            .truthy([JsValue::Number(1.0), JsValue::from("1")])
            .falsy([JsValue::Number(0.0), JsValue::from("0")]),
        "numeric" | "date" | "datetime" => Schema::number(),
        _ => {
            if let Some(c) = REGEX_CHAR.captures(t) {
                let len: f64 = c["len"].parse().unwrap_or(f64::NAN);
                return Schema::string().max(len as usize);
            }
            if t.starts_with("decimal") {
                return Schema::number();
            }
            Schema::string()
        }
    }
}

/// `toSchemaScalar(type)`
pub fn to_schema_scalar(t: &str) -> &'static str {
    match t {
        t if INTEGERS.contains(&t) => "Float",
        "text" | "clob" | "blob" | "" => "String",
        t if REALS.contains(&t) => "Float",
        "boolean" => "Boolean",
        "numeric" | "date" | "datetime" => "Float",
        t if t.starts_with("decimal") => "Float",
        _ => "String",
    }
}

/// `toProtoScalar(type)`
pub fn to_proto_scalar(t: &str) -> &'static str {
    match t {
        t if INTEGERS.contains(&t) => "uint32",
        "text" | "clob" | "blob" | "" => "string",
        t if REALS.contains(&t) => "uint32",
        "boolean" => "bool",
        "numeric" | "date" | "datetime" => "uint32",
        t if t.starts_with("decimal") => "uint32",
        _ => "string",
    }
}

/// `dbSurveyQuery` with `${migrationTable}` interpolated verbatim.
pub fn survey_query(migration_table: &str) -> String {
    format!(
        r#"
    SELECT
        '' resource_schema,
        m.type resource_type,
        m.name resource_name,
        p.cid resource_column_id,
        p.name resource_column_name,
        p."notnull" "notnull",
        lower(p.type) type,
        p.pk primarykey,
        CASE unique_idx.origin
            WHEN 'u'
                THEN 1
            ELSE 0
        END uniquekey
      FROM
        sqlite_master AS m
      JOIN
        pragma_table_info(m.name) AS p
      left join (
      SELECT
        m.name resource_name,
        ii.name resource_column_name,
        il."unique" uniquekey,
        il.origin
      FROM
        sqlite_master AS m,
        pragma_index_list(m.name) AS il,
        pragma_index_info(il.name) AS ii
      WHERE
        m.type = 'table'
        and il.origin = 'u'
        and il."unique" = 1
    ) unique_idx
      on
          m.name = unique_idx.resource_name
          and
          p.name =unique_idx.resource_column_name
      where
        m.type in ('table', 'view')
        and m.name not in ('{migration_table}', '{migration_table}_lock')
      ORDER BY
        m.name,
        p.name;
    "#
    )
}

/// `versionQuery`
pub const VERSION_QUERY: &str = "select sqlite_version() as db_version;";

impl Dialect for SqliteDialect {
    fn client(&self) -> Client {
        Client::Sqlite3
    }
    fn survey_query(&self, migration_table: &str) -> String {
        survey_query(migration_table)
    }
    fn version_query(&self) -> &'static str {
        VERSION_QUERY
    }
    fn geometry_columns_query(&self) -> Option<&'static str> {
        None
    }
    fn joi_base(&self, db_type: &str) -> Schema {
        joi_base(db_type)
    }
    fn joi_base_for(&self, db_type: &str, resource_type: &str) -> Schema {
        joi_base_for(db_type, Some(resource_type))
    }
    fn to_schema_scalar(&self, db_type: &str) -> &'static str {
        to_schema_scalar(db_type)
    }
    fn to_proto_scalar(&self, db_type: &str) -> &'static str {
        to_proto_scalar(db_type)
    }
    fn compile(&self, query: &Query) -> Result<CompiledQuery, KnexError> {
        knex::to_sql(Client::Sqlite3, self.options, query)
    }
    fn to_sql_string(&self, query: &Query) -> Result<String, KnexError> {
        knex::to_string(Client::Sqlite3, self.options, query)
    }
}

#[cfg(test)]
mod tests;
