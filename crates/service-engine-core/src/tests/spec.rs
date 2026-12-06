//! `src/tests/utils.spec.ts`, case by case. The migration cases live in the
//! facade crate (`service-engine::migrations`), next to the code.

use indexmap::IndexMap;
use serde_json::json;

use super::goldens::search_parse_js;
use crate::constants::{SEPARATOR, SYMBOLS_GEO_POINT, SYMBOLS_GEO_POLYGON, search_query_context};
use crate::context::{
    context_transformer, normalize_context_aliases, pagination_error, query_context_parser,
    remove_context_keys,
};
use crate::error::{ServiceRejection, resolve_resource};
use crate::geo::wkt_to_geojson;
use crate::interop::{encode_struct, encode_value};
use crate::js::JsThrow;
use crate::naming::{
    append_index, append_semicolon, get_first_if_separated, name_rest_endpoint_get_records,
    transform_name_for_resolver,
};
use crate::payload::{
    gql_parse_payload, parse_graphql_input, separate_by_key_prefix, split_complex_payload,
    string_values,
};
use crate::permissions::{
    PERMIT_CREATE, PERMIT_CRUD, PERMIT_DELETE, PERMIT_READ, PERMIT_UPDATE, ServicePermissions,
    extract_permissions, permit,
};
use crate::resource::ApiType;
use crate::search::{
    bad_args_length_error, error_message_invalid_value, generate_search_query_error,
    parse_field_and_operation, search_query_parser, support_multiple_values, supported_operation,
    valid_args_for_operation,
};
use crate::typecast::{Typecast, cast_number, typecast_fn};
use crate::validation::{
    GeoqueryType, Marker, ResourceValidator, Schema, SchemaKind, joi_key_component, joi_required,
    modify_validator, validate_for, validation_expander, validator_inspector,
};
use crate::value::JsValue;

fn s(v: &str) -> JsValue {
    JsValue::from(v)
}

fn obj(pairs: &[(&str, JsValue)]) -> IndexMap<String, JsValue> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

/// `mocks.testKeyedTable`
fn test_keyed_table() -> ResourceValidator {
    let key = [Marker::UniqueKeyComponent];
    ResourceValidator::new(IndexMap::from([
        ("alpha".to_owned(), Schema::string().invalid(key)),
        ("bravo".to_owned(), Schema::number().invalid(key)),
        ("charlie".to_owned(), Schema::boolean().invalid(key)),
        ("mike".to_owned(), Schema::string()),
        (
            "xray".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POINT),
        ),
        (
            "yankee".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POLYGON),
        ),
        (
            "zulu".to_owned(),
            Schema::boolean().invalid([Marker::SoftDelete]),
        ),
    ]))
}

/// `mocks.testTable`
fn test_table() -> ResourceValidator {
    ResourceValidator::new(IndexMap::from([
        ("alpha".to_owned(), Schema::string().required()),
        ("bravo".to_owned(), Schema::string()),
        ("charlie".to_owned(), Schema::number()),
        ("delta".to_owned(), Schema::number().integer()),
        ("echo".to_owned(), Schema::boolean()),
        ("foxtrot".to_owned(), Schema::number()),
        ("golf".to_owned(), Schema::string()),
        ("hotel".to_owned(), Schema::string().required()),
        (
            "mike".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POINT),
        ),
        (
            "november".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POLYGON),
        ),
        (
            "oscar".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POINT),
        ),
        (
            "papa".to_owned(),
            Schema::number().invalid(SYMBOLS_GEO_POLYGON),
        ),
        (
            "zulu".to_owned(),
            Schema::boolean().invalid([Marker::SoftDelete]),
        ),
    ]))
}

// ------------------------------------------------------------------ typecastFn

#[test]
fn typecast_string() {
    let cast = typecast_fn(Some(SchemaKind::String));
    for v in ["some_string", "123", "true"] {
        assert_eq!(cast.apply(&s(v)), s(v));
    }
}

#[test]
fn typecast_number() {
    let cast = typecast_fn(Some(SchemaKind::Number));
    for (input, n) in [
        ("123", 123.0),
        ("-123", -123.0),
        ("12.34", 12.34),
        ("-0.978", -0.978),
        ("0b110011010", 410.0),
        ("0o4732", 2522.0),
        ("0xb7e8", 47080.0),
        ("2e3", 2000.0),
        ("2e-3", 0.002),
    ] {
        assert_eq!(cast.apply(&s(input)), JsValue::Number(n), "{input}");
    }
    // isNaN(castNumber("some_string")): the explanatory string is NaN-ish
    assert!(matches!(cast.apply(&s("some_string")), JsValue::String(_)));
}

#[test]
fn typecast_boolean() {
    let cast = typecast_fn(Some(SchemaKind::Boolean));
    for (input, b) in [
        ("", false),
        ("0", false),
        ("f", false),
        ("false", false),
        ("true", true),
    ] {
        assert_eq!(cast.apply(&s(input)), JsValue::Bool(b), "{input:?}");
    }
}

#[test]
fn typecast_other() {
    // "{}", "null", "" are not Joi types: no field type -> castOther
    let cast = typecast_fn(None);
    assert_eq!(cast, Typecast::Other);
    for arg in [
        s("some_string"),
        s("123"),
        s("true"),
        s("-0.978"),
        s("0xb7e8"),
        s(""),
        s("0"),
        s("f"),
        JsValue::Null,
        JsValue::Undefined,
        JsValue::Number(f64::INFINITY),
    ] {
        assert_eq!(cast.apply(&arg), arg);
    }
}

// ------------------------------------------------------------------ validator modifications

fn message(r: Result<JsValue, Box<crate::validation::ValidationError>>) -> Option<String> {
    r.err().map(|e| e.details[0].message.clone())
}

fn record(pairs: &[(&str, JsValue)]) -> JsValue {
    JsValue::Object(obj(pairs))
}

