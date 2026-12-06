//! Port of `src/graphql/schema.ts` (`gqlTypes` + `gqlSchema`): the SDL text
//! published at `GET /schema`, byte for byte (P-190..P-200), and the same
//! text the executable schema is built from.

use indexmap::{IndexMap, IndexSet};
use service_engine_core::constants::{COMPLEX_RESOLVER_SEPARATOR, NEW_LINE};
use service_engine_core::js::{js_ordered, to_js_string, truthy};
use service_engine_core::naming::transform_name_for_resolver;
use service_engine_core::permissions::subquery_input_resources;
use service_engine_core::service::ServiceState;
use service_engine_core::value::JsValue;

/// A `schema[key]` entry: a list joined with newlines, or a fixed text.
#[derive(Debug, Clone)]
enum Definition {
    Lines(Vec<String>),
    Text(String),
}

impl Definition {
    fn lines(&mut self) -> &mut Vec<String> {
        match self {
            Definition::Lines(l) => l,
            Definition::Text(_) => unreachable!("only list entries are appended to"),
        }
    }
}

fn simple_query(rn: &str) -> String {
    format!(
        "\n        Search{rn}(\n            payload: search{rn}\n            context: inputContext\n            options: serviceInputOptions\n        ): resSearch{rn}\n    "
    )
}

fn complex_query(rn: &str, sub: &str) -> String {
    format!(
        "\n        Search{rn}(\n            payload: search{rn}\n            context: inputContext\n            options: serviceInputOptions\n            subquery: in_subquery_{sub}\n        ): resSearch{rn}\n    "
    )
}

