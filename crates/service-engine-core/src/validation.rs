//! Joi replacement (`src/validation.ts`, `src/utils.ts:105-271,560-612,
//! 661-733`, PARITY §8). Validators are data built from the dialect type
//! maps.
//!
//! Joi 18 with the defaults Node uses (`convert: true`, `abortEarly: true`):
//! `string` (+ `max`), `number` (+ `integer`), `boolean` (+ `truthy` /
//! `falsy`), `invalid(Symbol)` markers, `required`, objects and
//! `Joi.array().items(...)`. Those are the only rules any dialect's
//! `joiBase` produces (checked over every recorded survey). Error output is
//! Joi's `ValidationError` JSON byte for byte: messages, `path` (keys and
//! array indices), `label`, and `context` member order. It is pinned by
//! `parity/fixtures/validation.json` and by replaying all 140 recorded
//! `validation_error` bodies (`validation/tests.rs`).
//!
//! A Joi object keeps its children twice: `$_terms.keys` (what validation
//! checks) and `_ids._byKey` (what `modifyValidator`, `validatorInspector`
//! and the search/context parsers read). [`ResourceValidator`] keeps both
//! views. Until Node `e2afc40` (P25) `modifyValidator` deleted from `_ids`
//! only, so a "removed" field was still accepted in payloads (PARITY P-143,
//! P-253); it now prunes both, so a create-/update-disabled field is
//! rejected as unknown (`object.unknown`). The delete schema keeps only the
//! key but accepts (and ignores) other fields with `.unknown(true)`.

pub mod expander;
mod joi;
#[cfg(test)]
mod tests;

use indexmap::{IndexMap, IndexSet};

use crate::value::JsValue;

pub use expander::{
    Operations, ValidationExpander, ValidationMeta, gen_database_resource_validators,
    joi_key_component, joi_required, modify_validator, validate_for, validation_expander,
    validator_inspector,
};

/// Markers Node attaches with `.invalid(Symbol)` (`src/const.ts:106-136`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Marker {
    Json,
    GeoQuery,
    GeoPoint,
    GeoLine,
    GeoLseg,
    GeoBox,
    GeoPath,
    GeoPolygon,
    GeoCircle,
    SoftDelete,
    UniqueKeyComponent,
    UpdateDisabled,
    CreateRequired,
    CreateDisabled,
}

impl Marker {
    /// The Node `Symbol` description (`Symbol("geoquery-point")` etc.).
    pub fn description(self) -> &'static str {
        match self {
            Marker::Json => "json",
            Marker::GeoQuery => "geoquery",
            Marker::GeoPoint => "geoquery-point",
            Marker::GeoLine => "geoquery-line",
            Marker::GeoLseg => "geoquery-lseg",
            Marker::GeoBox => "geoquery-box",
            Marker::GeoPath => "geoquery-path",
            Marker::GeoPolygon => "geoquery-polygon",
            Marker::GeoCircle => "geoquery-circle",
            Marker::SoftDelete => "soft_delete",
            Marker::UniqueKeyComponent => "symbol_unique_key_component",
            Marker::UpdateDisabled => "update_disabled",
            Marker::CreateRequired => "create_required",
            Marker::CreateDisabled => "create_disabled",
        }
    }

    /// The `SYMBOL_*` export each marker stands for.
    pub fn export_name(self) -> &'static str {
        match self {
            Marker::Json => "SYMBOL_JSON",
            Marker::GeoQuery => "SYMBOL_GEOQUERY",
            Marker::GeoPoint => "SYMBOL_GEOQUERY_POINT",
            Marker::GeoLine => "SYMBOL_GEOQUERY_LINE",
            Marker::GeoLseg => "SYMBOL_GEOQUERY_LSEG",
            Marker::GeoBox => "SYMBOL_GEOQUERY_BOX",
            Marker::GeoPath => "SYMBOL_GEOQUERY_PATH",
            Marker::GeoPolygon => "SYMBOL_GEOQUERY_POLYGON",
            Marker::GeoCircle => "SYMBOL_GEOQUERY_CIRCLE",
            Marker::SoftDelete => "SYMBOL_SOFT_DELETE",
            Marker::UniqueKeyComponent => "SYMBOL_UNIQUE_KEY_COMPONENT",
            Marker::UpdateDisabled => "SYMBOL_UPDATE_DISABLED",
            Marker::CreateRequired => "SYMBOL_CREATE_REQUIRED",
            Marker::CreateDisabled => "SYMBOL_CREATE_DISABLED",
        }
    }

    pub const ALL: [Marker; 14] = [
        Marker::Json,
        Marker::GeoQuery,
        Marker::GeoPoint,
        Marker::GeoLine,
        Marker::GeoLseg,
        Marker::GeoBox,
        Marker::GeoPath,
        Marker::GeoPolygon,
        Marker::GeoCircle,
        Marker::SoftDelete,
        Marker::UniqueKeyComponent,
        Marker::UpdateDisabled,
        Marker::CreateRequired,
        Marker::CreateDisabled,
    ];
}

