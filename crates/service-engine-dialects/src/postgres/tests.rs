//! Postgres parts of `dialects.spec.ts` and `database.spec.ts`, plus the
//! recorded validators and query texts.

use indexmap::IndexMap;
use serde_json::json;
use service_engine_core::config::Client;
use service_engine_core::database::{
    Aggregation, SearchArgs, gen_count_query, sql_schema_resource, to_create_query,
    to_delete_query, to_read_query, to_search_query, to_update_query,
};
use service_engine_core::dialect::Dialect;
use service_engine_core::resource::{GeoField, SchemaResource};
use service_engine_core::search::SearchComponent;
use service_engine_core::validation::Marker;
use service_engine_core::value::JsValue;

use super::*;
use crate::knex::{KnexOptions, to_string};
use crate::test_support::{describe, fixture};

#[test]
fn maps_every_database_type_to_joi_graphql_and_proto() {
    let maps = fixture("type-maps.json");
    let types = maps["postgres"].as_object().unwrap();
    assert!(types.len() > 15);
    for (t, expected) in types {
        let actual = json!({
            "joi": describe(&joi_base(t)),
            "graphql": to_schema_scalar(t),
            "proto": to_proto_scalar(t),
        });
        assert_eq!(actual, *expected, "postgres: {t:?}");
    }
}

/// P17: `bigint` (and its internal name `int8`) is a string everywhere, and
/// range values (`[1,10)`) are text: neither is ever a GraphQL `Float`.
#[test]
fn bigint_and_ranges_are_strings_everywhere() {
    for t in ["bigint", "int8"] {
        assert_eq!(describe(&joi_base(t))["type"], "string", "{t}");
        assert_eq!(to_schema_scalar(t), "String", "{t}");
        assert_eq!(to_proto_scalar(t), "string", "{t}");
    }
    for t in ["int4range", "int8range"] {
        assert_eq!(to_schema_scalar(t), "String", "{t}");
    }
}

