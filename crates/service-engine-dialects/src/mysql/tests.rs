//! MySQL parts of `dialects.spec.ts`, the recorded validators and query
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
    let types = maps["mysql"].as_object().unwrap();
    assert!(types.len() > 15);
    for (t, expected) in types {
        let actual = json!({
            "joi": describe(&joi_base(t)),
            "graphql": to_schema_scalar(t),
            "proto": to_proto_scalar(t),
        });
        assert_eq!(actual, *expected, "mysql: {t:?}");
    }
}

#[test]
fn joi_base_reproduces_the_recorded_validators() {
    let rows = fixture("mysql2/svc.db_resources.raw.json")["response"]["body"]["json"].clone();
    let goldens = fixture("validation.json");
    for row in rows.as_array().unwrap() {
        let resource = format!(
            "{}_{}",
            row["resource_schema"].as_str().unwrap(),
            row["resource_name"].as_str().unwrap()
        );
        let column = row["resource_column_name"].as_str().unwrap();
        let expected = &goldens["validators"]["mysql2"][&resource][column];
        let mut schema = joi_base(row["type"].as_str().unwrap());
        // the key position (1, 2, ...) for key columns, else 0
        if row["primarykey"].as_f64().is_some_and(|n| n != 0.0) || row["primarykey"] == json!(true)
        {
            schema = schema.invalid([Marker::UniqueKeyComponent]);
        }
        assert_eq!(json!(schema.kind), expected["type"], "{resource}.{column}");
        let truthy: Vec<_> = schema.truthy.iter().map(|v| v.to_json_value()).collect();
        assert_eq!(json!(truthy), expected["truthy"], "{resource}.{column}");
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
    for (table, expected) in q["dialects"]["mysql"].as_object().unwrap() {
        assert_eq!(
            survey_query(table),
            expected["dbSurveyQuery"].as_str().unwrap(),
            "{table:?}"
        );
        assert_eq!(VERSION_QUERY, expected["versionQuery"].as_str().unwrap());
    }
    let dialect = MysqlDialect {
        client: service_engine_core::config::Client::Mysql2,
        options: KnexOptions::default(),
    };
    assert_eq!(dialect.geometry_columns_query(), None);
    // no migrations config: the empty table name is interpolated
    assert!(
        q["clients"]["mysql2:"]["dbSurveyQuery"]
            .as_str()
            .unwrap()
            .contains("not in ('', '_lock')")
    );
    assert!(survey_query("").contains("not in ('', '_lock')"));
}
