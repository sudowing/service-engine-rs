//! Port of `src/dialects/postgres.ts` (knex client `pg`): survey, version
//! and PostGIS `geometry_columns` SQL (verbatim, P-220..P-224), and the
//! Joi / GraphQL / proto type maps (P-225). Pinned by
//! `parity/fixtures/type-maps.json` (from `dialects.spec.ts`) and by the
//! recorded validators in `parity/fixtures/validation.json`.

use service_engine_core::config::Client;
use service_engine_core::constants::{
    REGEX_CHAR, SYMBOLS_GEO_BOX, SYMBOLS_GEO_CIRCLE, SYMBOLS_GEO_LINE, SYMBOLS_GEO_LSEG,
    SYMBOLS_GEO_PATH, SYMBOLS_GEO_POINT, SYMBOLS_GEO_POLYGON,
};
use service_engine_core::dialect::{CompiledQuery, Dialect, KnexError};
use service_engine_core::query::Query;
use service_engine_core::validation::{Marker, Schema};

use crate::knex::{self, KnexOptions};

pub struct PostgresDialect {
    pub options: KnexOptions,
}

const GEO_PREFIXES: [&str; 9] = [
    "geometry(Point",
    "geometry(Line",
    "geometry(MultiLineString",
    "geometry(Lseg",
    "geometry(Box",
    "geometry(Path",
    "geometry(Polygon",
    "geometry(MultiPolygon",
    "geometry(Circle",
];

fn has_geo_prefix(t: &str) -> bool {
    GEO_PREFIXES.iter().any(|p| t.starts_with(p))
}

/// `joiGeoTypeByPrefix`
fn joi_geo_type_by_prefix(t: &str) -> Option<Schema> {
    let markers: &[Marker] = if t.starts_with("geometry(Point") {
        &SYMBOLS_GEO_POINT
    } else if t.starts_with("geometry(Line") || t.starts_with("geometry(MultiLineString") {
        &SYMBOLS_GEO_LINE
    } else if t.starts_with("geometry(Lseg") {
        &SYMBOLS_GEO_LSEG
    } else if t.starts_with("geometry(Box") {
        &SYMBOLS_GEO_BOX
    } else if t.starts_with("geometry(Path") {
        &SYMBOLS_GEO_PATH
    } else if t.starts_with("geometry(Polygon") || t.starts_with("geometry(MultiPolygon") {
        &SYMBOLS_GEO_POLYGON
    } else if t.starts_with("geometry(Circle") {
        &SYMBOLS_GEO_CIRCLE
    } else {
        return None;
    };
    Some(Schema::string().invalid(markers.iter().copied()))
}

/// `joiBase(type)`
pub fn joi_base(t: &str) -> Schema {
    let string = Schema::string;
    let int = || Schema::number().integer();
    let geo = |m: &[Marker]| Schema::string().invalid(m.iter().copied());
    match t {
        "smallint" | "integer" => int(),
        // strings: arbitrary precision that cannot be JSON numbers
        "bigint" | "decimal" | "numeric" | "real" | "double precision" => string(),
        "smallserial" | "serial" => int(),
        "bigserial" => string(),
        "int2" | "int4" => int(),
        // bigint's internal name: same as bigint (P17)
        "int8" => string(),
        "money" => string(),
        "character varying" | "text" | "\"char\"" | "name" => string(),
        "bytea" => string(),
        "timestamp without time zone" | "date" | "interval" => string(),
        "boolean" => Schema::boolean(),
        "point" | "geometry(Point)" => geo(&SYMBOLS_GEO_POINT),
        "line" | "geometry(Line)" | "geometry(MultiLineString)" => geo(&SYMBOLS_GEO_LINE),
        "lseg" | "geometry(Lseg)" => geo(&SYMBOLS_GEO_LSEG),
        "box" | "geometry(Box)" => geo(&SYMBOLS_GEO_BOX),
        "path" | "geometry(Path)" => geo(&SYMBOLS_GEO_PATH),
        "polygon" | "geometry" | "geometry(Polygon)" | "geometry(MultiPolygon)" => {
            geo(&SYMBOLS_GEO_POLYGON)
        }
        "circle" | "geometry(Circle)" => geo(&SYMBOLS_GEO_CIRCLE),
        "cidr" | "inet" | "macaddr" => string(),
        "uuid" => string(),
        "xml" => string(),
        "json" | "jsonb" | "jsonpath" => string().invalid([Marker::Json]),
        "int4range" | "int8range" => string(),
        "numrange" | "* float" => Schema::number(),
        "tsrange" | "tstzrange" | "daterange" => string(),
        "oid" => int(),
        "regproc" | "regprocedure" | "regoper" | "regoperator" | "regclass" | "regtype"
        | "regrole" | "regnamespace" | "regconfig" | "regdictionary" => string(),
        "pg_lsn" => string(),
        _ => {
            if let Some(c) = REGEX_CHAR.captures(t) {
                let len: f64 = c["len"].parse().unwrap_or(f64::NAN);
                return string().max(len as usize);
            }
            joi_geo_type_by_prefix(t).unwrap_or_else(string)
        }
    }
}

