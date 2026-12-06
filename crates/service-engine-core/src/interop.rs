//! Helpers the GraphQL and gRPC layers share with `utils.ts`:
//! `encodeStruct` (`src/utils.ts:1179-1232`, P-209) and
//! `extractSelectedFields` (`src/utils.ts:878-910`, P-187). Both are kept
//! protocol-neutral here: the struct encoding is the plain JS object
//! `@grpc/proto-loader` receives, and the selection tree is a minimal model
//! of the graphql-js AST the resolver reads. Pinned by the `encodeStruct`
//! and `extractSelectedFields` goldens in `parity/fixtures/utils.json`.

use indexmap::{IndexMap, IndexSet};

use crate::js::{JsThrow, date_to_json, object_entries, truthy};
use crate::value::JsValue;

fn one(key: &str, value: JsValue) -> JsValue {
    JsValue::Object(IndexMap::from([(key.to_owned(), value)]))
}

/// `encodeStructField(data, key)` for the member's value.
pub fn encode_struct_value(value: &JsValue) -> Result<JsValue, JsThrow> {
    Ok(match value {
        // `{ nullValue: value }`: null stays null, undefined stays undefined
        JsValue::Null | JsValue::Undefined => one("nullValue", value.clone()),
        JsValue::Object(_) => one("structValue", one("fields", encode_struct_fields(value)?)),
        JsValue::Array(items) => one(
            "listValue",
            one(
                "values",
                JsValue::Array(
                    items
                        .iter()
                        .map(encode_struct_value)
                        .collect::<Result<_, _>>()?,
                ),
            ),
        ),
        JsValue::Number(_) => one("numberValue", value.clone()),
        JsValue::Bool(_) => one("boolValue", value.clone()),
        JsValue::String(_) => one("stringValue", value.clone()),
        JsValue::Date(ms) => one("stringValue", date_to_json(*ms)),
        // `[object Uint8Array]`
        JsValue::Buffer(_) => return Err(JsThrow("not supported".to_owned())),
    })
}

/// `encodeStructFields(data)`: every own key (JS order).
pub fn encode_struct_fields(data: &JsValue) -> Result<JsValue, JsThrow> {
    let mut fields = IndexMap::new();
    for (key, value) in object_entries(data)? {
        fields.insert(key, encode_struct_value(&value)?);
    }
    Ok(JsValue::Object(fields))
}

/// `encodeStruct(data)`: `{ fields: data ? encodeStructFields(data) : data }`.
pub fn encode_struct(data: &JsValue) -> Result<JsValue, JsThrow> {
    let fields = if truthy(data) {
        encode_struct_fields(data)?
    } else {
        data.clone()
    };
    Ok(one("fields", fields))
}

/// `encodeValue(value)` (P11): any JSON value as the plain object of a
/// `google.protobuf.Value` (`structValue`, `listValue`, `stringValue`,
/// `numberValue`, `boolValue`, `nullValue: "NULL_VALUE"` for a nested
/// null). A SQL NULL (`null` / `undefined`) returns `null`, leaving the
/// optional field unset.
pub fn encode_value(value: &JsValue) -> Result<JsValue, JsThrow> {
    fn encode(v: &JsValue) -> Result<JsValue, JsThrow> {
        Ok(match v {
            JsValue::Null | JsValue::Undefined => {
                one("nullValue", JsValue::String("NULL_VALUE".to_owned()))
            }
            JsValue::Array(items) => one(
                "listValue",
                one(
                    "values",
                    JsValue::Array(items.iter().map(encode).collect::<Result<_, _>>()?),
                ),
            ),
            JsValue::Number(_) => one("numberValue", v.clone()),
            JsValue::Bool(_) => one("boolValue", v.clone()),
            JsValue::String(_) => one("stringValue", v.clone()),
            // typeof "object": `Object.entries` of the value
            JsValue::Object(_) | JsValue::Date(_) | JsValue::Buffer(_) => {
                let mut fields = IndexMap::new();
                for (key, item) in object_entries(v)? {
                    fields.insert(key, encode(&item)?);
                }
                one("structValue", one("fields", JsValue::Object(fields)))
            }
        })
    }
    match value {
        JsValue::Null | JsValue::Undefined => Ok(JsValue::Null),
        other => encode(other),
    }
}

/// graphql-js `SelectionNode` kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub enum SelectionKind {
    Field,
    FragmentSpread,
    InlineFragment,
}

fn included_by_default() -> bool {
    true
}

/// The parts of a graphql-js selection node `extractSelectedFields` reads.
/// `name` is the field name (not the alias) or the fragment name; inline
/// fragments have none. `selections` is `None` without a selection set.
/// `included` is the outcome of the node's `@skip` / `@include` directives
/// (evaluated with the request's variables by the GraphQL layer).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SelectionNode {
    pub kind: SelectionKind,
    pub name: Option<String>,
    pub selections: Option<Vec<SelectionNode>>,
    #[serde(default = "included_by_default")]
    pub included: bool,
}

/// The named fragments of the request (`info.fragments`): name -> the
/// fragment's selections.
pub type Fragments = IndexMap<String, Vec<SelectionNode>>;

/// `{ props, fields }` of `extractSelectedFields(info)`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct SelectedFields {
    /// the response fields selected (data, sql, count, debug)
    pub props: Vec<String>,
    /// the columns selected inside `data`
    pub fields: Vec<String>,
}

/// `collectSelections(selectionSet, info, visit)`: the fields a selection
/// set asks for, the way GraphQL execution collects them. Named and inline
/// fragments are expanded, excluded nodes (`@skip` / `@include`) are left
/// out, and so are meta fields (`__typename`). A spread of an unknown
/// fragment selects nothing.
fn collect_selections<'a>(
    selections: Option<&'a [SelectionNode]>,
    fragments: &'a Fragments,
    visit: &mut dyn FnMut(&'a SelectionNode),
) {
    for selection in selections.unwrap_or_default() {
        if !selection.included {
            continue;
        }
        match selection.kind {
            SelectionKind::Field => {
                if !selection
                    .name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("__"))
                {
                    visit(selection);
                }
            }
            SelectionKind::InlineFragment => {
                collect_selections(selection.selections.as_deref(), fragments, visit);
            }
            SelectionKind::FragmentSpread => {
                if let Some(fragment) = selection.name.as_ref().and_then(|n| fragments.get(n)) {
                    collect_selections(Some(fragment), fragments, visit);
                }
            }
        }
    }
}

/// `extractSelectedFields(info)` over `info.fieldNodes` and `info.fragments`
/// (P5): `props` are the response fields selected, `fields` the columns
/// selected inside `data`. Fragments are expanded at both levels,
/// `__typename` is not a column, aliases resolve to the field name, and
/// duplicates are dropped (first occurrence order).
pub fn extract_selected_fields(
    field_nodes: &[SelectionNode],
    fragments: &Fragments,
) -> SelectedFields {
    let mut props: IndexSet<String> = IndexSet::new();
    let mut fields: IndexSet<String> = IndexSet::new();
    for field_node in field_nodes {
        collect_selections(field_node.selections.as_deref(), fragments, &mut |prop| {
            let name = prop.name.clone().unwrap_or_default();
            if name == "data" {
                collect_selections(prop.selections.as_deref(), fragments, &mut |column| {
                    fields.insert(column.name.clone().unwrap_or_default());
                });
            }
            props.insert(name);
        });
    }
    SelectedFields {
        props: props.into_iter().collect(),
        fields: fields.into_iter().collect(),
    }
}