#[test]
fn original_validator_works_as_expected() {
    let original = test_keyed_table();
    let (alpha, bravo, charlie, mike) = (
        s("string"),
        JsValue::Number(123.0),
        JsValue::Bool(true),
        s("a string"),
    );
    assert_eq!(
        message(original.validate(&record(&[
            ("bravo", bravo.clone()),
            ("charlie", charlie.clone())
        ]))),
        None
    );
    assert_eq!(
        message(original.validate(&record(&[
            ("alpha", alpha.clone()),
            ("charlie", charlie.clone())
        ]))),
        None
    );
    assert_eq!(
        message(original.validate(&record(&[
            ("alpha", alpha.clone()),
            ("bravo", bravo.clone())
        ]))),
        None
    );
    let valid = record(&[
        ("alpha", alpha.clone()),
        ("bravo", bravo.clone()),
        ("charlie", charlie.clone()),
        ("mike", mike),
    ]);
    assert_eq!(message(original.validate(&valid)), None);
    let bad = |a: JsValue, b: JsValue| {
        record(&[("alpha", a), ("bravo", b), ("charlie", s("some string"))])
    };
    assert_eq!(
        message(original.validate(&bad(JsValue::Number(123.0), JsValue::Bool(false)))).unwrap(),
        "\"alpha\" must be a string"
    );
    assert_eq!(
        message(original.validate(&bad(alpha.clone(), JsValue::Bool(false)))).unwrap(),
        "\"bravo\" must be a number"
    );
    assert_eq!(
        message(original.validate(&bad(alpha, bravo))).unwrap(),
        "\"charlie\" must be a boolean"
    );
}

#[test]
fn modified_validator_requires_keys() {
    let bizarro = modify_validator(&test_keyed_table(), "read");
    let (alpha, bravo, charlie, mike) = (
        s("string"),
        JsValue::Number(123.0),
        JsValue::Bool(true),
        s("a string"),
    );
    assert_eq!(
        message(bizarro.validate(&record(&[
            ("bravo", bravo.clone()),
            ("charlie", charlie.clone())
        ])))
        .unwrap(),
        "\"alpha\" is required"
    );
    assert_eq!(
        message(bizarro.validate(&record(&[
            ("alpha", alpha.clone()),
            ("charlie", charlie.clone())
        ])))
        .unwrap(),
        "\"bravo\" is required"
    );
    assert_eq!(
        message(bizarro.validate(&record(&[
            ("alpha", alpha.clone()),
            ("bravo", bravo.clone())
        ])))
        .unwrap(),
        "\"charlie\" is required"
    );
    let valid = record(&[
        ("alpha", alpha.clone()),
        ("bravo", bravo.clone()),
        ("charlie", charlie),
        ("mike", mike),
    ]);
    assert_eq!(message(bizarro.validate(&valid)), None);
    let bad = |a: JsValue, b: JsValue| {
        record(&[("alpha", a), ("bravo", b), ("charlie", s("some string"))])
    };
    assert_eq!(
        message(bizarro.validate(&bad(JsValue::Number(123.0), JsValue::Bool(false)))).unwrap(),
        "\"alpha\" must be a string"
    );
    assert_eq!(
        message(bizarro.validate(&bad(alpha.clone(), JsValue::Bool(false)))).unwrap(),
        "\"bravo\" must be a number"
    );
    assert_eq!(
        message(bizarro.validate(&bad(alpha, bravo))).unwrap(),
        "\"charlie\" must be a boolean"
    );
}

// P25: fields removed for an operation were still accepted, because only
// Joi's `_ids._byKey` index was pruned (validation reads `$_terms.keys`)
fn p25_validator() -> ResourceValidator {
    ResourceValidator::new(IndexMap::from([
        (
            "id".to_owned(),
            Schema::number().invalid([Marker::UniqueKeyComponent]),
        ),
        (
            "created_at".to_owned(),
            Schema::string().invalid([Marker::CreateDisabled]),
        ),
        (
            "owner".to_owned(),
            Schema::string().invalid([Marker::UpdateDisabled]),
        ),
        ("name".to_owned(), Schema::string()),
    ]))
}

/// `schema.validate(payload).error?.details[0]`: `(type, message)`.
fn first_error(
    schema: &ResourceValidator,
    payload: &[(&str, JsValue)],
) -> Option<(String, String)> {
    schema
        .validate(&record(payload))
        .err()
        .map(|e| (e.details[0].code.clone(), e.details[0].message.clone()))
}

#[test]
fn modify_validator_rejects_a_create_disabled_field_on_create() {
    let create = modify_validator(&p25_validator(), "create");
    assert_eq!(
        first_error(&create, &[("created_at", s("x"))]),
        Some((
            "object.unknown".to_owned(),
            "\"created_at\" is not allowed".to_owned()
        ))
    );
    assert_eq!(
        first_error(&create, &[("id", JsValue::Number(1.0)), ("name", s("n"))]),
        None
    );
}

#[test]
fn modify_validator_rejects_an_update_disabled_field_on_update_and_requires_the_key() {
    let update = modify_validator(&p25_validator(), "update");
    let code = |payload: &[(&str, JsValue)]| first_error(&update, payload).map(|(code, _)| code);
    assert_eq!(
        code(&[("id", JsValue::Number(1.0)), ("owner", s("x"))]).as_deref(),
        Some("object.unknown")
    );
    assert_eq!(code(&[("name", s("n"))]).as_deref(), Some("any.required"));
}

#[test]
fn modify_validator_keeps_delete_to_the_key_still_accepting_other_fields() {
    let remove = modify_validator(&p25_validator(), "delete");
    assert_eq!(remove.ids.iter().collect::<Vec<_>>(), ["id"]);
    assert_eq!(
        first_error(
            &remove,
            &[("id", JsValue::Number(1.0)), ("name", s("extra"))]
        ),
        None
    );
    // accepted unvalidated (the schema no longer has it), and ignored
    assert_eq!(
        first_error(
            &remove,
            &[("id", JsValue::Number(1.0)), ("name", JsValue::Number(5.0))]
        ),
        None
    );
    assert_eq!(
        first_error(&remove, &[("name", s("extra"))])
            .map(|(code, _)| code)
            .as_deref(),
        Some("any.required")
    );
    assert!(validator_inspector(&remove, &[]).keys().eq(["id"]));
}

