//! `src/database.ts`: builds the knex statements for search, create, read,
//! update, delete, complex-resource aggregation and counts, as
//! [`crate::query`] data (PARITY §7). The SQL text comes from the dialect's
//! knex-compatible compiler. knex-postgis (`st.intersects`,
//! `st.makeEnvelope`, `st.geomFromText`) is ported in [`postgis`].
//!
//! Errors: `Err` from a builder is what Node throws while building (an
//! offset below zero, an unkeyed write, the removed soft delete). Errors
//! knex raises while running the `where` callback (geo searches on fields
//! without `geoFields`, invalid numbers) surface when the query is compiled,
//! as in Node. Pinned by `parity/fixtures/sql-snapshots.json`
//! (`parity/tools/gen-sql-snapshots.mjs`).

use indexmap::IndexMap;

use crate::config::Client;
use crate::constants::ORDERBY;
use crate::constants::{
    METERS_PER_DEGREE_LATITUDE_MIN, METERS_PER_DEGREE_LONGITUDE_EQUATOR, REFUSED_UNKEYED_WRITE,
    SOFT_DELETE_REMOVED, SRID_WGS84, basic_query_operation,
};
use crate::context::{Context, context_columns};
use crate::js::{
    JsThrow, get_property, lodash_is_empty, object_entries, parse_float, parse_int, to_number,
    truthy,
};
use crate::query::{
    ColumnItem, ColumnsStatement, Delete, Insert, OrderItem, Query, Raw, RawBinding, Select,
    TableExpr, Update, Where,
};
use crate::resource::{GeoField, SchemaResource};
use crate::search::SearchComponent;
use crate::value::JsValue;

pub mod postgis;

/// `sqlSchemaResource`: `schema.name`, or `name` when the schema is empty
/// (sqlite).
pub fn sql_schema_resource(resource: &SchemaResource) -> String {
    if resource.resource_schema.is_empty() {
        resource.resource_name.clone()
    } else {
        format!("{}.{}", resource.resource_schema, resource.resource_name)
    }
}

/// A complex resource's `aggregationFn` (`aggregationFnBuilder(db)
/// (calculatedFields, groupBy)`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Aggregation {
    pub calculated_fields: IndexMap<String, String>,
    pub group_by: Option<Vec<String>>,
}

/// The arguments of `toSearchQuery`.
#[derive(Clone)]
pub struct SearchArgs<'a> {
    /// `db.client.config.client`
    pub client: Client,
    pub components: &'a [SearchComponent],
    pub context: &'a Context,
    pub schema_resource: &'a SchemaResource,
    /// `subqueryOptions.subquery`: the subresource's search
    pub subquery: Option<Query>,
    /// `subqueryOptions.aggregationFn`
    pub aggregation: Option<&'a Aggregation>,
    /// `geoFields` (`undefined` off Postgres)
    pub geo_fields: Option<&'a IndexMap<String, GeoField>>,
    /// `keyFields`: the primary key columns, the default page order where
    /// a dialect needs one (P27)
    pub key_fields: &'a [String],
}

fn ctx<'a>(context: &'a Context, key: &str) -> &'a JsValue {
    context.get(key).unwrap_or(&JsValue::Undefined)
}

/// `select(fields)`: no statement for a falsy argument (except `0`).
fn select_statement(fields: &JsValue) -> Option<ColumnsStatement> {
    let absent = !truthy(fields) && !matches!(fields, JsValue::Number(n) if *n == 0.0);
    (!absent).then(|| ColumnsStatement::Columns {
        distinct: false,
        value: normalize_arr(fields),
    })
}

/// knex `normalizeArr`: an array argument, else the argument in an array.
fn normalize_arr(v: &JsValue) -> Vec<ColumnItem> {
    match v {
        JsValue::Array(items) => items.iter().cloned().map(ColumnItem::Value).collect(),
        other => vec![ColumnItem::Value(other.clone())],
    }
}