/// `JOI_UNIQUE_KEY_COMPONENT_STRING` (`src/validation.ts`).
pub fn joi_unique_key_component_string() -> Schema {
    Schema::string().invalid([Marker::UniqueKeyComponent])
}
/// `JOI_UNIQUE_KEY_COMPONENT_NUMBER`
pub fn joi_unique_key_component_number() -> Schema {
    Schema::number().invalid([Marker::UniqueKeyComponent])
}
/// `JOI_UNIQUE_KEY_COMPONENT_BOOLEAN`
pub fn joi_unique_key_component_boolean() -> Schema {
    Schema::boolean().invalid([Marker::UniqueKeyComponent])
}
/// `JOI_GEOFIELD_POINT`
pub fn joi_geofield_point() -> Schema {
    Schema::number().invalid([Marker::GeoQuery, Marker::GeoPoint])
}
/// `JOI_GEOFIELD_POLYGON`
pub fn joi_geofield_polygon() -> Schema {
    Schema::number().invalid([Marker::GeoQuery, Marker::GeoPolygon])
}

/// Joi schema `type`, serialized as Node reports it (`"string"` etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SchemaKind {
    String,
    Number,
    Boolean,
}

/// One column's validator (a Joi schema).
#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    pub kind: SchemaKind,
    /// `.integer()`
    pub integer: bool,
    /// `.max(n)` on strings (UTF-16 length)
    pub max_length: Option<usize>,
    /// `.truthy(...)` / `.falsy(...)` (sqlite booleans)
    pub truthy: Vec<JsValue>,
    pub falsy: Vec<JsValue>,
    /// `.invalid(Symbol, ...)`: never match a value, only carry meaning
    pub markers: Vec<Marker>,
    /// `_flags.presence === "required"`
    pub required: bool,
    /// SQLite's `viewExpressionValue` custom rule (P29): a string that is a
    /// canonical number (`"2"`, `"-1"`, `"2.5"`) validates as that number.
    /// The published type stays `string`.
    pub canonical_numbers: bool,
}

impl Schema {
    pub fn new(kind: SchemaKind) -> Self {
        Self {
            kind,
            integer: false,
            max_length: None,
            truthy: Vec::new(),
            falsy: Vec::new(),
            markers: Vec::new(),
            required: false,
            canonical_numbers: false,
        }
    }

    pub fn string() -> Self {
        Self::new(SchemaKind::String)
    }
    pub fn number() -> Self {
        Self::new(SchemaKind::Number)
    }
    pub fn boolean() -> Self {
        Self::new(SchemaKind::Boolean)
    }
    /// `.integer()`
    pub fn integer(mut self) -> Self {
        self.integer = true;
        self
    }
    /// `.max(n)`
    pub fn max(mut self, n: usize) -> Self {
        self.max_length = Some(n);
        self
    }
    /// `.truthy(...values)`
    pub fn truthy(mut self, values: impl IntoIterator<Item = JsValue>) -> Self {
        self.truthy.extend(values);
        self
    }
    /// `.falsy(...values)`
    pub fn falsy(mut self, values: impl IntoIterator<Item = JsValue>) -> Self {
        self.falsy.extend(values);
        self
    }
    /// `.invalid(...symbols)`
    pub fn invalid(mut self, markers: impl IntoIterator<Item = Marker>) -> Self {
        for m in markers {
            if !self.markers.contains(&m) {
                self.markers.push(m);
            }
        }
        self
    }
    /// `.custom(viewExpressionValue)` (SQLite views, P29): canonical
    /// numbers in a string become numbers; see [`Schema::canonical_numbers`].
    pub fn canonical_numbers(mut self) -> Self {
        self.canonical_numbers = true;
        self
    }
    /// `.required()`
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn has(&self, marker: Marker) -> bool {
        self.markers.contains(&marker)
    }