/// The validators Node built from the recorded pg survey
/// (`parity/fixtures/validation.json`) come out of this `joiBase` too.
#[test]
fn joi_base_reproduces_the_recorded_validators() {
    let rows = fixture("pg/svc.db_resources.raw.json")["response"]["body"]["json"].clone();
    let goldens = fixture("validation.json");
    for row in rows.as_array().unwrap() {
        let resource = format!(
            "{}_{}",
            row["resource_schema"].as_str().unwrap(),
            row["resource_name"].as_str().unwrap()
        );
        let column = row["resource_column_name"].as_str().unwrap();
        let expected = &goldens["validators"]["pg"][&resource][column];
        let mut schema = joi_base(row["type"].as_str().unwrap());
        if row["primarykey"] == json!(true) {
            schema = schema.invalid([Marker::UniqueKeyComponent]);
        }
        let mut invalid: Vec<&str> = schema.markers.iter().map(|m| m.description()).collect();
        let mut want: Vec<&str> = expected["invalid"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        invalid.sort_unstable();
        want.sort_unstable();
        assert_eq!(invalid, want, "{resource}.{column}");
        assert_eq!(json!(schema.kind), expected["type"], "{resource}.{column}");
        let max = expected["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "max");
        assert_eq!(
            schema.max_length.map(|n| n as u64),
            max.map(|r| r["args"]["limit"].as_u64().unwrap())
        );
        let integer = expected["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "integer");
        assert_eq!(schema.integer, integer, "{resource}.{column}");
    }
}

#[test]
fn survey_version_and_geometry_queries_are_verbatim() {
    let q = fixture("dialect-queries.json");
    for (table, expected) in q["dialects"]["postgres"].as_object().unwrap() {
        assert_eq!(
            survey_query(table),
            expected["dbSurveyQuery"].as_str().unwrap(),
            "{table:?}"
        );
        assert_eq!(VERSION_QUERY, expected["versionQuery"].as_str().unwrap());
        assert_eq!(
            GEOMETRY_COLUMNS_QUERY,
            expected["dbGeometryColumns"].as_str().unwrap()
        );
    }
}

#[test]
fn builds_survey_and_version_queries_that_skip_the_migration_tables() {
    let dialect = PostgresDialect {
        options: KnexOptions::default(),
    };
    let survey = dialect.survey_query("custom_migrations");
    assert!(survey.contains("resource_column_name"));
    assert!(survey.contains("custom_migrations"));
    assert!(dialect.version_query().contains("db_version"));
    assert!(
        dialect
            .geometry_columns_query()
            .unwrap()
            .contains("geometry_columns")
    );
    // no migrations config: the empty table name is interpolated
    assert!(survey_query("").contains("not in ('', '_lock')"));
}

// ------------------------------------------------------------------ database.spec.ts (postgres)

fn places() -> SchemaResource {
    SchemaResource {
        resource_schema: "public".into(),
        resource_name: "places".into(),
    }
}

fn geo_fields() -> IndexMap<String, GeoField> {
    IndexMap::from([
        (
            "geom".into(),
            GeoField {
                geometry_type: "POLYGON".into(),
                srid: JsValue::Number(4326.0),
            },
        ),
        (
            "pt".into(),
            GeoField {
                geometry_type: "POINT".into(),
                srid: JsValue::Number(4326.0),
            },
        ),
    ])
}

fn component(field: &str, operation: &str, value: JsValue) -> SearchComponent {
    SearchComponent {
        field: field.into(),
        raw_value: JsValue::Undefined,
        operation: operation.into(),
        field_type: None,
        value,
    }
}

fn n(x: f64) -> JsValue {
    JsValue::Number(x)
}
fn s(x: &str) -> JsValue {
    JsValue::from(x)
}
fn arr(items: Vec<JsValue>) -> JsValue {
    JsValue::Array(items)
}

fn spec_components() -> Vec<SearchComponent> {
    vec![
        component("name", "equal", s("x")),
        component("n", "gt", n(1.0)),
        component("n", "gte", n(1.0)),
        component("n", "lt", n(9.0)),
        component("n", "lte", n(9.0)),
        component("name", "like", s("a%")),
        component("name", "not", s("b")),
        component("n", "range", arr(vec![n(1.0), n(5.0)])),
        component("n", "not_range", arr(vec![n(6.0), n(7.0)])),
        component("n", "in", arr(vec![n(1.0), n(2.0)])),
        component("n", "not_in", arr(vec![n(3.0)])),
        component("d", "null", JsValue::Undefined),
        component("e", "not_null", JsValue::Undefined),
    ]
}

fn context(extra: &[(&str, JsValue)]) -> IndexMap<String, JsValue> {
    let mut c = IndexMap::from([
        ("fields".to_owned(), arr(vec![s("name"), s("n")])),
        (
            "orderBy".to_owned(),
            JsValue::from(json!([{ "column": "n", "order": "desc" }])),
        ),
        ("limit".to_owned(), n(10.0)),
        ("page".to_owned(), n(3.0)),
    ]);
    for (k, v) in extra {
        c.insert((*k).to_owned(), v.clone());
    }
    c
}

fn pg_string(query: &service_engine_core::query::Query) -> String {
    to_string(Client::Pg, KnexOptions::default(), query).unwrap()
}

fn search(
    components: &[SearchComponent],
    ctx: &IndexMap<String, JsValue>,
    geo: &IndexMap<String, GeoField>,
) -> service_engine_core::query::Query {
    to_search_query(SearchArgs {
        client: Client::Pg,
        components,
        context: ctx,
        schema_resource: &places(),
        subquery: None,
        aggregation: None,
        geo_fields: Some(geo),
        key_fields: &[],
    })
    .unwrap()
}

#[test]
fn sql_schema_resource_omits_empty_schemas() {
    assert_eq!(sql_schema_resource(&places()), "public.places");
    let sqlite = SchemaResource {
        resource_schema: String::new(),
        resource_name: "places".into(),
    };
    assert_eq!(sql_schema_resource(&sqlite), "places");
}

#[test]
fn compiles_every_search_operation_with_ordering_and_paging() {
    assert_eq!(
        pg_string(&search(&spec_components(), &context(&[]), &geo_fields())),
        r#"select "name", "n" from "public"."places" where ("name" = 'x' and "n" > 1 and "n" >= 1 and "n" < 9 and "n" <= 9 and "name" like 'a%' and "name" <> 'b' and "n" between 1 and 5 and "n" not between 6 and 7 and ("n") in (1, 2) and ("n") not in (3) and "d" is null and "e" is not null) order by "n" desc limit 10 offset 20"#
    );
}

#[test]
fn compiles_postgis_bbox_radius_and_polygon() {
    let comps = vec![
        component(
            "geom",
            "geo_bbox",
            arr(vec![s("-1"), s("-2"), s("3"), s("4")]),
        ),
        component("pt", "geo_radius", arr(vec![n(-77.1), n(38.9), n(1000.0)])),
        component("geom", "geo_polygon", s("POLYGON((0 0,1 1,1 0,0 0))")),
    ];
    assert_eq!(
        pg_string(&search(&comps, &context(&[]), &geo_fields())),
        r#"select "name", "n" from "public"."places" where (ST_intersects("geom", ST_MakeEnvelope(-1, -2, 3, 4, 4326)) and "pt" && ST_Expand(ST_SetSRID(ST_MakePoint(-77.1, 38.9), 4326), 0.011658236740783735) and ST_DWithin("pt"::geography, (ST_SetSRID(ST_MakePoint(-77.1, 38.9), 4326))::geography, 1000) and ST_intersects("geom", ST_geomFromText('POLYGON((0 0,1 1,1 0,0 0))', 4326))) order by "n" desc limit 10 offset 20"#
    );
}

#[test]
fn measures_radius_searches_in_meters_for_every_srid() {
    let radius = |srid: f64| {
        let geo = IndexMap::from([(
            "pt".to_owned(),
            GeoField {
                geometry_type: "POINT".into(),
                srid: n(srid),
            },
        )]);
        let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name")]))]);
        pg_string(&search(
            &[component(
                "pt",
                "geo_radius",
                arr(vec![n(1.0), n(2.0), n(500.0)]),
            )],
            &ctx,
            &geo,
        ))
    };
    assert_eq!(
        radius(3857.0),
        r#"select "name" from "public"."places" where (ST_DWithin(ST_Transform("pt", 4326)::geography, ST_Transform(ST_SetSRID(ST_MakePoint(1, 2), 3857), 4326)::geography, 500))"#
    );
    assert_eq!(
        radius(0.0),
        r#"select "name" from "public"."places" where (ST_DWithin("pt", ST_SetSRID(ST_MakePoint(1, 2), 0), 500))"#
    );
}

#[test]
fn supports_distinct_and_omits_limit_without_one() {
    let ctx = context(&[
        ("distinct", JsValue::Bool(true)),
        ("orderBy", JsValue::Undefined),
        ("page", JsValue::Undefined),
    ]);
    assert_eq!(
        pg_string(&search(&[], &ctx, &geo_fields())),
        r#"select distinct "name", "n" from "public"."places" limit 10"#
    );
    let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name")]))]);
    assert_eq!(
        pg_string(&search(&spec_components()[..1], &ctx, &geo_fields())),
        r#"select "name" from "public"."places" where ("name" = 'x')"#
    );
}

#[test]
fn complex_resources_wrap_the_subquery_and_apply_calculated_fields() {
    let sub_ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name"), s("n")]))]);
    let subquery = search(&spec_components()[..2], &sub_ctx, &geo_fields());
    let aggregation = Aggregation {
        calculated_fields: IndexMap::from([("n".to_owned(), "count(id)".to_owned())]),
        group_by: Some(vec!["name".to_owned()]),
    };
    let ctx = context(&[]);
    let geo = geo_fields();
    let comps = [component("n", "gte", n(2.0))];
    let query = to_search_query(SearchArgs {
        client: Client::Pg,
        components: &comps,
        context: &ctx,
        schema_resource: &places(),
        subquery: Some(subquery),
        aggregation: Some(&aggregation),
        geo_fields: Some(&geo),
        key_fields: &[],
    })
    .unwrap();
    assert_eq!(
        pg_string(&query),
        r#"select "name", "n" from (select "name", count(id) as "n" from (select "name", "n" from "public"."places" where ("name" = 'x' and "n" > 1)) as "top_main" group by "name") as "top_complex" where ("n" >= 2) order by "n" desc limit 10 offset 20"#
    );
    // P20: the subquery's values are bound parameters, not SQL text
    let compiled = crate::knex::to_sql(Client::Pg, KnexOptions::default(), &query).unwrap();
    assert!(!compiled.sql.contains("'x'"), "{}", compiled.sql);
    assert_eq!(&compiled.bindings[..3], &[s("x"), n(1.0), n(2.0)]);

    // oracle does not accept `as` for subquery aliases
    let oracle = to_search_query(SearchArgs {
        client: Client::Oracledb,
        components: &comps,
        context: &ctx,
        schema_resource: &places(),
        subquery: Some(search(&spec_components()[..2], &sub_ctx, &geo_fields())),
        aggregation: Some(&aggregation),
        geo_fields: Some(&geo),
        key_fields: &[],
    })
    .unwrap();
    assert_eq!(
        to_string(Client::Oracledb, KnexOptions::default(), &oracle).unwrap(),
        r#"select * from (select row_.*, ROWNUM rownum_ from (select "name", "n" from (select "name", count(id) as "n" from (select "name", "n" from "public"."places" where ("name" = 'x' and "n" > 1)) "top_main" group by "name") "top_complex" where ("n" >= 2) order by "n" desc) row_ where rownum <= 30) where rownum_ > 20"#
    );
}

/// P10: aliases are quoted on every dialect so the outer query's quoted
/// references match (a mixed-case name broke on pg / Oracle).
#[test]
fn quotes_calculated_field_aliases_on_every_dialect() {
    let aggregation = Aggregation {
        calculated_fields: IndexMap::from([("Total".to_owned(), "count(id)".to_owned())]),
        group_by: Some(vec!["name".to_owned()]),
    };
    let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name"), s("Total")]))]);
    for (client, alias) in [
        (Client::Pg, r#"count(id) as "Total""#),
        (Client::Mysql2, "count(id) as `Total`"),
        (Client::Mssql, "count(id) as [Total]"),
        (Client::Oracledb, r#"count(id) as "Total""#),
    ] {
        let query = to_search_query(SearchArgs {
            client,
            components: &[],
            context: &ctx,
            schema_resource: &places(),
            subquery: Some(search(&[], &ctx, &geo_fields())),
            aggregation: Some(&aggregation),
            geo_fields: None,
            key_fields: &[],
        })
        .unwrap();
        let sql = to_string(client, KnexOptions::default(), &query).unwrap();
        assert!(sql.contains(alias), "{client:?}: {sql}");
    }
}

/// P10: filtering or ordering by an unselected calculated field computes it
/// in the aggregation; the outer query selects only the requested fields.
#[test]
fn computes_unselected_filter_and_order_columns_inside_selects_requested_outside() {
    let aggregation = Aggregation {
        calculated_fields: IndexMap::from([("n".to_owned(), "count(id)".to_owned())]),
        group_by: Some(vec!["name".to_owned()]),
    };
    let sub_ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("*")]))]);
    let geo = geo_fields();
    let comps = [component("n", "gte", n(2.0))];
    let order = JsValue::Array(vec![JsValue::Object(IndexMap::from([
        ("column".to_owned(), s("n")),
        ("order".to_owned(), s("desc")),
    ]))]);
    for (distinct, select) in [(false, "select"), (true, "select distinct")] {
        let ctx = IndexMap::from([
            ("fields".to_owned(), arr(vec![s("name")])),
            ("orderBy".to_owned(), order.clone()),
            ("distinct".to_owned(), JsValue::Bool(distinct)),
        ]);
        let query = to_search_query(SearchArgs {
            client: Client::Pg,
            components: &comps,
            context: &ctx,
            schema_resource: &places(),
            subquery: Some(search(&[], &sub_ctx, &geo)),
            aggregation: Some(&aggregation),
            geo_fields: Some(&geo),
            key_fields: &[],
        })
        .unwrap();
        let sql = pg_string(&query);
        assert!(
            sql.starts_with(&format!(
                r#"{select} "name" from (select "name", count(id) as "n" from"#
            )),
            "{sql}"
        );
        assert!(
            sql.contains(r#"where ("n" >= 2) order by "n" desc"#),
            "{sql}"
        );
    }
}

/// P19, P20: `genCountQuery` counts a copy without ordering or pagination,
/// nesting it with its values bound, and leaves the search untouched.
#[test]
fn gen_count_query_counts_a_copy_without_ordering_or_pagination() {
    let query = search(
        &spec_components()[..3],
        &context(&[("page", n(3.0))]),
        &geo_fields(),
    );
    let before = pg_string(&query);
    let count = gen_count_query(&query).unwrap();
    assert_eq!(
        pg_string(&count),
        r#"select count(*) as "count" from (select "name", "n" from "public"."places" where ("name" = 'x' and "n" > 1 and "n" >= 1)) as "count_query""#
    );
    // P20: the count's values are bound parameters, not SQL text
    let compiled = crate::knex::to_sql(Client::Pg, KnexOptions::default(), &count).unwrap();
    assert_eq!(
        compiled.sql,
        r#"select count(*) as "count" from (select "name", "n" from "public"."places" where ("name" = ? and "n" > ? and "n" >= ?)) as "count_query""#
    );
    assert_eq!(compiled.bindings, vec![s("x"), n(1.0), n(1.0)]);
    // P19: the search query is untouched, so both can run at once
    assert_eq!(pg_string(&query), before);
    assert!(
        before.ends_with(r#"order by "n" desc limit 10 offset 20"#),
        "{before}"
    );
    // oracle: no `as` before the alias
    assert_eq!(
        to_string(Client::Oracledb, KnexOptions::default(), &count).unwrap(),
        r#"select count(*) "count" from (select "name", "n" from "public"."places" where ("name" = 'x' and "n" > 1 and "n" >= 1)) "count_query""#
    );
}

#[test]
fn returns_fields_on_insert_and_update_only_when_supported() {
    let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name"), s("n")]))]);
    let create = to_create_query(
        &places(),
        &JsValue::from(json!([{ "name": "a", "n": 1 }])),
        &ctx,
        true,
    );
    assert_eq!(
        pg_string(&create),
        r#"insert into "public"."places" ("n", "name") values (1, 'a') returning "name", "n""#
    );
    let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("id"), s("name")]))]);
    let update = to_update_query(
        &["id".into()],
        &places(),
        &JsValue::from(json!({ "id": 1, "name": "z" })),
        &ctx,
        false,
    )
    .unwrap();
    assert_eq!(
        pg_string(&update),
        r#"update "public"."places" set "name" = 'z' where "id" = 1"#
    );
}