/// `db.distinct(fields)` or `db.select(fields)`.
fn lookup(context: &Context) -> Vec<ColumnsStatement> {
    let fields = ctx(context, "fields");
    if truthy(ctx(context, "distinct")) {
        vec![ColumnsStatement::Columns {
            distinct: true,
            value: normalize_arr(fields),
        }]
    } else {
        select_statement(fields).into_iter().collect()
    }
}

/// `geoFields[field].srid`.
fn srid(geo_fields: Option<&IndexMap<String, GeoField>>, field: &str) -> Result<JsValue, JsThrow> {
    let Some(fields) = geo_fields else {
        return Err(JsThrow::cannot_read(&JsValue::Undefined, field));
    };
    match fields.get(field) {
        Some(geo) => Ok(geo.srid.clone()),
        None => Err(JsThrow::cannot_read(&JsValue::Undefined, "srid")),
    }
}

/// `radiusSearch(sql, field, srid, long, lat, meters)`: meters measured
/// with `geography` (P-127).
pub fn radius_search(field: &str, srid: &JsValue, long: f64, lat: f64, meters: f64) -> Vec<Where> {
    let point = "ST_SetSRID(ST_MakePoint(?, ?), ?)";
    let v = |x: f64| RawBinding::Value(JsValue::Number(x));
    let bindings = |last: f64| {
        vec![
            RawBinding::Value(JsValue::from(field)),
            v(long),
            v(lat),
            RawBinding::Value(srid.clone()),
            v(last),
        ]
    };
    let raw = |sql: String, b| Where::Raw {
        raw: Raw::with_bindings(sql, b),
        not: false,
    };
    let srid_number = to_number(srid);
    if srid_number == SRID_WGS84 as f64 {
        let cos_lat = (lat * std::f64::consts::PI / 180.0).cos().max(1e-6);
        let degrees = 1.01
            * (meters / METERS_PER_DEGREE_LATITUDE_MIN)
                .max(meters / (METERS_PER_DEGREE_LONGITUDE_EQUATOR * cos_lat));
        vec![
            raw(format!("?? && ST_Expand({point}, ?)"), bindings(degrees)),
            raw(
                format!("ST_DWithin(??::geography, ({point})::geography, ?)"),
                bindings(meters),
            ),
        ]
    } else if srid_number > 0.0 {
        vec![raw(
            format!(
                "ST_DWithin(ST_Transform(??, {SRID_WGS84})::geography, ST_Transform({point}, {SRID_WGS84})::geography, ?)"
            ),
            bindings(meters),
        )]
    } else {
        vec![raw(format!("ST_DWithin(??, {point}, ?)"), bindings(meters))]
    }
}