    /// `schema.validateAsync(value)` with Joi defaults (`convert: true`,
    /// `abortEarly: true`) (P-140): the converted value, or the error with
    /// `_original` set to `value`.
    pub fn validate(&self, value: &JsValue) -> Result<JsValue, Box<ValidationError>> {
        self.check(value, &Label::top()).map_err(|detail| {
            Box::new(ValidationError {
                original: value.clone(),
                details: vec![*detail],
            })
        })
    }
}

/// `Joi.object({...})` for one resource.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResourceValidator {
    /// `$_terms.keys`: every child, in column order. Payload validation
    /// checks these.
    pub fields: IndexMap<String, Schema>,
    /// `_ids._byKey`: the children reports and lookups see. Starts as every
    /// field; [`modify_validator`] removes some (from `fields` too, P25).
    pub ids: IndexSet<String>,
    /// `.unknown(true)`: keys outside `fields` are accepted, unvalidated,
    /// and kept (the delete schema, P25).
    pub allow_unknown: bool,
}

impl ResourceValidator {
    /// `Joi.object(fields)`.
    pub fn new(fields: IndexMap<String, Schema>) -> Self {
        let ids = fields.keys().cloned().collect();
        Self {
            fields,
            ids,
            allow_unknown: false,
        }
    }

    /// `validator._ids._byKey.get(field)?.schema`.
    pub fn get(&self, field: &str) -> Option<&Schema> {
        if self.ids.contains(field) {
            self.fields.get(field)
        } else {
            None
        }
    }

    /// `_ids._byKey` entries in order.
    pub fn entries(&self) -> impl Iterator<Item = (&String, &Schema)> {
        self.ids
            .iter()
            .filter_map(|id| self.fields.get(id).map(|schema| (id, schema)))
    }

    /// `validator.validateAsync(object)` (P-140, P-147 for one record).
    pub fn validate(&self, value: &JsValue) -> Result<JsValue, Box<ValidationError>> {
        joi::validate_object(self, value, &Label::top()).map_err(|detail| {
            Box::new(ValidationError {
                original: value.clone(),
                details: vec![*detail],
            })
        })
    }

    /// `validateOneOrMany` (P-147).
    /// An array is validated as `Joi.array().items(validator)`: items in
    /// order, labelled `[i]`, the first error aborting; anything else as
    /// one object.
    pub fn validate_one_or_many(&self, payload: &JsValue) -> Result<JsValue, Box<ValidationError>> {
        let result = match payload {
            JsValue::Array(items) => joi::validate_items(self, items),
            other => joi::validate_object(self, other, &Label::top()),
        };
        result.map_err(|detail| {
            Box::new(ValidationError {
                original: payload.clone(),
                details: vec![*detail],
            })
        })
    }
}

/// `validatorInspector` report entry (`IValidatorInspectorReport[field]`,
/// P-145). Serialized as `/resources` shows it; the Node `typecast` and
/// `validate` functions are [`FieldReport::typecast`] and [`Schema::validate`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldReport {
    #[serde(rename = "type")]
    pub field_type: SchemaKind,
    pub required: bool,
    pub key_component: bool,
    /// `"point"` | `"polygon"`; `null` otherwise
    pub geoquery_type: Option<GeoqueryType>,
    pub json_type: bool,
    pub soft_delete_flag: bool,
    pub update_disabled: bool,
    pub create_required: bool,
    pub create_disabled: bool,
}

impl FieldReport {
    /// `typecast: typecastFn(schema.type)`
    pub fn typecast(&self) -> crate::typecast::Typecast {
        crate::typecast::typecast_fn(Some(self.field_type))
    }
}