/// `gqlTypes(...)`: `query`, `mutation` and the other definitions in order.
fn gql_types(
    state: &ServiceState,
    to_schema_scalar: &dyn Fn(&str) -> &'static str,
) -> (Vec<String>, Vec<String>, IndexMap<String, Definition>) {
    let supports_return = state.supports_return;
    let mut query: Vec<String> = Vec::new();
    let mut mutation: Vec<String> = Vec::new();
    // `schema` starts as `{ query: [], mutation: [] }`; those two keys are
    // tracked separately but count for `before`
    let mut schema: IndexMap<String, Definition> = IndexMap::new();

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
        let before: IndexSet<String> = schema.keys().cloned().collect();
        let Some(resource) = state.resources.get(name) else {
            continue;
        };
        let report = &resource.expander.report.search;
        let has_geo = report.values().any(|r| r.geoquery_type.is_some());
        let rn = transform_name_for_resolver(name);

        schema.insert(format!("type {rn}"), Definition::Lines(Vec::new()));
        schema.insert(format!("input keys{rn}"), Definition::Lines(Vec::new()));
        schema.insert(format!("input in{rn}"), Definition::Lines(Vec::new()));
        schema.insert(format!("input in_arr_{rn}"), Definition::Lines(Vec::new()));
        schema.insert(format!("input in_range{rn}"), Definition::Lines(Vec::new()));
        if has_geo {
            schema.insert(format!("input st_{rn}"), Definition::Lines(Vec::new()));
        }
        schema.insert(format!("input input{rn}"), Definition::Lines(Vec::new()));

        let columns = &state.db_resources[name];
        let mut keyed = false;
        for (field, record) in js_ordered(columns) {
            let get = |k: &str| record.get(k).cloned().unwrap_or(JsValue::Undefined);
            let scalar = to_schema_scalar(&to_js_string(&get("type")));
            let notnull = truthy(&get("notnull"));
            let primarykey = truthy(&get("primarykey"));
            keyed |= primarykey;
            let geo = report.get(field).is_some_and(|r| r.geoquery_type.is_some());

            schema[&format!("input in{rn}")]
                .lines()
                .push(format!("{field}: {scalar}"));
            schema[&format!("input in_arr_{rn}")]
                .lines()
                .push(format!("{field}: [{scalar}]"));
            if scalar != "Boolean" {
                let range = if scalar == "String" {
                    "in_range_string"
                } else {
                    "in_range_float"
                };
                schema[&format!("input in_range{rn}")]
                    .lines()
                    .push(format!("{field}: {range}"));
            }
            if has_geo && geo {
                let st = schema[&format!("input st_{rn}")].lines();
                st.push(format!("radius_{field}: st_radius"));
                st.push(format!("bbox_{field}: st_bbox"));
                st.push(format!("polygon_{field}: String"));
            }
            schema[&format!("type {rn}")].lines().push(format!(
                "{field}: {scalar}{}",
                if notnull { "!" } else { "" }
            ));
            schema[&format!("input input{rn}")]
                .lines()
                .push(format!("{field}: {scalar}"));
            if primarykey {
                schema[&format!("input keys{rn}")]
                    .lines()
                    .push(format!("{field}: {scalar}"));
            }
        }

        let sub = rn.contains(COMPLEX_RESOLVER_SEPARATOR).then(|| {
            rn.split(COMPLEX_RESOLVER_SEPARATOR)
                .nth(1)
                .unwrap_or_default()
                .to_owned()
        });
        if let Some(sub) = &sub {
            schema.insert(
                format!("input in_subquery_{sub}"),
                Definition::Lines(vec![
                    format!("payload: in{sub}"),
                    "context: inputContext".to_owned(),
                ]),
            );
        }

        let mut interfaces: Vec<String> = [
            ("equal", "in"),
            ("gt", "in"),
            ("gte", "in"),
            ("lt", "in"),
            ("lte", "in"),
            ("not", "in"),
            ("null", "in"),
            ("not_null", "in"),
            ("like", "in"),
            ("in", "in_arr_"),
            ("not_in", "in_arr_"),
            ("range", "in_range"),
            ("not_range", "in_range"),
            ("geo", "st_"),
        ]
        .iter()
        .map(|(op, prefix)| format!("{op}: {prefix}{rn}"))
        .collect();
        if !has_geo {
            interfaces.retain(|i| !i.starts_with("geo"));
        }
        schema.insert(format!("input search{rn}"), Definition::Lines(interfaces));

        if permit.search {
            query.push(match &sub {
                Some(sub) => complex_query(&rn, sub),
                None => simple_query(&rn),
            });
        }
        if permit.create {
            let response = if supports_return {
                format!("resCreate{rn}")
            } else {
                "NonReturningSuccessResponse".to_owned()
            };
            mutation.push(format!(
                "\n          Create{rn}(\n              payload: [input{rn}!]!\n          ): {response}\n      "
            ));
            schema.insert(
                format!("type resCreate{rn}"),
                Definition::Text(format!("\n          sql: String\n          debug: JSONB\n          data: [{rn}]\n      ")),
            );
        }
        if permit.read {
            schema.insert(
                format!("type resRead{rn}"),
                Definition::Text(format!(
                    "\n          sql: String\n          debug: JSONB\n          data: {rn}\n      "
                )),
            );
        }
        if permit.update {
            schema.insert(
                format!("type resUpdate{rn}"),
                Definition::Text(format!(
                    "\n          sql: String\n          debug: JSONB\n          data: {rn}\n      "
                )),
            );
        }
        if permit.delete {
            schema.insert(
                format!("type resDelete{rn}"),
                Definition::Text("\n          sql: String\n          debug: JSONB\n          data: Float\n      ".to_owned()),
            );
        }
        if permit.search {
            schema.insert(
                format!("type resSearch{rn}"),
                Definition::Text(format!(
                    "\n          sql: String\n          debug: JSONB\n          count: Float\n          data: [{rn}]\n      "
                )),
            );
        }

        if keyed {
            if permit.read {
                query.push(format!(
                    "\n            Read{rn}(\n                payload: keys{rn}!\n            ): resRead{rn}\n        "
                ));
            }
            if permit.update {
                let response = if supports_return {
                    format!("resUpdate{rn}")
                } else {
                    "NonReturningSuccessResponse".to_owned()
                };
                mutation.push(format!(
                    "\n            Update{rn}(\n                keys: keys{rn}!,\n                payload: in{rn}!\n            ): {response}\n        "
                ));
            }
            if permit.delete {
                mutation.push(format!(
                    "\n            Delete{rn}(\n                payload: keys{rn}!\n            ): resDelete{rn}\n        "
                ));
            }
        } else {
            for key in [
                format!("input keys{rn}"),
                format!("type resRead{rn}"),
                format!("type resUpdate{rn}"),
                format!("type resDelete{rn}"),
            ] {
                schema.shift_remove(&key);
            }
        }

        if !permit.any {
            let keep = format!("input in{rn}");
            let added: Vec<String> = schema
                .keys()
                .filter(|k| !before.contains(*k) && **k != keep)
                .cloned()
                .collect();
            for key in added {
                schema.shift_remove(&key);
            }
        }
    }
    (query, mutation, schema)
}