/// The `where` callback of `toSearchQuery`, run over the components.
fn search_wheres(
    components: &[SearchComponent],
    geo_fields: Option<&IndexMap<String, GeoField>>,
) -> Result<Vec<Where>, JsThrow> {
    let mut out = Vec::new();
    for SearchComponent {
        field,
        operation,
        value,
        ..
    } in components
    {
        let field_value = JsValue::from(field.as_str());
        let at = |i: usize| get_property(value, &i.to_string());
        if let Some(op) = basic_query_operation(operation) {
            out.push(Where::Basic {
                column: field_value,
                operator: op.to_owned(),
                value: value.clone(),
                not: false,
            });
            continue;
        }
        match operation.as_str() {
            "range" | "not_range" => out.push(Where::Between {
                column: field_value,
                values: vec![at(0)?, at(1)?],
                not: operation == "not_range",
            }),
            "in" | "not_in" => {
                let not = operation == "not_in";
                match value {
                    // whereIn([]) -> where(false) / whereNotIn([]) -> where(true)
                    JsValue::Array(items) if items.is_empty() => out.push(Where::Basic {
                        column: JsValue::Number(1.0),
                        operator: "=".to_owned(),
                        value: JsValue::Number(if not { 1.0 } else { 0.0 }),
                        not: false,
                    }),
                    _ => out.push(Where::In {
                        column: JsValue::Array(vec![field_value]),
                        values: value.clone(),
                        not,
                    }),
                }
            }
            "null" => out.push(Where::Null {
                column: field_value,
                not: false,
            }),
            "not_null" => out.push(Where::Null {
                column: field_value,
                not: true,
            }),
            "geo_bbox" => {
                let numbers = map_array(value, |v| JsValue::Number(parse_float(v)))?;
                let get = |i: usize| numbers.get(i).cloned().unwrap_or_default();
                let srid = srid(geo_fields, field)?;
                let envelope = postgis::make_envelope(&get(0), &get(1), &get(2), &get(3), &srid)?;
                out.push(Where::Raw {
                    raw: postgis::intersects(&field_value, RawBinding::Raw(envelope)),
                    not: false,
                });
            }
            "geo_radius" => {
                let numbers = map_array(value, |v| JsValue::Number(to_number(v)))?;
                let n = |i: usize| match numbers.get(i) {
                    Some(JsValue::Number(x)) => *x,
                    _ => f64::NAN,
                };
                let srid = srid(geo_fields, field)?;
                out.extend(radius_search(field, &srid, n(0), n(1), n(2)));
            }
            "geo_polygon" => {
                let srid = srid(geo_fields, field)?;
                let geom = postgis::geom_from_text(value, &srid)?;
                out.push(Where::Raw {
                    raw: postgis::intersects(&field_value, RawBinding::Raw(geom)),
                    not: false,
                });
            }
            _ => {}
        }
    }
    Ok(out)
}

/// `value.map(f)` (a TypeError unless `value` is an array).
fn map_array(value: &JsValue, f: impl Fn(&JsValue) -> JsValue) -> Result<Vec<JsValue>, JsThrow> {
    match value {
        JsValue::Array(items) => Ok(items.iter().map(f).collect()),
        other => Err(JsThrow::bad_call(other, "value", "map")),
    }
}

/// `.orderBy(context.orderBy || [])`.
fn order_items(order_by: &JsValue) -> Vec<OrderItem> {
    match order_by {
        JsValue::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                JsValue::Object(_) | JsValue::Array(_) => Some(OrderItem {
                    column: get_property(item, "column").unwrap_or_default(),
                    direction: get_property(item, "order").unwrap_or_default(),
                }),
                JsValue::String(_) | JsValue::Number(_) => Some(OrderItem {
                    column: item.clone(),
                    direction: JsValue::Undefined,
                }),
                _ => None,
            })
            .collect(),
        other if truthy(other) => vec![OrderItem {
            column: other.clone(),
            direction: JsValue::Undefined,
        }],
        _ => Vec::new(),
    }
}

/// knex `limit(value)`: `parseInt`; NaN is ignored (with a warning).
fn knex_limit(value: &JsValue) -> Option<f64> {
    let n = parse_int(value);
    (!n.is_nan()).then_some(n)
}

/// knex `offset(value)`: `parseInt`; NaN is ignored, negative throws.
fn knex_offset(value: f64) -> Result<Option<f64>, String> {
    let n = parse_int(&JsValue::Number(value));
    if n.is_nan() {
        Ok(None)
    } else if n < 0.0 {
        Err("A non-negative integer must be provided to offset.".to_owned())
    } else {
        Ok(Some(n))
    }
}

