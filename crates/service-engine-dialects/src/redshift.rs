//! Port of `src/dialects/redshift.ts` (knex client `redshift`): survey and
//! version SQL (verbatim, P-220..P-224) and the Joi / GraphQL / proto type
//! maps (P-225). Redshift speaks the Postgres protocol (node-pg), and knex's
//! Redshift compiler is the Postgres one without `returning`. No PostGIS
//! survey (`dbGeometryColumns` is undefined, P-035).

use service_engine_core::config::Client;
use service_engine_core::dialect::{CompiledQuery, Dialect, KnexError};
use service_engine_core::query::Query;
use service_engine_core::validation::Schema;

use crate::knex::{self, KnexOptions};

pub struct RedshiftDialect {
    pub options: KnexOptions,
}

/// `joiBase(type)`
pub fn joi_base(t: &str) -> Schema {
    match t {
        "smallint" | "int2" | "integer" | "int" | "int4" => Schema::number().integer(),
        "bigint" | "int8" | "decimal" | "numeric" => Schema::string(),
        "real" => Schema::number(),
        "float4" | "double precision" | "float8" | "float" => Schema::string(),
        "boolean" | "bool" => Schema::boolean(),
        _ => Schema::string(),
    }
}

/// `toSchemaScalar(type)`
pub fn to_schema_scalar(t: &str) -> &'static str {
    match t {
        "smallint" | "int2" | "integer" | "int" | "int4" => "Float",
        "bigint" | "int8" | "decimal" | "numeric" => "String",
        "real" => "Float",
        "float4" | "double precision" | "float8" | "float" => "String",
        "boolean" | "bool" => "Boolean",
        _ => "String",
    }
}

/// `toProtoScalar(type)`
pub fn to_proto_scalar(t: &str) -> &'static str {
    match t {
        "smallint" | "int2" | "integer" | "int" | "int4" => "uint32",
        "bigint" | "int8" | "decimal" | "numeric" => "string",
        "real" => "string",
        "float4" | "double precision" | "float8" | "float" => "string",
        "boolean" | "bool" => "bool",
        _ => "string",
    }
}

/// `dbSurveyQuery` with `${migrationTable}` interpolated verbatim.
pub fn survey_query(migration_table: &str) -> String {
    format!(
        r#"
        select distinct
        resource_schema,
        resource_type,
        resource_name,
        resource_column_id,
        resource_column_name,
        "notnull",
        "type",
        case
            when primarykey >0 then true
            else false
        end as primarykey,
        case
            when uniquekey >0 then true
            else false
        end as uniquekey
        from
        (
        select
            "oid",
            resource_schema,
            resource_type,
            resource_name,
            resource_column_id,
            resource_column_name,
            "notnull",
            "type",
            max(primarykey) primarykey,
            max(uniquekey) uniquekey
        from
            (
            select
                c.oid oid,
                s.nspname resource_schema,
                case
                when c.relkind = 'r' then 'table'
                when c.relkind = 'p' then 'partition'
                when c.relkind = 'v' then 'view'
                when c.relkind = 'm' then 'materialized view'
                else 'unknown'
                end as resource_type,
                c.relname as resource_name,
                a.attnum as resource_column_id,
                a.attname as resource_column_name,
                a.attnotnull as notnull,
                pg_catalog.format_type(a.atttypid, a.atttypmod) as type,
                case
                when p.contype = 'p' then 1
                else 0
                end as primarykey,
                case
                when p.contype = 'u' then 1
                else 0
                end as uniquekey
            from
                pg_attribute a
            join pg_class c on
                c.oid = a.attrelid
            join pg_namespace s on
                c.relnamespace = s.oid
            left join pg_attrdef d on
                d.adrelid = c.oid
                and d.adnum = a.attnum
            left join pg_namespace n on
                n.oid = c.relnamespace
            left join pg_constraint p on
                p.conrelid = c.oid
                and a.attnum = any (p.conkey)
            where
                c.relkind in ('r', 'p', 'v', 'm') -- tables, views, materialized views
                and a.attnum > 0
                and not a.attisdropped
                and s.nspname not in ('information_schema', 'pg_catalog')
                and c.relname not in ('knex_migrations', 'knex_migrations_lock')
                and c.relname not in ('{migration_table}', '{migration_table}_lock')
            ) main
        group by
            "oid",
            resource_schema,
            resource_type,
            resource_name,
            resource_column_id,
            resource_column_name,
            "notnull",
            "type"
            ) base
        order by
        resource_schema,
        resource_name,
        resource_column_name;
  "#
    )
}

/// `versionQuery`
pub const VERSION_QUERY: &str = "select version() as db_version;";

impl Dialect for RedshiftDialect {
    fn client(&self) -> Client {
        Client::Redshift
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
        knex::to_sql(Client::Redshift, self.options, query)
    }
    fn to_sql_string(&self, query: &Query) -> Result<String, KnexError> {
        knex::to_string(Client::Redshift, self.options, query)
    }
}

#[cfg(test)]
mod tests;