#[test]
fn modify_validator_leaves_the_original_validator_untouched() {
    let validator = p25_validator();
    modify_validator(&validator, "create");
    assert_eq!(first_error(&validator, &[("created_at", s("x"))]), None);
}

// ------------------------------------------------------------------ validatorInspector

/// `[type, required, geoqueryType, softDeleteFlag]` per field.
type Described = [(&'static str, SchemaKind, bool, Option<GeoqueryType>, bool); 7];

fn check_inspection(validator: &ResourceValidator, expected: Described) {
    let report = validator_inspector(validator, &[]);
    for (field, kind, required, geo, soft) in expected {
        let r = &report[field];
        assert_eq!(r.field_type, kind, "{field}");
        assert_eq!(r.required, required, "{field}");
        assert_eq!(r.geoquery_type, geo, "{field}");
        assert_eq!(r.soft_delete_flag, soft, "{field}");
        assert_eq!(r.typecast(), typecast_fn(Some(kind)), "{field}");
        // validationInputs: typecast then validate
        let (input, output) = match kind {
            SchemaKind::Number => (s("123"), JsValue::Number(123.0)),
            SchemaKind::String => (s("some_string"), s("some_string")),
            SchemaKind::Boolean => (s("blah blah blah"), JsValue::Bool(true)),
        };
        let schema = validator.get(field).unwrap();
        assert_eq!(
            schema.validate(&r.typecast().apply(&input)).unwrap(),
            output,
            "{field}"
        );
    }
}

#[test]
fn inspect_original_validator() {
    use GeoqueryType::{Point, Polygon};
    use SchemaKind::{Boolean, Number, String};
    check_inspection(
        &modify_validator(&test_keyed_table(), "read"),
        [
            ("alpha", String, true, None, false),
            ("bravo", Number, true, None, false),
            ("charlie", Boolean, true, None, false),
            ("mike", String, false, None, false),
            ("xray", Number, false, Some(Point), false),
            ("yankee", Number, false, Some(Polygon), false),
            ("zulu", Boolean, false, None, true),
        ],
    );
}

#[test]
fn inspect_mutated_validator() {
    use GeoqueryType::{Point, Polygon};
    use SchemaKind::{Boolean, Number, String};
    check_inspection(
        &test_keyed_table(),
        [
            ("alpha", String, false, None, false),
            ("bravo", Number, false, None, false),
            ("charlie", Boolean, false, None, false),
            ("mike", String, false, None, false),
            ("xray", Number, false, Some(Point), false),
            ("yankee", Number, false, Some(Polygon), false),
            ("zulu", Boolean, false, None, true),
        ],
    );
}

// ------------------------------------------------------------------ messages & operations

#[test]
fn error_message_invalid_value_replaces_value_with_field() {
    assert_eq!(
        error_message_invalid_value("atlanta", "go braves"),
        "'atlanta': go braves"
    );
}

#[test]
fn generate_search_query_error_cases() {
    let some_type = Some(SchemaKind::String);
    assert_eq!(
        generate_search_query_error(Some("play ball"), "braves", some_type, "operation"),
        "'braves': play ball"
    );
    assert_eq!(
        generate_search_query_error(None, "braves", None, "operation"),
        "'braves' is not a supported property on this resource"
    );
    assert_eq!(
        generate_search_query_error(None, "braves", some_type, "operation"),
        "'operation' operation not supported"
    );
}

#[test]
fn bad_args_length_error_enforces_defined_arg_lengths() {
    assert_eq!(
        bad_args_length_error("range", 3),
        "'range' operation requires 2 args. 3 were provided."
    );
}

#[test]
fn valid_args_for_operation_reports_defined_arg_lengths() {
    assert!(!valid_args_for_operation("range", 3));
    assert!(valid_args_for_operation("range", 2));
    assert!(valid_args_for_operation("not a real operation", 2));
}

#[test]
fn support_multiple_values_and_supported_operation() {
    assert!(!support_multiple_values("does not support multiple values"));
    assert!(support_multiple_values("in"));
    assert!(!supported_operation("does not support multiple values"));
    assert!(supported_operation("in"));
}

#[test]
fn parse_field_and_operation_cases() {
    let p = parse_field_and_operation("field");
    assert_eq!((p.field.as_str(), p.operation.as_str()), ("field", "equal"));
    let p = parse_field_and_operation("field.in");
    assert_eq!((p.field.as_str(), p.operation.as_str()), ("field", "in"));
}

// ------------------------------------------------------------------ searchQueryParser

#[test]
fn search_query_parser_produces_errors_and_components() {
    let query = obj(&[
        ("zulu", s("true")),
        ("alpha.gt", s("field.gt")),
        ("bravo.gte", s("field.gte")),
        ("charlie", s("zZasdfoiwer0sadf")),
        ("charlie.lt", s("42")),
        ("delta.lte", s("111")),
        ("echo.not", s("field.not")),
        ("foxtrot.range", s("5.1,9.7")),
        ("golf.in", s("braves,marlins,nationals,mets,phillies")),
        ("hotel.not_in", s("braves,marlins,nationals,mets,phillies")),
        ("alpha.like", s("field.like")),
        ("mike.geo_bbox", s("1.1,2.2,3.3,4.4")),
        ("november.geo_radius", s("1.2,2.3,111000")),
        ("alpha.range", s("5.1,9.7,9,8,7,6,5")),
        ("charlie.range", s("5q1,9r7")),
        ("alpha.not_a_real_operation", s("yada yada yada")),
        ("not_a_real_prop", s("5.1,9.7")),
        ("fake_prop.in", s("5.1,9.7")),
    ]);
    let parse = search_query_parser(&test_table(), &query, None).unwrap();
    let js = search_parse_js(&parse);
    let JsValue::Object(js) = js else { panic!() };
    let stringified = |key: &str| -> Vec<String> {
        let JsValue::Array(items) = &js[key] else {
            panic!()
        };
        items.iter().map(|i| i.to_json_string().unwrap()).collect()
    };
    let (errors, components) = (stringified("errors"), stringified("components"));
    for e in [
        r#"{"field":"alpha","error":"'range' operation requires 2 args. 7 were provided."}"#,
        r#"{"field":"charlie","error":"'charlie': number conversion failed to provide meaningful value (zZasdfoiwer0sadf = NaN)"}"#,
        r#"{"field":"charlie","error":"'charlie' argument #0: number conversion failed to provide meaningful value (5q1 = NaN),'charlie' argument #1: number conversion failed to provide meaningful value (9r7 = NaN)"}"#,
        r#"{"field":"alpha","error":"'not_a_real_operation' operation not supported"}"#,
        r#"{"field":"not_a_real_prop","error":"'not_a_real_prop' is not a supported property on this resource"}"#,
        r#"{"field":"fake_prop","error":"'fake_prop' is not a supported property on this resource"}"#,
    ] {
        assert!(errors.iter().any(|x| x == e), "missing {e}\nin {errors:#?}");
    }
    for c in [
        r#"{"field":"zulu","rawValue":"true","operation":"equal","type":"boolean","value":true}"#,
        r#"{"field":"alpha","rawValue":"field.gt","operation":"gt","type":"string","value":"field.gt"}"#,
        r#"{"field":"bravo","rawValue":"field.gte","operation":"gte","type":"string","value":"field.gte"}"#,
        r#"{"field":"charlie","rawValue":"zZasdfoiwer0sadf","operation":"equal","type":"number"}"#,
        r#"{"field":"charlie","rawValue":"42","operation":"lt","type":"number","value":42}"#,
        r#"{"field":"delta","rawValue":"111","operation":"lte","type":"number","value":111}"#,
        r#"{"field":"echo","rawValue":"field.not","operation":"not","type":"boolean","value":true}"#,
        r#"{"field":"foxtrot","rawValue":"5.1,9.7","operation":"range","type":"number","value":[5.1,9.7]}"#,
        r#"{"field":"golf","rawValue":"braves,marlins,nationals,mets,phillies","operation":"in","type":"string","value":["braves","marlins","nationals","mets","phillies"]}"#,
        r#"{"field":"hotel","rawValue":"braves,marlins,nationals,mets,phillies","operation":"not_in","type":"string","value":["braves","marlins","nationals","mets","phillies"]}"#,
        r#"{"field":"alpha","rawValue":"field.like","operation":"like","type":"string","value":"field.like"}"#,
        r#"{"field":"mike","rawValue":"1.1,2.2,3.3,4.4","operation":"geo_bbox","type":"number","value":[1.1,2.2,3.3,4.4]}"#,
        r#"{"field":"november","rawValue":"1.2,2.3,111000","operation":"geo_radius","type":"number","value":[1.2,2.3,111000]}"#,
        r#"{"field":"alpha","rawValue":"5.1,9.7,9,8,7,6,5","operation":"range","type":"string","value":["5.1","9.7","9","8","7","6","5"]}"#,
        r#"{"field":"charlie","rawValue":"5q1,9r7","operation":"range","type":"number","value":[]}"#,
        r#"{"field":"alpha","rawValue":"yada yada yada","operation":"not_a_real_operation","type":"string","value":"yada yada yada"}"#,
        r#"{"field":"not_a_real_prop","rawValue":"5.1,9.7","operation":"equal","value":{}}"#,
        r#"{"field":"fake_prop","rawValue":"5.1,9.7","operation":"in","value":{}}"#,
    ] {
        assert!(
            components.iter().any(|x| x == c),
            "missing {c}\nin {components:#?}"
        );
    }
    // the serde shape (debug output) matches the Node JSON too
    let via_serde: Vec<String> = parse
        .components
        .iter()
        .map(|c| serde_json::to_string(c).unwrap())
        .collect();
    assert_eq!(via_serde, components);
}

// ------------------------------------------------------------------ redacted fields

// P4: redacted fields are never rendered (`fields` can't select them) but
// stay queryable: filters, read conditions and orderBy
fn redacted_validator() -> ResourceValidator {
    ResourceValidator::new(IndexMap::from([
        (
            "id".to_owned(),
            Schema::number()
                .integer()
                .invalid([Marker::UniqueKeyComponent]),
        ),
        ("handle".to_owned(), Schema::string()),
        ("secret".to_owned(), Schema::string()),
    ]))
}

#[test]
fn redacted_fields_cant_be_selected_with_fields_on_any_interface() {
    let redacted = ["secret".to_owned()];
    for (api_type, fields) in [
        (ApiType::Rest, s("id,secret")),
        (ApiType::Graphql, JsValue::Array(vec![s("id"), s("secret")])),
        (ApiType::Grpc, JsValue::Array(vec![s("id"), s("secret")])),
    ] {
        let (errors, _) = query_context_parser(
            &redacted_validator(),
            &obj(&[("fields", fields)]),
            api_type,
            &redacted,
            None,
        )
        .unwrap();
        // the same error as a column that doesn't exist
        assert_eq!(
            serde_json::to_value(&errors).unwrap(),
            json!([{
                "field": "fields",
                "error": "'fields' in context does not support submitted fields: secret"
            }]),
            "{api_type:?}"
        );
    }
}

#[test]
fn redacted_fields_can_still_be_used_in_order_by() {
    let (errors, context) = query_context_parser(
        &redacted_validator(),
        &obj(&[("fields", s("id,handle")), ("orderBy", s("secret:desc"))]),
        ApiType::Rest,
        &["secret".to_owned()],
        None,
    )
    .unwrap();
    assert!(errors.is_empty());
    assert_eq!(
        context["orderBy"].to_json_value(),
        json!([{ "column": "secret", "order": "desc" }])
    );
}

#[test]
fn redacted_fields_can_still_be_filtered_on_and_used_as_a_read_condition() {
    let expander = validation_expander(&redacted_validator(), &["secret".to_owned()]);
    let parse = expander
        .search_query_parser(&obj(&[("secret.like", s("s%"))]), None)
        .unwrap();
    assert!(parse.errors.is_empty());
    assert_eq!(
        (
            parse.components[0].field.as_str(),
            parse.components[0].operation.as_str()
        ),
        ("secret", "like")
    );
    let read = record(&[("id", JsValue::Number(1.0)), ("secret", s("s1"))]);
    assert_eq!(expander.schema.read.validate(&read).unwrap(), read);
    // ...while never being part of what is rendered by default
    for operation in ["create", "read", "update", "search"] {
        assert!(
            !expander
                .report
                .get(operation)
                .unwrap()
                .contains_key("secret"),
            "{operation}"
        );
    }
}

// ------------------------------------------------------------------ validate helpers

#[test]
fn validate_helpers_derive_operation_validators() {
    let original = test_keyed_table();
    assert_eq!(validate_for(&original, "search"), original);
    let error = validate_for(&original, "read")
        .validate(&record(&[("mike", s("x"))]))
        .unwrap_err();
    assert!(error.message().contains("\"alpha\" is required"));
    // P-148: the exported `validate.delete` uses the read modifier
    assert_eq!(
        validate_for(&original, "delete"),
        modify_validator(&original, "read")
    );
}

#[test]
fn joi_key_component_and_joi_required() {
    let keyed = joi_key_component(Schema::number(), true);
    assert!(keyed.has(Marker::UniqueKeyComponent));
    assert_eq!(joi_key_component(Schema::string(), false), Schema::string());
    assert_eq!(joi_required(Schema::string(), true), Schema::string());
}

// ------------------------------------------------------------------ separator spelling

#[test]
fn normalizes_the_legacy_seperator_key() {
    assert_eq!(
        normalize_context_aliases(&obj(&[
            ("seperator", s("|")),
            ("page", JsValue::Number(2.0))
        ])),
        obj(&[("page", JsValue::Number(2.0)), ("separator", s("|"))])
    );
    assert_eq!(
        normalize_context_aliases(&obj(&[("seperator", s("|")), ("separator", s(";"))])),
        obj(&[("separator", s(";"))])
    );
    // the input is not mutated
    let input = obj(&[("seperator", s("|"))]);
    let _ = normalize_context_aliases(&input);
    assert_eq!(input, obj(&[("seperator", s("|"))]));
}

#[test]
fn parses_either_spelling_from_rest_context() {
    for key in ["separator", "seperator"] {
        let (errors, context) = query_context_parser(
            &test_table(),
            &obj(&[(key, s("|"))]),
            ApiType::Rest,
            &[],
            None,
        )
        .unwrap();
        assert!(errors.is_empty(), "{key}");
        assert_eq!(context["separator"], s("|"), "{key}");
        assert!(!context.contains_key("seperator"), "{key}");
    }
}

#[test]
fn accepts_the_misspelled_context_key_but_exports_no_aliases() {
    assert_eq!(SEPARATOR, "separator");
    assert!(search_query_context().contains_key("separator"));
    assert!(!search_query_context().contains_key("seperator"));
    // getFirstIfSeperated / seperateByKeyPrefix are the same functions in
    // Rust (get_first_if_separated / separate_by_key_prefix)
}

// ------------------------------------------------------------------ payload & naming helpers

#[test]
fn remove_context_keys_drops_context_keys() {
    let context = obj(&[
        ("page", JsValue::Number(1.0)),
        ("limit", JsValue::Number(2.0)),
    ]);
    let payload = obj(&[("page", JsValue::Number(3.0)), ("a", JsValue::Number(1.0))]);
    assert_eq!(
        remove_context_keys(&context, &payload),
        obj(&[("a", JsValue::Number(1.0))])
    );
}

#[test]
fn name_rest_endpoint_get_records_builds_paths() {
    let e = name_rest_endpoint_get_records("users", None);
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({ "resourceEndpoint": "/service/users", "uniqueEndpoint": "/service/users/record" })
    );
    assert_eq!(
        name_rest_endpoint_get_records("users", Some("debug")).unique_endpoint,
        "/debug/users/record"
    );
}

#[test]
fn transform_name_for_resolver_namespaces_complex_resources() {
    assert_eq!(transform_name_for_resolver("public_users"), "PublicUsers");
    assert_eq!(
        transform_name_for_resolver("public_a:public_b_c"),
        "PublicA_subquery_PublicBC"
    );
    assert_eq!(get_first_if_separated("a:b", ":"), "a");
    assert_eq!(get_first_if_separated("a", ":"), "a");
}

#[test]
fn context_transformer_parses_rest_context_values() {
    let t = |k: &str, v: &str| context_transformer(k, &s(v)).unwrap();
    assert_eq!(t("separator", "|"), s("|"));
    assert_eq!(t("seperator", "|"), s("|"));
    assert_eq!(t("fields", "a,b"), JsValue::Array(vec![s("a"), s("b")]));
    assert_eq!(
        t("orderBy", "a:desc,b").to_json_string().unwrap(),
        r#"[{"column":"a","order":"desc"},{"column":"b","order":"asc"}]"#
    );
    assert_eq!(t("distinct", "false"), JsValue::Bool(false));
    assert_eq!(t("page", "3"), JsValue::Number(3.0));
    assert_eq!(t("notWhere", ""), JsValue::Bool(true));
    assert_eq!(t("unknown", "x"), JsValue::Bool(false));
}

fn js(v: serde_json::Value) -> JsValue {
    JsValue::from(v)
}

#[test]
fn gql_parse_payload_maps_graphql_and_grpc_search_input() {
    let input = js(json!({
        "equal": { "a": 1 },
        "in": { "b": [1, 2] },
        "not_range": { "c": { "min": 1, "max": 5 } },
        "geo": {
            "radius_pt": { "long": 1, "lat": 2, "meters": 3 },
            "bbox_area": { "xMin": 1, "yMin": 2, "xMax": 3, "yMax": 4 },
            "polygon_area": "POLYGON((0 0,1 1,1 0,0 0))"
        }
    }));
    assert_eq!(
        JsValue::Object(gql_parse_payload(&input, None).unwrap()).to_json_value(),
        json!({
            "a.equal": 1,
            "b.in": [1, 2],
            "c.not_range": [1, 5],
            "pt.geo_radius": [1, 2, 3],
            "area.geo_bbox": [1, 2, 3, 4],
            "area.geo_polygon": "POLYGON((0 0,1 1,1 0,0 0))"
        })
    );
}

#[test]
fn keeps_underscores_in_geo_column_names() {
    let (k, v) = parse_graphql_input(
        "radius_home_pt",
        "geo",
        &js(json!({ "long": 1, "lat": 2, "meters": 3 })),
        ",",
    )
    .unwrap();
    assert_eq!(
        (k.as_str(), v.to_json_value()),
        ("home_pt.geo_radius", json!([1, 2, 3]))
    );
}

#[test]
fn range_input_as_min_max_or_array() {
    let (k, v) =
        parse_graphql_input("a", "range", &js(json!({ "min": 1, "max": 5 })), ",").unwrap();
    assert_eq!((k.as_str(), v.to_json_value()), ("a.range", json!([1, 5])));
    let (k, v) = parse_graphql_input("a", "not_range", &js(json!([1, 5])), ",").unwrap();
    assert_eq!(
        (k.as_str(), v.to_json_value()),
        ("a.not_range", json!([1, 5]))
    );
}

// P9: arrays stay arrays, so an element containing the separator is still
// one value (it was joined and split again)
#[test]
fn keeps_in_not_in_arrays_as_arrays_whatever_the_separator() {
    let out = gql_parse_payload(
        &js(json!({ "in": { "a": [1, 2] }, "not_in": { "b": ["x;y", "z"] } })),
        Some(";"),
    )
    .unwrap();
    assert_eq!(
        JsValue::Object(out).to_json_value(),
        json!({ "a.in": [1, 2], "b.not_in": ["x;y", "z"] })
    );
    let (k, v) = parse_graphql_input("a", "in", &js(json!(["p,q"])), ",").unwrap();
    assert_eq!((k.as_str(), v.to_json_value()), ("a.in", json!(["p,q"])));
}

#[test]
fn search_query_parser_splits_text_lists_but_not_arrays() {
    let validator =
        ResourceValidator::new(IndexMap::from([("handle".to_owned(), Schema::string())]));
    let split = search_query_parser(&validator, &obj(&[("handle.in", s("a,b"))]), None).unwrap();
    assert_eq!(split.components[0].value.to_json_value(), json!(["a", "b"]));
    let kept = search_query_parser(
        &validator,
        &obj(&[("handle.in", js(json!(["a,b", "c"])))]),
        None,
    )
    .unwrap();
    assert_eq!(
        kept.components[0].value.to_json_value(),
        json!(["a,b", "c"])
    );
    let empty = search_query_parser(
        &validator,
        &obj(&[(
            "handle.range",
            JsValue::Array(vec![s("a"), JsValue::Undefined]),
        )]),
        None,
    )
    .unwrap();
    assert_eq!(
        empty.errors[0].error,
        "'handle': 'range' values can't be empty"
    );
}

#[test]
fn string_values_joins_arrays_with_the_separator() {
    let sv = |sep: Option<&str>, v: serde_json::Value| {
        JsValue::Object(string_values(&js(v), sep).unwrap()).to_json_value()
    };
    assert_eq!(
        sv(Some("|"), json!({ "a": [1, 2], "b": "x" })),
        json!({ "a": "1|2", "b": "x" })
    );
    assert_eq!(sv(None, json!({ "a": [1, 2] })), json!({ "a": "1,2" }));
    assert_eq!(
        JsValue::Object(string_values(&JsValue::Undefined, Some(",")).unwrap()).to_json_value(),
        json!({})
    );
}

#[test]
fn wkt_to_geojson_converts_hex_wkb_and_passes_nulls() {
    assert_eq!(
        wkt_to_geojson(&s("0101000000000000000000F03F0000000000000040"))
            .unwrap()
            .to_json_value(),
        json!({ "type": "Point", "coordinates": [1, 2] })
    );
    assert_eq!(wkt_to_geojson(&JsValue::Null).unwrap(), JsValue::Null);
}

// ------------------------------------------------------------------ permissions

#[test]
fn permit_chains_bitwise_crud_flags() {
    assert_eq!(permit().get(), 0);
    assert_eq!(permit().create().get(), PERMIT_CREATE);
    assert_eq!(permit().read().update().get(), PERMIT_READ | PERMIT_UPDATE);
    assert_eq!(permit().delete().get(), PERMIT_DELETE);
    assert_eq!(permit().crud().get(), PERMIT_CRUD);
    assert_eq!(permit().crud().none().get(), 0);
}

#[test]
fn permitted_prefers_resource_permissions() {
    let perms = ServicePermissions {
        system: PERMIT_CRUD,
        resources: extract_permissions(&IndexMap::from([
            ("ro".to_owned(), permit().read()),
            ("none".to_owned(), permit().none()),
        ])),
    };
    assert!(perms.permitted("ro", "search"));
    assert!(!perms.permitted("ro", "create"));
    assert!(!perms.permitted("none", "read"));
    assert!(perms.permitted("other", "delete"));
    assert!(!perms.permitted("other", "bogus"));
}

#[test]
fn supports_return_on_create_and_update_only_for_pg_and_mssql() {
    use crate::config::Client;
    let clients = [
        Client::Pg,
        Client::Mssql,
        Client::Mysql2,
        Client::Sqlite3,
        Client::Oracledb,
        Client::Redshift,
    ];
    let supported: Vec<_> = clients
        .into_iter()
        .filter(|c| c.supports_return())
        .collect();
    assert_eq!(supported, [Client::Pg, Client::Mssql]);
}

// initPostProcessing: the Rust mysql driver returns plain rows, so the
// facade's `init_post_processing` is the identity (PROGRESS decisions,
// prompt 3). Its two cases have no Rust counterpart.

// ------------------------------------------------------------------ protobuf struct encoding

#[test]
fn encode_struct_encodes_every_value_kind() {
    let when = JsValue::Date(1_577_934_245_000.0); // 2020-01-02T03:04:05.000Z
    let input = JsValue::Object(obj(&[
        ("n", JsValue::Number(1.0)),
        ("s", s("x")),
        ("b", JsValue::Bool(true)),
        ("z", JsValue::Null),
        ("u", JsValue::Undefined),
        ("d", when),
        ("o", record(&[("k", s("v"))])),
        ("l", JsValue::Array(vec![JsValue::Number(1.0), s("a")])),
    ]));
    let out = encode_struct(&input).unwrap();
    assert_eq!(
        out.to_json_value(),
        json!({ "fields": {
            "n": { "numberValue": 1 },
            "s": { "stringValue": "x" },
            "b": { "boolValue": true },
            "z": { "nullValue": null },
            "u": {},
            "d": { "stringValue": "2020-01-02T03:04:05.000Z" },
            "o": { "structValue": { "fields": { "k": { "stringValue": "v" } } } },
            "l": { "listValue": { "values": [{ "numberValue": 1 }, { "stringValue": "a" }] } }
        } })
    );
    // `u: { nullValue: undefined }` (JSON drops the undefined member)
    let JsValue::Object(fields) = &out else {
        panic!()
    };
    let JsValue::Object(fields) = &fields["fields"] else {
        panic!()
    };
    assert_eq!(fields["u"], record(&[("nullValue", JsValue::Undefined)]));
    assert_eq!(
        encode_struct(&JsValue::Null).unwrap(),
        record(&[("fields", JsValue::Null)])
    );
}

#[test]
fn encode_struct_rejects_unsupported_values() {
    let input = record(&[("f", JsValue::Buffer(vec![1]))]);
    assert_eq!(
        encode_struct(&input),
        Err(JsThrow("not supported".to_owned()))
    );
}

// P11: JSON columns are google.protobuf.Value
#[test]
fn encode_value_encodes_every_json_value_kind() {
    let enc = |v: serde_json::Value| encode_value(&JsValue::from(v)).unwrap().to_json_value();
    assert_eq!(
        enc(json!({ "a": [1, null, "x", false] })),
        json!({ "structValue": { "fields": { "a": { "listValue": { "values": [
            { "numberValue": 1 },
            { "nullValue": "NULL_VALUE" },
            { "stringValue": "x" },
            { "boolValue": false }
        ] } } } } })
    );
    assert_eq!(
        enc(json!([1, 2])),
        json!({ "listValue": { "values": [{ "numberValue": 1 }, { "numberValue": 2 }] } })
    );
    assert_eq!(enc(json!("abc")), json!({ "stringValue": "abc" }));
    assert_eq!(enc(json!(0)), json!({ "numberValue": 0 }));
    assert_eq!(enc(json!(true)), json!({ "boolValue": true }));
}

#[test]
fn encode_value_leaves_a_sql_null_unset() {
    // JsValue has no bigint, so Node's "cannot encode bigint" case has no
    // Rust counterpart
    assert_eq!(encode_value(&JsValue::Null).unwrap(), JsValue::Null);
    assert_eq!(encode_value(&JsValue::Undefined).unwrap(), JsValue::Null);
}

// ------------------------------------------------------------------ not in the spec

#[test]
fn small_helpers() {
    assert_eq!(append_index("string a", 0), "string a = 1");
    assert_eq!(append_semicolon("x"), "x;");
    assert_eq!(resolve_resource(5).result, 5);
    let rejection = ServiceRejection::new("context_errors", &JsValue::Array(vec![]));
    assert_eq!(
        serde_json::to_string(&rejection).unwrap(),
        r#"{"errorType":"context_errors","error":[]}"#
    );
    let (with, without) = separate_by_key_prefix(&obj(&[(">a", s("1")), ("b", s("2"))]), ">");
    assert_eq!(
        (with, without),
        (obj(&[("a", s("1"))]), obj(&[("b", s("2"))]))
    );
    let split = split_complex_payload(&obj(&[(">a", s("1")), ("]|fields", s("a")), ("b", s("2"))]));
    assert_eq!(split.sub_payload, obj(&[("a", s("1"))]));
    assert_eq!(split.sub_context, obj(&[("|fields", s("a"))]));
    assert_eq!(split.top_payload, obj(&[("b", s("2"))]));
    let expander = validation_expander(&test_keyed_table(), &["mike".to_owned()]);
    assert_eq!(
        expander.meta.unique_key_components,
        ["alpha", "bravo", "charlie"]
    );
    assert_eq!(expander.meta.soft_delete_fields, ["zulu"]);
    assert!(!expander.report.read.contains_key("mike"));
    assert_eq!(
        expander.report.delete.keys().collect::<Vec<_>>(),
        ["alpha", "bravo", "charlie"]
    );
}

// P8: page and limit are whole numbers of 1 or more; anything else is a
// context error whose message explains the rule
fn pagination_validator() -> ResourceValidator {
    ResourceValidator::new(IndexMap::from([("id".to_owned(), Schema::number())]))
}

#[test]
fn pagination_accepts_whole_numbers_of_1_or_more_from_every_interface() {
    for (api_type, page, limit) in [
        (ApiType::Rest, s("2"), s("10")),
        (ApiType::Graphql, js(json!(2)), js(json!(10))),
        (ApiType::Grpc, js(json!(2.0)), js(json!(10))),
    ] {
        let (errors, context) = query_context_parser(
            &pagination_validator(),
            &obj(&[("page", page), ("limit", limit)]),
            api_type,
            &[],
            Some(50.0),
        )
        .unwrap();
        assert!(errors.is_empty(), "{api_type:?}: {errors:?}");
        assert_eq!(
            (context["page"].clone(), context["limit"].clone()),
            (JsValue::Number(2.0), JsValue::Number(10.0)),
            "{api_type:?}"
        );
    }
}

#[test]
fn pagination_rejects_zero_negatives_fractions_and_non_numbers() {
    let rest = ["0", "-1", "1.5", "abc", ""].map(s).to_vec();
    let gql = [0.0, -1.0, 1.5].map(JsValue::Number).to_vec();
    for (api_type, bad) in [(ApiType::Rest, rest), (ApiType::Graphql, gql)] {
        for value in bad {
            let (errors, context) = query_context_parser(
                &pagination_validator(),
                &obj(&[("page", value.clone()), ("limit", value.clone())]),
                api_type,
                &[],
                Some(50.0),
            )
            .unwrap();
            let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
            assert_eq!(fields, ["page", "limit"], "{api_type:?} {value:?}");
            assert!(context["page"].is_undefined());
            assert!(context["limit"].is_undefined());
        }
    }
}

#[test]
fn pagination_error_explains_the_rule_the_value_received_and_the_cap() {
    assert_eq!(
        pagination_error("limit", &s("-1"), Some(250.0)),
        r#"'limit' must be a whole number of 1 or more (received "-1"). Values above 250 are capped at 250."#
    );
    assert_eq!(
        pagination_error("page", &JsValue::Number(0.0), None),
        "'page' must be a whole number of 1 or more (received 0). Pages start at 1."
    );
    assert!(
        pagination_error("limit", &s("x"), None)
            .contains("Values above the service's page limit are capped.")
    );
}

// P12
#[test]
fn cast_number_treats_an_empty_value_as_invalid_not_0() {
    assert!(matches!(cast_number(&s("")), JsValue::String(m) if m.contains("NaN")));
    assert!(matches!(cast_number(&s("  ")), JsValue::String(_)));
    assert_eq!(cast_number(&s("0")), JsValue::Number(0.0));
    assert_eq!(cast_number(&JsValue::Number(0.0)), JsValue::Number(0.0));
}

#[test]
fn context_transformer_combines_repeated_lists_and_lower_cases_directions() {
    assert_eq!(
        context_transformer("fields", &js(json!(["a", "b,c"])))
            .unwrap()
            .to_json_value(),
        json!(["a", "b", "c"])
    );
    assert_eq!(
        context_transformer("orderBy", &js(json!(["a:DESC", "b"])))
            .unwrap()
            .to_json_value(),
        json!([{ "column": "a", "order": "desc" }, { "column": "b", "order": "asc" }])
    );
}

#[test]
fn query_context_parser_rejects_repeated_single_values_and_bad_directions() {
    let (errors, context) = query_context_parser(
        &test_table(),
        &obj(&[
            ("page", js(json!(["1", "2"]))),
            ("fields", js(json!(["alpha", "bravo"]))),
        ]),
        ApiType::Rest,
        &[],
        None,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&errors).unwrap(),
        json!([{ "field": "page", "error": "'page' was sent more than once; it takes a single value" }])
    );
    assert_eq!(context["fields"].to_json_value(), json!(["alpha", "bravo"]));

    let (errors, _) = query_context_parser(
        &test_table(),
        &obj(&[("orderBy", s("alpha:up,bravo:DESC"))]),
        ApiType::Rest,
        &[],
        None,
    )
    .unwrap();
    assert_eq!(
        errors[0].error,
        "'orderBy' direction must be 'asc' or 'desc' (received 'alpha:up')"
    );
}