/// `aggregationFn(base)`: calculated fields replace their column (the
/// statements are rebuilt from `{ grouping, value }`, which drops
/// `distinct`), then `groupBy`.
fn aggregate(mut base: Select, aggregation: &Aggregation) -> Select {
    // the alias is a quoted identifier on every dialect, matching how the
    // outer query selects, filters and orders by it. Unquoted, Oracle
    // upper-cases it and Postgres lower-cases it, so a mixed-case name
    // (`Total`) no longer matched the quoted reference (P10).
    base.columns = base
        .columns
        .into_iter()
        .map(|stmt| match stmt {
            ColumnsStatement::Columns { value, .. } => ColumnsStatement::Columns {
                distinct: false,
                value: value
                    .into_iter()
                    .map(|item| match &item {
                        ColumnItem::Value(JsValue::String(name)) => {
                            match aggregation
                                .calculated_fields
                                .get(name)
                                .filter(|e| !e.is_empty())
                            {
                                Some(expr) => ColumnItem::Raw(Raw::with_bindings(
                                    format!("{expr} as ??"),
                                    vec![RawBinding::Value(JsValue::from(name.as_str()))],
                                )),
                                None => item,
                            }
                        }
                        _ => item,
                    })
                    .collect(),
            },
            other => other,
        })
        .collect();
    if let Some(group_by) = &aggregation.group_by {
        base.group_by
            .push(group_by.iter().map(|g| JsValue::from(g.as_str())).collect());
    }
    base
}

/// A complex resource's inner (aggregated) and outer columns (P10):
/// `[...fields, ...new Set(referenced)]` and `fields`, where `fields` is
/// `context.fields || []` and `referenced` the filter and `orderBy` columns
/// not in `fields`.
fn complex_columns(
    components: &[SearchComponent],
    context: &Context,
) -> Result<(Vec<ColumnItem>, Vec<ColumnItem>), String> {
    // `context.fields` was checked to be an array by the context parser
    let fields: Vec<JsValue> = match ctx(context, "fields") {
        JsValue::Array(items) => items.clone(),
        other if !truthy(other) => Vec::new(),
        other => vec![other.clone()],
    };
    // `(context.orderBy || []).map(({ column }) => column)`
    let order_by = ctx(context, "orderBy");
    let order_columns = if truthy(order_by) {
        context_columns(ORDERBY, order_by).map_err(|e| e.0)?
    } else {
        Vec::new()
    };
    let mut inner = fields.clone();
    let mut referenced: Vec<JsValue> = Vec::new();
    for column in components
        .iter()
        .map(|c| JsValue::from(c.field.as_str()))
        .chain(order_columns)
    {
        if !fields.contains(&column) && !referenced.contains(&column) {
            referenced.push(column);
        }
    }
    inner.extend(referenced);
    let items = |values: Vec<JsValue>| values.into_iter().map(ColumnItem::Value).collect();
    Ok((items(inner), items(fields)))
}

/// `defaultPageOrder({ fields, keyFields, selectedOnly })` (P27): the
/// ORDER BY used when a page past the first is requested without one, on
/// dialects that require it (SQL Server: OFFSET / FETCH needs ORDER BY).
/// Prefers the primary key, which is stable. A DISTINCT or complex-resource
/// query can only order by selected columns, so there the key is used only
/// if it was selected; otherwise the first selected column.
pub fn default_page_order(
    fields: &[JsValue],
    key_fields: &[String],
    selected_only: bool,
) -> Vec<OrderItem> {
    let usable_key = !key_fields.is_empty()
        && (!selected_only
            || key_fields
                .iter()
                .all(|key| fields.contains(&JsValue::from(key.as_str()))));
    let columns: Vec<JsValue> = if usable_key {
        key_fields
            .iter()
            .map(|k| JsValue::from(k.as_str()))
            .collect()
    } else {
        fields.iter().take(1).cloned().collect()
    };
    columns
        .into_iter()
        .map(|column| OrderItem {
            column,
            direction: JsValue::Undefined,
        })
        .collect()
}

/// `context.orderBy?.length` is truthy.
fn has_order_by(order_by: &JsValue) -> bool {
    match order_by {
        JsValue::Array(items) => !items.is_empty(),
        JsValue::String(s) => !s.is_empty(),
        _ => false,
    }
}

