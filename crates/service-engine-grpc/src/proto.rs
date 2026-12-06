//! Port of `src/grpc/proto.ts` (`grpcTypes` + `grpcSchema`): the `.proto`
//! text published at `GET /proto`, byte for byte (P-202..P-206).

use indexmap::{IndexMap, IndexSet};
use service_engine_core::constants::{COMPLEX_RESOLVER_SEPARATOR, NEW_LINE};
use service_engine_core::js::{js_ordered, to_js_string, truthy};
use service_engine_core::naming::transform_name_for_resolver;
use service_engine_core::permissions::subquery_input_resources;
use service_engine_core::service::ServiceState;
use service_engine_core::value::JsValue;

/// `searchMessage(ResourceName)`
fn search_message(rn: &str) -> Vec<String> {
    vec![
        format!("repeated {rn} data"),
        "optional int32 count".to_owned(),
    ]
}

/// `grpcTypes(...)`: messages (in order) and service methods.
fn grpc_types(
    state: &ServiceState,
    to_proto_scalar: &dyn Fn(&str) -> &'static str,
) -> (IndexMap<String, Vec<String>>, Vec<String>) {
    let supports_return = state.supports_return;
    let mut messages: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut services: Vec<String> = Vec::new();
    let names: Vec<String> = js_ordered(&state.db_resources)
        .into_iter()
        .map(|(k, _)| k.clone())
        .collect();
    let inputs_only: IndexSet<String> = subquery_input_resources(|n| state.publication(n), &names)
        .into_iter()
        .collect();

    for name in &names {
        let permit = state.publication(name);
        if !permit.any && !inputs_only.contains(name) {
            continue;
        }
        let before: IndexSet<String> = messages.keys().cloned().collect();
        let Some(resource) = state.resources.get(name) else {
            continue;
        };
        let report = &resource.expander.report.search;
        let has_geo = report.values().any(|r| r.geoquery_type.is_some());
        let rn = transform_name_for_resolver(name);

        messages.insert(format!("resSearch{rn}"), search_message(&rn));
        messages.insert(
            format!("resCreate{rn}"),
            vec![search_message(&rn)[0].clone()],
        );
        for key in [
            rn.clone(),
            format!("keys{rn}"),
            format!("in{rn}"),
            format!("in_arr_{rn}"),
            format!("in_range{rn}"),
        ] {
            messages.insert(key, Vec::new());
        }
        if has_geo {
            messages.insert(format!("st_{rn}"), Vec::new());
        }
        messages.insert(format!("input{rn}"), Vec::new());

        let mut keyed = false;
        for (field, record) in js_ordered(&state.db_resources[name]) {
            let get = |k: &str| record.get(k).cloned().unwrap_or(JsValue::Undefined);
            let scalar = to_proto_scalar(&to_js_string(&get("type")));
            let primarykey = truthy(&get("primarykey"));
            keyed |= primarykey;
            let geo = report.get(field).is_some_and(|r| r.geoquery_type.is_some());
            messages[&format!("in{rn}")].push(format!("optional {scalar} {field}"));
            messages[&format!("in_arr_{rn}")].push(format!("repeated {scalar} {field}"));
            // the check is against "Boolean", which proto scalars never are
            if scalar != "Boolean" {
                let range = if scalar == "string" {
                    "string"
                } else {
                    "float"
                };
                messages[&format!("in_range{rn}")].push(format!("repeated {range} {field}"));
            }
            if has_geo && geo {
                let st = &mut messages[&format!("st_{rn}")];
                st.push(format!("optional st_radius radius_{field}"));
                st.push(format!("optional st_bbox bbox_{field}"));
                st.push(format!("optional string polygon_{field}"));
            }
            messages[&rn].push(format!("optional {scalar} {field}"));
            // json and geometry as input are strings, to get validated and
            // stored correctly (P11)
            let input = if scalar == "google.protobuf.Struct" || scalar == "google.protobuf.Value" {
                "string"
            } else {
                scalar
            };
            messages[&format!("input{rn}")].push(format!("optional {input} {field}"));
            if primarykey {
                messages[&format!("keys{rn}")].push(format!("optional {scalar} {field}"));
            }
        }

        let mut interfaces: Vec<String> = [
            ("in", "equal"),
            ("in", "gt"),
            ("in", "gte"),
            ("in", "lt"),
            ("in", "lte"),
            ("in", "not"),
            ("in", "like"),
            ("in", "null"),
            ("in", "not_null"),
            ("in_arr_", "in"),
            ("in_arr_", "not_in"),
            ("in_range", "range"),
            ("in_range", "not_range"),
            ("st_", "geo"),
        ]
        .iter()
        .map(|(prefix, op)| format!("optional {prefix}{rn} {op}"))
        .collect();
        if !has_geo {
            interfaces.retain(|i| !i.ends_with("geo"));
        }
        messages.insert(format!("search{rn}"), interfaces);

        if permit.search {
            let mut args = vec![
                format!("optional search{rn} payload"),
                "optional inputContext context".to_owned(),
                "optional serviceInputOptions options".to_owned(),
            ];
            if rn.contains(COMPLEX_RESOLVER_SEPARATOR) {
                let sub = rn
                    .split(COMPLEX_RESOLVER_SEPARATOR)
                    .nth(1)
                    .unwrap_or_default();
                args.push(format!("optional search{sub} subquery"));
            }
            messages.insert(format!("args_search_{rn}"), args);
            services.push(format!(
                "rpc Search{rn}(args_search_{rn}) returns (resSearch{rn})"
            ));
        }
        if permit.create {
            let response = if supports_return {
                format!("resCreate{rn}")
            } else {
                "NonReturningSuccessResponse".to_owned()
            };
            services.push(format!(
                "rpc Create{rn}(args_create_{rn}) returns ({response})"
            ));
            messages.insert(
                format!("args_create_{rn}"),
                vec![format!("repeated input{rn} payload")],
            );
        }
        if keyed {
            if permit.read {
                services.push(format!("rpc Read{rn}(keys{rn}) returns ({rn})"));
            }
            if permit.update {
                let response = if supports_return {
                    rn.clone()
                } else {
                    "NonReturningSuccessResponse".to_owned()
                };
                messages.insert(
                    format!("args_update_{rn}"),
                    vec![
                        format!("optional keys{rn} keys"),
                        format!("optional input{rn} payload"),
                    ],
                );
                services.push(format!(
                    "rpc Update{rn}(args_update_{rn}) returns ({response})"
                ));
            }
            if permit.delete {
                services.push(format!("rpc Delete{rn}(keys{rn}) returns (res_float)"));
            }
        } else {
            messages.shift_remove(&format!("keys{rn}"));
        }

        if !permit.any {
            let keep = [
                format!("search{rn}"),
                format!("in{rn}"),
                format!("in_arr_{rn}"),
                format!("in_range{rn}"),
                format!("st_{rn}"),
            ];
            let added: Vec<String> = messages
                .keys()
                .filter(|k| !before.contains(*k) && !keep.contains(k))
                .cloned()
                .collect();
            for key in added {
                messages.shift_remove(&key);
            }
        }
    }
    (messages, services)
}

