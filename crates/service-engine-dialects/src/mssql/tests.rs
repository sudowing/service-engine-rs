//! MSSQL parts of `dialects.spec.ts`, the recorded validators and query
//! texts. Live checks are in `drivers::sqlite`.

use serde_json::json;
use service_engine_core::dialect::Dialect;
use service_engine_core::validation::Marker;

use super::*;
use crate::knex::KnexOptions;
use crate::test_support::{describe, fixture};

#[test]
fn maps_every_database_type_to_joi_graphql_and_proto() {
    let maps = fixture("type-maps.json");
    let types = maps["mssql"].as_object().unwrap();
    assert!(types.len() > 15);
    for (t, expected) in types {
        let actual = json!({
            "joi": describe(&joi_base(t)),
            "graphql": to_schema_scalar(t),
            "proto": to_proto_scalar(t),
        });
        assert_eq!(actual, *expected, "mssql: {t:?}");
    }
}

#[test]
fn joi_base_reproduces_the_recorded_validators() {
    let rows = fixture("mssql/svc.db_resources.raw.json")["response"]["body"]["json"].clone();
    let goldens = fixture("validation.json");
    for row in rows.as_array().unwrap() {
        let resource = format!(
            "{}_{}",
            row["resource_schema"].as_str().unwrap(),
            row["resource_name"].as_str().unwrap()
        );
        let column = row["resource_column_name"].as_str().unwrap();
        let expected = &goldens["validators"]["mssql"][&resource][column];
        let mut schema = joi_base(row["type"].as_str().unwrap());
        // the key position (1, 2, ...) for key columns, else 0
        if row["primarykey"].as_f64().is_some_and(|n| n != 0.0) || row["primarykey"] == json!(true)
        {
            schema = schema.invalid([Marker::UniqueKeyComponent]);
        }
        assert_eq!(json!(schema.kind), expected["type"], "{resource}.{column}");
        let integer = expected["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "integer");
        assert_eq!(schema.integer, integer, "{resource}.{column}");
        assert_eq!(
            schema.markers.len(),
            expected["invalid"].as_array().unwrap().len(),
            "{resource}.{column}"
        );
    }
}

#[test]
fn survey_and_version_queries_are_verbatim() {
    let q = fixture("dialect-queries.json");
    for (table, expected) in q["dialects"]["mssql"].as_object().unwrap() {
        assert_eq!(
            survey_query(table),
            expected["dbSurveyQuery"].as_str().unwrap(),
            "{table:?}"
        );
        assert_eq!(VERSION_QUERY, expected["versionQuery"].as_str().unwrap());
    }
    let dialect = MssqlDialect {
        options: KnexOptions::default(),
    };
    assert_eq!(dialect.geometry_columns_query(), None);
    // the MSSQL survey does not interpolate the migration table
    assert!(!survey_query("custom_migrations").contains("custom_migrations"));
}

// ---- P27: SQL Server rejects OFFSET without ORDER BY (`database.spec.ts`)

mod default_page_order {
    use indexmap::IndexMap;
    use service_engine_core::config::Client;
    use service_engine_core::database::{SearchArgs, default_page_order, to_search_query};
    use service_engine_core::query::OrderItem;
    use service_engine_core::resource::SchemaResource;
    use service_engine_core::value::JsValue;

    use crate::knex::{KnexOptions, to_string};

    fn s(v: &str) -> JsValue {
        JsValue::from(v)
    }

    fn strings(values: &[&str]) -> JsValue {
        JsValue::Array(values.iter().map(|v| s(v)).collect())
    }

    /// `context({ orderBy: undefined, limit: 2, page: 2, ...overrides })`
    fn search(client: Client, overrides: &[(&str, JsValue)], key_fields: &[&str]) -> String {
        let mut context: IndexMap<String, JsValue> = IndexMap::from([
            ("fields".to_owned(), strings(&["name", "n"])),
            ("orderBy".to_owned(), JsValue::Undefined),
            ("limit".to_owned(), JsValue::Number(2.0)),
            ("page".to_owned(), JsValue::Number(2.0)),
        ]);
        for (k, v) in overrides {
            context.insert((*k).to_owned(), v.clone());
        }
        let keys: Vec<String> = key_fields.iter().map(|k| (*k).to_owned()).collect();
        let query = to_search_query(SearchArgs {
            client,
            components: &[],
            context: &context,
            schema_resource: &SchemaResource {
                resource_schema: "public".into(),
                resource_name: "places".into(),
            },
            subquery: None,
            aggregation: None,
            geo_fields: None,
            key_fields: &keys,
        })
        .unwrap();
        to_string(client, KnexOptions::default(), &query).unwrap()
    }

    #[test]
    fn orders_pages_past_the_first_by_the_primary_key() {
        assert_eq!(
            search(Client::Mssql, &[], &["id"]),
            "select [name], [n] from [public].[places] order by [id] asc offset 2 rows fetch next 2 rows only"
        );
    }

    #[test]
    fn falls_back_to_the_first_selected_column_without_a_key() {
        let sql = search(Client::Mssql, &[], &[]);
        assert!(sql.contains("order by [name] asc offset 2 rows"), "{sql}");
    }

    #[test]
    fn orders_distinct_queries_by_selected_columns_only() {
        let sql = search(Client::Mssql, &[("distinct", JsValue::Bool(true))], &["id"]);
        assert!(sql.contains("order by [name] asc offset 2 rows"), "{sql}");
        let sql = search(
            Client::Mssql,
            &[
                ("distinct", JsValue::Bool(true)),
                ("fields", strings(&["id", "name"])),
            ],
            &["id"],
        );
        assert!(sql.contains("order by [id] asc offset 2 rows"), "{sql}");
    }

    #[test]
    fn changes_nothing_else() {
        // page 1 compiles to TOP, which needs no order
        assert_eq!(
            search(Client::Mssql, &[("page", JsValue::Number(1.0))], &["id"]),
            "select top (2) [name], [n] from [public].[places]"
        );
        // an explicit order wins
        let order = JsValue::Array(vec![JsValue::Object(IndexMap::from([
            ("column".to_owned(), s("n")),
            ("order".to_owned(), s("desc")),
        ]))]);
        let sql = search(Client::Mssql, &[("orderBy", order)], &["id"]);
        assert!(sql.contains("order by [n] desc offset 2 rows"), "{sql}");
        // other dialects accept OFFSET without ORDER BY
        assert_eq!(
            search(Client::Pg, &[], &["id"]),
            r#"select "name", "n" from "public"."places" limit 2 offset 2"#
        );
    }

    #[test]
    fn default_page_order_picks_the_key_else_the_first_selected_column() {
        let order = |fields: &[&str], keys: &[&str], selected_only: bool| -> Vec<JsValue> {
            let fields: Vec<JsValue> = fields.iter().map(|f| s(f)).collect();
            let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
            default_page_order(&fields, &keys, selected_only)
                .into_iter()
                .map(|OrderItem { column, direction }| {
                    assert_eq!(direction, JsValue::Undefined);
                    column
                })
                .collect()
        };
        assert_eq!(order(&["a"], &["k"], false), vec![s("k")]);
        assert_eq!(order(&["a"], &["k"], true), vec![s("a")]);
        assert_eq!(
            order(&["k", "j", "a"], &["k", "j"], true),
            vec![s("k"), s("j")]
        );
        assert_eq!(order(&[], &[], false), Vec::<JsValue>::new());
    }
}