/// `toSchemaScalar(type)`
pub fn to_schema_scalar(t: &str) -> &'static str {
    match t {
        "smallint" | "integer" => "Float",
        // String: a bigint is exact only as text. As Float it lost precision
        // past 2^53 (9007199254740993 came back as ...992), and keys sent as
        // numbers failed the string validator, so read / update / delete by a
        // bigint key failed (P17)
        "bigint" => "String",
        "decimal" | "numeric" | "real" | "double precision" => "String",
        "smallserial" | "serial" => "Float",
        "bigserial" => "String",
        "int2" | "int4" => "Float",
        // bigint's internal name: same as bigint
        "int8" => "String",
        "money" => "String",
        "character varying" | "text" | "\"char\"" | "name" => "String",
        "bytea" => "String",
        "timestamp without time zone" | "date" | "interval" => "String",
        "boolean" => "Boolean",
        "point"
        | "geometry(Point)"
        | "line"
        | "geometry(Line)"
        | "geometry(MultiLineString)"
        | "lseg"
        | "geometry(Lseg)"
        | "box"
        | "geometry(Box)"
        | "path"
        | "geometry(Path)"
        | "polygon"
        | "geometry"
        | "geometry(Polygon)"
        | "geometry(MultiPolygon)"
        | "circle"
        | "geometry(Circle)" => "JSONB",
        "cidr" | "inet" | "macaddr" => "String",
        "uuid" | "string" => "String",
        "xml" => "String",
        "json" | "jsonb" | "jsonpath" => "String",
        // range values are text ("[1,10)"), which a Float can't represent
        "int4range" | "int8range" => "String",
        "numrange" | "* float" => "Float",
        "tsrange" | "tstzrange" | "daterange" => "String",
        "oid" => "Float",
        "regproc" | "regprocedure" | "regoper" | "regoperator" | "regclass" | "regtype"
        | "regrole" | "regnamespace" | "regconfig" | "regdictionary" => "String",
        "pg_lsn" => "String",
        other if has_geo_prefix(other) => "JSONB",
        _ => "String",
    }
}

/// `toProtoScalar(type)`
pub fn to_proto_scalar(t: &str) -> &'static str {
    match t {
        "smallint" | "integer" => "uint32",
        "bigint" | "decimal" | "numeric" | "real" | "double precision" => "string",
        "smallserial" | "serial" => "uint32",
        "bigserial" => "uint64",
        "int2" | "int4" => "sint32",
        // bigint's internal name: same as bigint (sint32 overflowed)
        "int8" => "string",
        "money" => "string",
        "character varying" | "text" | "\"char\"" | "name" => "string",
        "bytea" => "string",
        "timestamp without time zone" | "date" | "interval" => "string",
        "boolean" => "bool",
        "point"
        | "geometry(Point)"
        | "line"
        | "geometry(Line)"
        | "geometry(MultiLineString)"
        | "lseg"
        | "geometry(Lseg)"
        | "box"
        | "geometry(Box)"
        | "path"
        | "geometry(Path)"
        | "polygon"
        | "geometry"
        | "geometry(Polygon)"
        | "geometry(MultiPolygon)"
        | "circle"
        | "geometry(Circle)" => "google.protobuf.Struct",
        "cidr" | "inet" | "macaddr" => "string",
        "uuid" => "string",
        "xml" => "string",
        // Value, not Struct: a JSON column may hold an array or a scalar,
        // which a Struct (an object) can't carry (P11)
        "json" | "jsonb" | "jsonpath" => "google.protobuf.Value",
        "int4range" | "int8range" => "string",
        "numrange" | "* float" => "double",
        "tsrange" | "tstzrange" | "daterange" => "string",
        "oid" => "uint32",
        "regproc" | "regprocedure" | "regoper" | "regoperator" | "regclass" | "regtype"
        | "regrole" | "regnamespace" | "regconfig" | "regdictionary" => "string",
        "pg_lsn" => "string",
        other if has_geo_prefix(other) => "google.protobuf.Struct",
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

/// `dbGeometryColumns`
pub const GEOMETRY_COLUMNS_QUERY: &str = r#"
    select
      f_table_schema resource_schema,
      f_table_name resource_name,
      f_geometry_column resource_column_name,
      srid,
      "type"
    FROM geometry_columns;
  "#;

/// `versionQuery`
pub const VERSION_QUERY: &str = "select version() as db_version;";

impl Dialect for PostgresDialect {
    fn client(&self) -> Client {
        Client::Pg
    }
    fn survey_query(&self, migration_table: &str) -> String {
        survey_query(migration_table)
    }
    fn version_query(&self) -> &'static str {
        VERSION_QUERY
    }
    fn geometry_columns_query(&self) -> Option<&'static str> {
        Some(GEOMETRY_COLUMNS_QUERY)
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
        knex::to_sql(Client::Pg, self.options, query)
    }
    fn to_sql_string(&self, query: &Query) -> Result<String, KnexError> {
        knex::to_string(Client::Pg, self.options, query)
    }
}

#[cfg(test)]
mod tests;