/// `grpcSchema(...).protoString`
pub fn proto_string(
    state: &ServiceState,
    to_proto_scalar: &dyn Fn(&str) -> &'static str,
) -> String {
    let (messages, mut services) = grpc_types(state, to_proto_scalar);
    let items: Vec<String> = messages
        .iter()
        .map(|(name, lines)| {
            let body = lines
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{l} = {};", i + 1))
                .collect::<Vec<_>>()
                .join(NEW_LINE);
            format!("\n      message {name} {{\n          {body}\n      }}\n    ")
        })
        .collect();
    services.push("rpc service_healthz(no_args) returns (serviceAppHealthz)".to_owned());
    let services = services
        .iter()
        .map(|s| format!("{s};"))
        .collect::<Vec<_>>()
        .join(NEW_LINE);
    let app = &state.app_short_name;
    format!(
        "\n\n      syntax = \"proto3\";\n\n      package service;\n\n      import \"google/protobuf/struct.proto\";\n\n      service {app} {{\n        {services}\n      }}\n\n      message no_args {{\n\n      }}\n\n      message res_float {{\n        optional float number = 1;\n      }}\n\n\n      message serviceAppMetadata {{\n        string appShortName = 1;\n        string title = 2;\n        string description = 3;\n        string termsOfService = 4;\n        string name = 5;\n        string email = 6;\n        string url = 7;\n        repeated string servers = 8;\n        string appName = 9;\n        string routerPrefix = 10;\n      }}\n\n      message serviceAppDataBaseInfo {{\n        string dialect = 1;\n        string version = 2;\n      }}\n\n\n      message NonReturningSuccessResponse {{\n        optional bool success = 1;\n      }}\n\n      message serviceAppHealthz {{\n        optional string serviceVersion = 1;\n        optional float timestamp = 2;\n        optional serviceAppMetadata metadata = 3;\n        optional serviceAppDataBaseInfo db_info = 4;\n      }}\n\n\n\n\n\n      message in_range_string {{\n        optional string min = 1;\n        optional string max = 2;\n      }}\n\n      message in_range_float {{\n        optional float min = 1;\n        optional float max = 2;\n      }}\n\n      message st_radius {{\n        optional float long = 1;\n        optional float lat = 2;\n        optional float meters = 3;\n      }}\n\n      message st_bbox {{\n        optional float xMin = 1;\n        optional float yMin = 2;\n        optional float xMax = 3;\n        optional float yMax = 4;\n      }}\n\n      message inputContext {{\n        optional string separator = 1;\n        optional bool notWhere = 2;\n        optional string statementContext = 3;\n        optional string orderBy = 4;\n        optional float page = 5;\n        optional float limit = 6;\n        optional string fields = 7;\n        optional bool distinct = 8;\n      }}\n\n\n      message serviceInputOptions {{\n        optional bool count = 1;\n      }}\n\n      message servicePointGeometry {{\n        optional string type = 1;\n        optional string coordinates = 2;\n      }}\n\n      {}\n\n    ",
        items.join(NEW_LINE)
    )
}