/// `geoqueryType` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeoqueryType {
    Point,
    Polygon,
}

/// `IValidatorInspectorReport`: field -> report, column order preserved.
pub type Report = IndexMap<String, FieldReport>;

/// A Joi `ValidationError`: `{ _original, details: [...] }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationError {
    /// `_original`: the value passed to `validate`
    pub original: JsValue,
    pub details: Vec<ErrorDetail>,
}

/// One Joi error report (`details[i]`).
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorDetail {
    pub message: String,
    pub path: Vec<PathSegment>,
    /// Joi error code (`"number.base"`)
    pub code: String,
    /// `context`: the rule's locals, then `label`, `value`, `key`
    pub context: IndexMap<String, JsValue>,
}

impl ValidationError {
    /// The error as `JSON.stringify` sees it.
    pub fn to_js(&self) -> JsValue {
        JsValue::Object(IndexMap::from([
            ("_original".to_owned(), self.original.clone()),
            (
                "details".to_owned(),
                JsValue::Array(self.details.iter().map(ErrorDetail::to_js).collect()),
            ),
        ]))
    }

    /// `error.message`: the details' messages joined with `". "`.
    pub fn message(&self) -> String {
        self.details
            .iter()
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>()
            .join(". ")
    }
}

/// `emptyUpdateError(payload, keys)` (P3): the validation error for an
/// update that changes nothing (only key fields were sent), shaped like
/// Joi's own errors so every interface reports it as a `validation_error`.
pub fn empty_update_error(payload: &JsValue, keys: &[String]) -> ValidationError {
    let message = format!(
        "\"value\" must include at least one field to update besides the key ({})",
        keys.join(", ")
    );
    ValidationError {
        original: payload.clone(),
        details: vec![ErrorDetail {
            message,
            path: Vec::new(),
            code: "object.min".to_owned(),
            context: IndexMap::from([
                ("label".to_owned(), JsValue::String("value".to_owned())),
                ("value".to_owned(), payload.clone()),
                (
                    "keys".to_owned(),
                    JsValue::Array(keys.iter().map(|k| JsValue::String(k.clone())).collect()),
                ),
            ]),
        }],
    }
}

impl ErrorDetail {
    pub fn to_js(&self) -> JsValue {
        JsValue::Object(IndexMap::from([
            ("message".to_owned(), JsValue::String(self.message.clone())),
            (
                "path".to_owned(),
                JsValue::Array(self.path.iter().map(PathSegment::to_js).collect()),
            ),
            ("type".to_owned(), JsValue::String(self.code.clone())),
            ("context".to_owned(), JsValue::Object(self.context.clone())),
        ]))
    }
}

/// One step of a Joi error path: an object key or an array index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

impl PathSegment {
    pub fn to_js(&self) -> JsValue {
        match self {
            PathSegment::Key(k) => JsValue::String(k.clone()),
            PathSegment::Index(i) => JsValue::Number(*i as f64),
        }
    }
}

/// Where a value sits: Joi's `state.path`, from which `label` derives.
#[derive(Debug, Clone, Default)]
pub(crate) struct Label {
    pub path: Vec<PathSegment>,
}

impl Label {
    pub fn top() -> Self {
        Self::default()
    }
    pub fn child(&self, segment: PathSegment) -> Self {
        let mut path = self.path.clone();
        path.push(segment);
        Self { path }
    }
    pub fn key(&self, key: &str) -> Self {
        self.child(PathSegment::Key(key.to_owned()))
    }
    /// `errors.label` (`exports.path`): keys joined with `.`, indices as
    /// `[i]`; an empty result falls back to `"value"`.
    pub fn text(&self) -> String {
        let mut label = String::new();
        for segment in &self.path {
            match segment {
                PathSegment::Key(k) => {
                    if !label.is_empty() {
                        label.push('.');
                    }
                    label.push_str(k);
                }
                PathSegment::Index(i) => label.push_str(&format!("[{i}]")),
            }
        }
        if label.is_empty() {
            "value".to_owned()
        } else {
            label
        }
    }
}