#[test]
fn reads_by_key() {
    let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name")]))]);
    let read = to_read_query(&places(), &JsValue::from(json!({ "id": 1 })), &ctx);
    // the spec checks this on mssql (`[name]`); prompt 11 adds that client
    assert_eq!(
        pg_string(&read),
        r#"select "name" from "public"."places" where "id" = 1"#
    );
}

#[test]
fn refuses_updates_and_deletes_without_key_conditions() {
    let ctx = IndexMap::from([("fields".to_owned(), arr(vec![s("name")]))]);
    let query = JsValue::from(json!({ "name": "z" }));
    assert!(
        to_update_query(&[], &places(), &query, &ctx, false)
            .unwrap_err()
            .contains("without key conditions")
    );
    assert!(
        to_delete_query(&[], &places(), &query, Some(true))
            .unwrap_err()
            .contains("without key conditions")
    );
}

#[test]
fn hard_deletes_by_key_and_refuses_the_removed_soft_delete() {
    let hard = to_delete_query(
        &["id".into()],
        &places(),
        &JsValue::from(json!({ "id": 1, "name": "ignored" })),
        Some(true),
    )
    .unwrap();
    assert_eq!(
        pg_string(&hard),
        r#"delete from "public"."places" where "id" = 1"#
    );
    for hard_delete in [Some(false), None] {
        let e = to_delete_query(
            &["id".into()],
            &places(),
            &JsValue::from(json!({ "id": 1 })),
            hard_delete,
        )
        .unwrap_err();
        assert!(e.contains("soft delete) was removed in 2.0"), "{e}");
    }
}