#[test]
fn search_query_parser_rejects_geo_on_plain_columns_empty_items_and_ignores_null_values() {
    let parsed = search_query_parser(
        &test_table(),
        &obj(&[
            ("charlie", s("")),
            ("alpha.geo_bbox", s("1,2,3,4")),
            ("charlie.in", s("1,,2")),
            ("charlie.null", s("")),
        ]),
        None,
    )
    .unwrap();
    let errors: Vec<&str> = parsed.errors.iter().map(|e| e.error.as_str()).collect();
    assert_eq!(
        errors,
        [
            "'geo_bbox' operation not supported on 'alpha' (not a geometry column)",
            "'charlie': 'in' values can't be empty",
            "'charlie': number conversion failed to provide meaningful value ( = NaN)",
        ]
    );
    // the null component settles first (before Node's first await)
    let ops: Vec<&str> = parsed
        .components
        .iter()
        .map(|c| c.operation.as_str())
        .collect();
    assert_eq!(ops, ["null", "equal"]);
    assert!(parsed.components[0].value.is_undefined());
}

// P5 (the utils part): fragments are expanded, `@skip` / `@include` honoured,
// `__typename` is not a column, duplicates dropped
#[test]
fn extract_selected_fields_expands_fragments_and_skips_meta_fields() {
    use crate::interop::{Fragments, SelectionNode, extract_selected_fields};
    let node = |v: serde_json::Value| -> SelectionNode { serde_json::from_value(v).unwrap() };
    let field_nodes = [node(json!({
        "kind": "Field", "name": "r", "selections": [
            { "kind": "Field", "name": "__typename", "selections": null },
            { "kind": "FragmentSpread", "name": "Meta", "selections": null },
            { "kind": "Field", "name": "data", "selections": [
                { "kind": "Field", "name": "__typename", "selections": null },
                { "kind": "Field", "name": "a", "selections": null },
                { "kind": "FragmentSpread", "name": "Cols", "selections": null },
                { "kind": "InlineFragment", "name": null, "selections": [
                    { "kind": "Field", "name": "a", "selections": null },
                    { "kind": "Field", "name": "c", "selections": null }
                ] },
                { "kind": "Field", "name": "d", "selections": null, "included": false }
            ] }
        ]
    }))];
    let fragments: Fragments = IndexMap::from([
        (
            "Meta".to_owned(),
            vec![node(
                json!({ "kind": "Field", "name": "sql", "selections": null }),
            )],
        ),
        (
            "Cols".to_owned(),
            vec![node(
                json!({ "kind": "Field", "name": "b", "selections": null }),
            )],
        ),
    ]);
    let selected = extract_selected_fields(&field_nodes, &fragments);
    assert_eq!(selected.props, ["sql", "data"]);
    assert_eq!(selected.fields, ["a", "b", "c"]);
}
