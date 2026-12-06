//! Oracle parts of `dialects.spec.ts`, the recorded validators and query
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
    let types = maps["oracle"].as_object().unwrap();
    assert!(types.len() > 15);
    for (t, expected) in types {
        let actual = json!({
            "joi": describe(&joi_base(t)),
            "graphql": to_schema_scalar(t),
            "proto": to_proto_scalar(t),
        });
        assert_eq!(actual, *expected, "oracle: {t:?}");
    }
}

#[test]
fn joi_base_reproduces_the_recorded_validators() {
    let rows = fixture("oracledb/svc.db_resources.raw.json")["response"]["body"]["json"].clone();
    let goldens = fixture("validation.json");
    for row in rows.as_array().unwrap() {
        let resource = format!(
            "{}_{}",
            row["resource_schema"].as_str().unwrap(),
            row["resource_name"].as_str().unwrap()
        );
        let column = row["resource_column_name"].as_str().unwrap();
        let expected = &goldens["validators"]["oracledb"][&resource][column];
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
    for (table, expected) in q["dialects"]["oracle"].as_object().unwrap() {
        assert_eq!(
            survey_query(table),
            expected["dbSurveyQuery"].as_str().unwrap(),
            "{table:?}"
        );
        assert_eq!(VERSION_QUERY, expected["versionQuery"].as_str().unwrap());
    }
    let dialect = OracleDialect {
        options: KnexOptions::default(),
    };
    assert_eq!(dialect.geometry_columns_query(), None);
    // P-251: without a migrations table the exclusion list holds '' (NULL in Oracle)
    assert!(survey_query("").contains("''"));
}