/// `gqlSchema(...).typeDefsString`: the complete SDL.
pub fn type_defs(state: &ServiceState, to_schema_scalar: &dyn Fn(&str) -> &'static str) -> String {
    let (query, mutation, other) = gql_types(state, to_schema_scalar);
    let items: Vec<String> = other
        .iter()
        .map(|(name, def)| {
            let body = match def {
                Definition::Lines(lines) => lines.join(NEW_LINE),
                Definition::Text(text) => text.clone(),
            };
            format!("\n      {name} {{\n          {body}\n      }}\n    ")
        })
        .collect();
    let type_defs = format!(
        "\n        type Query {{\n            service_healthz: serviceAppHealthz\n            {}\n        }}\n\n        type serviceAppMetadata {{\n          appShortName: String\n          title: String\n          description: String\n          termsOfService: String\n          name: String\n          email: String\n          url: String\n          servers: [String]\n          appName: String\n          routerPrefix: String\n        }}\n\n        type serviceAppDataBaseInfo {{\n          dialect: String\n          version: String\n          pageLimit: Float\n        }}\n\n        type NonReturningSuccessResponseData {{\n          success: Boolean\n        }}\n\n        type NonReturningSuccessResponse {{\n          sql: String\n          debug: JSONB\n          data: NonReturningSuccessResponseData\n        }}\n\n        type serviceAppHealthz {{\n            serviceVersion: String\n            timestamp: Float\n            metadata: serviceAppMetadata\n            db_info: serviceAppDataBaseInfo\n        }}\n\n        input in_range_string {{\n          min: String\n          max: String\n        }}\n\n        input in_range_float {{\n          min: Float\n          max: Float\n        }}\n\n        input st_radius {{\n          long: Float\n          lat: Float\n          meters: Float\n        }}\n\n        input st_bbox {{\n          xMin: Float\n          yMin: Float\n          xMax: Float\n          yMax: Float\n        }}\n\n        input inputContext {{\n          separator: String\n          seperator: String @deprecated(reason: \"misspelled; use separator\")\n          notWhere: Boolean\n          statementContext: String\n          orderBy: String\n          distinct: Boolean\n          page: Float\n          limit: Float\n        }}\n\n\n        input serviceInputOptions {{\n          count: Boolean\n        }}\n        type serviceResponseBase {{\n          count: Float\n          sql: String\n          debug: JSONB\n        }}\n\n        scalar serviceCoordinates\n\n        type servicePointGeometry {{\n            type: String!\n            coordinates: serviceCoordinates!\n        }}\n\n        # these are for jsonb cases where you do not care to fully type\n        scalar JSONB\n\n\n        {}\n\n    ",
        query.join(NEW_LINE),
        items.join(NEW_LINE)
    );
    if mutation.is_empty() {
        return type_defs;
    }
    let mutation_schema = format!(
        "\n        type Mutation {{\n            {}\n        }}\n    ",
        mutation.join(NEW_LINE)
    );
    [type_defs, NEW_LINE.to_owned(), mutation_schema].join(NEW_LINE)
}