/// `toSearchQuery` (P-120..P-128, P-136, P10, P20, P27).
pub fn to_search_query(args: SearchArgs<'_>) -> Result<Query, String> {
    let SearchArgs {
        client,
        components,
        context,
        schema_resource,
        subquery,
        aggregation,
        geo_fields,
        key_fields,
    } = args;
    let prefix = if subquery.is_some() { "top_" } else { "" };

    // subqueries are nested as query builders, so their values stay bound
    // parameters (they used to be rendered to text with the values inlined).
    // The compiler writes the alias per dialect (Oracle takes no `as`).
    let main = match subquery {
        Some(Query::Select(sub)) => TableExpr::Subquery {
            query: sub,
            alias: format!("{prefix}main"),
        },
        Some(_) => return Err("a subquery must be a select".to_owned()),
        None => TableExpr::Name(sql_schema_resource(schema_resource)),
    };
    let mut query = match aggregation {
        // db_lookup: select or distinct
        None => Select {
            columns: lookup(context),
            from: Some(main),
            ..Select::default()
        },
        Some(agg) => {
            // complex resource: the aggregation also computes the columns
            // the outer query filters or orders on, and the outer query
            // selects only the requested columns (P10). A redacted
            // calculated field (never rendered) stays usable in filters and
            // orderBy; with `select *` it either leaked or, when not
            // selected, was never computed (SQL error).
            let (inner_columns, fields) = complex_columns(components, context)?;
            let inner = Select {
                columns: vec![ColumnsStatement::Columns {
                    distinct: false,
                    value: inner_columns,
                }],
                from: Some(main),
                ..Select::default()
            };
            Select {
                columns: vec![ColumnsStatement::Columns {
                    distinct: truthy(ctx(context, "distinct")),
                    value: fields,
                }],
                from: Some(TableExpr::Subquery {
                    query: Box::new(aggregate(inner, agg)),
                    alias: format!("{prefix}complex"),
                }),
                ..Select::default()
            }
        }
    };

    let wheres = match search_wheres(components, geo_fields) {
        Ok(wheres) => wheres,
        Err(JsThrow(message)) => vec![Where::Throw(message)],
    };
    query.wheres.push(Where::Wrapped { wheres, not: false });

    let limit = ctx(context, "limit");
    let page = ctx(context, "page");
    let page = if truthy(page) { to_number(page) } else { 1.0 };
    let per_page = if truthy(limit) {
        to_number(limit)
    } else {
        100.0
    };
    let offset = (page - 1.0) * per_page;

    // SQL Server rejects OFFSET without ORDER BY: pages past the first get
    // a default order (page 1 compiles to TOP and needs none). P27
    let order_by = ctx(context, "orderBy");
    query.order_by = if !has_order_by(order_by) && offset > 0.0 && client == Client::Mssql {
        let fields = match ctx(context, "fields") {
            JsValue::Array(items) => items.as_slice(),
            _ => &[],
        };
        let selected_only = truthy(ctx(context, "distinct")) || aggregation.is_some();
        default_page_order(fields, key_fields, selected_only)
    } else {
        order_items(order_by)
    };

    // subqueries intentionally carry no limit
    if !limit.is_undefined()
        && let Some(n) = knex_limit(limit)
    {
        query.limit = Some(n);
    }
    if let Some(offset) = knex_offset(offset)? {
        query.offset = Some(offset);
    }
    Ok(Query::Select(Box::new(query)))
}

/// `toCreateQuery`: `insert(query, supportsReturn ? fields : undefined)`.
pub fn to_create_query(
    schema_resource: &SchemaResource,
    query: &JsValue,
    context: &Context,
    supports_return: bool,
) -> Query {
    let returning = supports_return.then(|| ctx(context, "fields").clone());
    Query::Insert(Insert {
        table: TableExpr::Name(sql_schema_resource(schema_resource)),
        data: query.clone(),
        returning: returning.filter(|r| !lodash_is_empty(r)),
    })
}

