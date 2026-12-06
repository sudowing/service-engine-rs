//! Port of `src/dialects/mssql.ts` (knex client `mssql`): survey and
//! version SQL (verbatim, P-220..P-224) and the Joi / GraphQL / proto type
//! maps (P-225).

use service_engine_core::config::Client;
use service_engine_core::dialect::{CompiledQuery, Dialect, KnexError};
use service_engine_core::query::Query;
use service_engine_core::validation::Schema;

use crate::knex::{self, KnexOptions};

pub struct MssqlDialect {
    pub options: KnexOptions,
}

/// `joiBase(type)`
pub fn joi_base(t: &str) -> Schema {
    match t {
        "bit" | "smallint" | "int" | "tinyint" => Schema::number().integer(),
        "real" => Schema::number(),
        _ => Schema::string(),
    }
}

/// `toSchemaScalar(type)`
pub fn to_schema_scalar(t: &str) -> &'static str {
    match t {
        "bit" | "smallint" | "int" | "tinyint" | "real" => "Float",
        _ => "String",
    }
}

/// `toProtoScalar(type)`
pub fn to_proto_scalar(t: &str) -> &'static str {
    match t {
        "bit" | "smallint" | "int" | "tinyint" => "uint32",
        _ => "string",
    }
}

/// `dbSurveyQuery` with `${migrationTable}` interpolated verbatim.
/// (The MSSQL survey does not use the migration table.)
pub fn survey_query(_migration_table: &str) -> String {
    String::from(
        r#"
        with keys as (
            SELECT
                main.TABLE_CATALOG
                ,main.TABLE_SCHEMA
                ,main.TABLE_NAME
                ,main.COLUMN_NAME
                ,detail.CONSTRAINT_TYPE
            FROM
                INFORMATION_SCHEMA.CONSTRAINT_COLUMN_USAGE main
            JOIN
                INFORMATION_SCHEMA.TABLE_CONSTRAINTS detail
                    on
                        main.TABLE_CATALOG = detail.TABLE_CATALOG
                        and
                        main.TABLE_SCHEMA = detail.TABLE_SCHEMA
                        and
                        main.TABLE_NAME = detail.TABLE_NAME
                        and
                        main.CONSTRAINT_NAME = detail.CONSTRAINT_NAME
            where
                detail.CONSTRAINT_TYPE in ('PRIMARY KEY', 'UNIQUE')
        ),
        survey as (
            SELECT
                detail.TABLE_CATALOG,
                detail.TABLE_SCHEMA resource_schema,
                case
                when main.TABLE_TYPE = 'VIEW' then 'view'
                else 'table'
                end resource_type,
                detail.TABLE_NAME resource_name,
                detail.ordinal_position resource_column_id,
                detail.column_name resource_column_name,
                case
                when detail.is_nullable = 'NO' then 1
                else 0
                end notnull,
                detail.data_type "type"
            FROM
                information_schema.tables main
            JOIN (
                select
                col.TABLE_CATALOG,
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
                col.table_schema not in (
                    'sys',
                    'information_schema'
                )
                ) detail
                on
                main.TABLE_SCHEMA = detail.TABLE_SCHEMA
                and
                main.TABLE_NAME = detail.TABLE_NAME
            WHERE
                main.table_schema not in (
                'sys',
                'information_schema'
                )
        )
        select
            survey.resource_schema
            ,survey.resource_type
            ,survey.resource_name
            ,survey.resource_column_id
            ,survey.resource_column_name
            ,survey.notnull
            ,survey.type
            ,case
            when keys.CONSTRAINT_TYPE = 'PRIMARY KEY' then 1
            else 0
            end primarykey
            ,case
            when keys.CONSTRAINT_TYPE = 'UNIQUE' then 1
            else 0
            end uniquekey
        from
            survey
        left join keys
            on
                keys.TABLE_CATALOG = survey.TABLE_CATALOG
                and
                keys.TABLE_SCHEMA = survey.resource_schema
                and
                keys.TABLE_NAME = survey.resource_name
                and
                keys.COLUMN_NAME = survey.resource_column_name
        order by
            survey.resource_schema
            ,survey.resource_type
            ,survey.resource_name
            ,survey.resource_column_id
        ;
    "#,
    )
}

/// `versionQuery`
pub const VERSION_QUERY: &str = "select @@version as db_version;";

impl Dialect for MssqlDialect {
    fn client(&self) -> Client {
        Client::Mssql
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
        knex::to_sql(Client::Mssql, self.options, query)
    }
    fn to_sql_string(&self, query: &Query) -> Result<String, KnexError> {
        knex::to_string(Client::Mssql, self.options, query)
    }
}

#[cfg(test)]
mod tests;
