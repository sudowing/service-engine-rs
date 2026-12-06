//! Port of `src/dialects/mysql.ts` (knex clients `mysql` and `mysql2`):
//! survey and version SQL (verbatim, P-220..P-224) and the Joi / GraphQL /
//! proto type maps (P-225).

use service_engine_core::config::Client;
use service_engine_core::constants::{
    BIT, GEOMETRY, GEOMETRYCOLLECTION, INT, INTEGER, JSON, JSONB, LINESTRING, MEDIUMINT,
    MULTILINESTRING, MULTIPOINT, MULTIPOLYGON, POINT, POLYGON, SMALLINT, SYMBOLS_GEO_LINE,
    SYMBOLS_GEO_POINT, SYMBOLS_GEO_POLYGON, TINYINT, YEAR,
};
use service_engine_core::dialect::{CompiledQuery, Dialect, KnexError};
use service_engine_core::query::Query;
use service_engine_core::validation::{Marker, Schema};

use crate::knex::{self, KnexOptions};

pub struct MysqlDialect {
    pub client: Client,
    pub options: KnexOptions,
}

const INTEGERS: [&str; 6] = [BIT, TINYINT, SMALLINT, MEDIUMINT, INT, INTEGER];
const GEOMETRIES: [&str; 8] = [
    GEOMETRY,
    POINT,
    LINESTRING,
    POLYGON,
    MULTIPOINT,
    MULTILINESTRING,
    MULTIPOLYGON,
    GEOMETRYCOLLECTION,
];

/// `joiBase(type)`
pub fn joi_base(t: &str) -> Schema {
    let geo = |m: &[Marker]| Schema::string().invalid(m.iter().copied());
    match t {
        t if INTEGERS.contains(&t) || t == YEAR => Schema::number().integer(),
        GEOMETRY | POLYGON | MULTIPOLYGON | GEOMETRYCOLLECTION => geo(&SYMBOLS_GEO_POLYGON),
        POINT | MULTIPOINT => geo(&SYMBOLS_GEO_POINT),
        LINESTRING | MULTILINESTRING => geo(&SYMBOLS_GEO_LINE),
        JSON | JSONB => Schema::string().invalid([Marker::Json]),
        _ => Schema::string(),
    }
}

/// `toSchemaScalar(type)`
pub fn to_schema_scalar(t: &str) -> &'static str {
    match t {
        t if INTEGERS.contains(&t) || t == YEAR => "Float",
        t if GEOMETRIES.contains(&t) => "JSONB",
        JSON | JSONB => "JSONB",
        _ => "String",
    }
}

/// `toProtoScalar(type)`
pub fn to_proto_scalar(t: &str) -> &'static str {
    match t {
        t if INTEGERS.contains(&t) || t == YEAR => "uint32",
        t if GEOMETRIES.contains(&t) => "google.protobuf.Struct",
        // Value, not Struct: a JSON column may hold an array or a scalar (P11)
        JSON | JSONB => "google.protobuf.Value",
        _ => "string",
    }
}

/// `dbSurveyQuery` with `${migrationTable}` interpolated verbatim.
pub fn survey_query(migration_table: &str) -> String {
    format!(
        r#"
  SELECT
    detail.TABLE_SCHEMA resource_schema,
    case
      when main.TABLE_TYPE = 'VIEW' then 'view'
      else 'table'
    end resource_type,
    detail.TABLE_NAME resource_name,
    detail.ordinal_position resource_column_id,
    detail.column_name resource_column_name,
    case
      when detail.is_nullable = 'NO' then True
      else False
    end notnull,
    detail.data_type "type",
    case
      stats.index_name
      when 'PRIMARY' then 1
      else 0
    end as primarykey,
    case
      stats.non_unique
      when 1 then 0
      else 1
    end as uniquekey
  FROM
    information_schema.tables main
  JOIN (
    select
      col.TABLE_SCHEMA,
      col.TABLE_NAME,
      col.ordinal_position,
      col.column_name,
      col.data_type,
      case
        when col.character_maximum_length is not null then col.character_maximum_length
        else col.numeric_precision
      end as max_length,
      col.is_nullable
    from
      information_schema.columns col
    where
      col.table_schema not in ('sys',
      'information_schema',
      'mysql',
      'performance_schema')
    order by
      col.table_schema,
      col.table_name,
      col.ordinal_position
    ) detail
      on
      main.TABLE_SCHEMA = detail.TABLE_SCHEMA
      and
      main.TABLE_NAME = detail.TABLE_NAME
  LEFT JOIN information_schema.statistics stats
      on
      detail.TABLE_SCHEMA = stats.index_schema
      and
      detail.TABLE_NAME = stats.table_name
      and
      detail.column_name = stats.column_name
  WHERE
    main.table_schema not in (
      'sys',
      'performance_schema',
      'information_schema',
      'mysql'
    )
    and
    detail.TABLE_NAME not in ('{migration_table}', '{migration_table}_lock')
  ORDER BY
    detail.TABLE_SCHEMA,
    detail.TABLE_NAME,
    detail.column_name;
    "#
    )
}

/// `versionQuery`
pub const VERSION_QUERY: &str = "select version() as db_version;";

impl Dialect for MysqlDialect {
    fn client(&self) -> Client {
        self.client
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
    fn to_schema_scalar(&self, db_type: &str) -> &'static str {
        to_schema_scalar(db_type)
    }
    fn to_proto_scalar(&self, db_type: &str) -> &'static str {
        to_proto_scalar(db_type)
    }
    fn compile(&self, query: &Query) -> Result<CompiledQuery, KnexError> {
        knex::to_sql(self.client, self.options, query)
    }
    fn to_sql_string(&self, query: &Query) -> Result<String, KnexError> {
        knex::to_string(self.client, self.options, query)
    }
}

#[cfg(test)]
mod tests;