/// `where(object)`: `andWhere(key, value)` per key; `null` -> `whereNull`.
fn object_where(query: &JsValue) -> Vec<Where> {
    object_entries(query)
        .unwrap_or_default()
        .into_iter()
        .map(|(key, value)| match value {
            JsValue::Null => Where::Null {
                column: JsValue::String(key),
                not: false,
            },
            value => Where::Basic {
                column: JsValue::String(key),
                operator: "=".to_owned(),
                value,
                not: false,
            },
        })
        .collect()
}

/// `toReadQuery`: `from(table).select(fields).where(query)`.
pub fn to_read_query(
    schema_resource: &SchemaResource,
    query: &JsValue,
    context: &Context,
) -> Query {
    Query::Select(Box::new(Select {
        columns: select_statement(ctx(context, "fields"))
            .into_iter()
            .collect(),
        from: Some(TableExpr::Name(sql_schema_resource(schema_resource))),
        wheres: object_where(query),
        ..Select::default()
    }))
}

/// Split `query` into key and non-key members (JS order).
fn split_keys(
    keys: &[String],
    query: &JsValue,
) -> (IndexMap<String, JsValue>, IndexMap<String, JsValue>) {
    let mut pk = IndexMap::new();
    let mut values = IndexMap::new();
    for (key, value) in object_entries(query).unwrap_or_default() {
        if keys.contains(&key) {
            pk.insert(key, value);
        } else {
            values.insert(key, value);
        }
    }
    (pk, values)
}

/// `toUpdateQuery(keys)`: refuses an update without key conditions (O24).
pub fn to_update_query(
    keys: &[String],
    schema_resource: &SchemaResource,
    query: &JsValue,
    context: &Context,
    supports_return: bool,
) -> Result<Query, String> {
    let (pk, values) = split_keys(keys, query);
    if pk.is_empty() {
        return Err(REFUSED_UNKEYED_WRITE.to_owned());
    }
    let returning = supports_return.then(|| ctx(context, "fields").clone());
    Ok(Query::Update(Update {
        table: TableExpr::Name(sql_schema_resource(schema_resource)),
        wheres: object_where(&JsValue::Object(pk)),
        values,
        returning: returning.filter(|r| !lodash_is_empty(r)),
    }))
}

/// `toDeleteQuery(keys)`: hard deletes only (O15), never unkeyed (O24).
pub fn to_delete_query(
    keys: &[String],
    schema_resource: &SchemaResource,
    query: &JsValue,
    hard_delete: Option<bool>,
) -> Result<Query, String> {
    let (pk, _) = split_keys(keys, query);
    if hard_delete != Some(true) {
        return Err(SOFT_DELETE_REMOVED.to_owned());
    }
    if pk.is_empty() {
        return Err(REFUSED_UNKEYED_WRITE.to_owned());
    }
    Ok(Query::Delete(Delete {
        table: TableExpr::Name(sql_schema_resource(schema_resource)),
        wheres: object_where(&JsValue::Object(pk)),
    }))
}

/// `genCountQuery(db, search)` (P19, P20): the count for a search, built
/// from the search's own (already validated) query: a copy without
/// ordering and pagination, nested as `(<search>) as "count_query"` (its
/// values stay bound parameters) and wrapped in `count(*)`. The search
/// query itself is not modified, so both can run at the same time.
/// `None` for a statement that is not a select.
pub fn gen_count_query(search: &Query) -> Option<Query> {
    let Query::Select(select) = search else {
        return None;
    };
    // pagination would count one page; ordering is wasted work (and SQL
    // Server rejects ORDER BY in a derived table without TOP / OFFSET)
    let mut counted = select.clone();
    counted.order_by.clear();
    counted.limit = None;
    counted.offset = None;
    Some(Query::Select(Box::new(Select {
        // this is needed to make the db result mysql/postgres agnostic
        columns: vec![ColumnsStatement::Aggregate {
            method: "count".to_owned(),
            value: "* as count".to_owned(),
        }],
        from: Some(TableExpr::Subquery {
            query: counted,
            alias: "count_query".to_owned(),
        }),
        ..Select::default()
    })))
}
