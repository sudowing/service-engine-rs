//! The type system: a schema built from SDL the way `makeExecutableSchema`
//! (graphql-tools over graphql-js `buildASTSchema`) builds it, with
//! graphql-js 16.15's built-in scalars, introspection types and specified
//! directives (descriptions verbatim). The type map order reproduces
//! `GraphQLSchema`'s constructor: the document's types in order, each
//! followed by the types it first references (depth first), then the
//! introspection types.

use indexmap::{IndexMap, IndexSet};
use service_engine_core::value::JsValue;

use super::ast::{self, Definition, TypeNode, TypeSystemKind};
use super::parser::{SyntaxError, parse, utf16};

pub const DIRECTIVE_LOCATIONS: [&str; 20] = [
    "QUERY",
    "MUTATION",
    "SUBSCRIPTION",
    "FIELD",
    "FRAGMENT_DEFINITION",
    "FRAGMENT_SPREAD",
    "INLINE_FRAGMENT",
    "VARIABLE_DEFINITION",
    "SCHEMA",
    "SCALAR",
    "OBJECT",
    "FIELD_DEFINITION",
    "ARGUMENT_DEFINITION",
    "INTERFACE",
    "UNION",
    "ENUM",
    "ENUM_VALUE",
    "INPUT_OBJECT",
    "INPUT_FIELD_DEFINITION",
    "DIRECTIVE_DEFINITION",
];

/// A type reference (`GraphQLList` / `GraphQLNonNull` / named).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeRef {
    Named(String),
    List(Box<TypeRef>),
    NonNull(Box<TypeRef>),
}

impl std::fmt::Display for TypeRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeRef::Named(n) => write!(f, "{n}"),
            TypeRef::List(t) => write!(f, "[{t}]"),
            TypeRef::NonNull(t) => write!(f, "{t}!"),
        }
    }
}

impl TypeRef {
    pub fn named(&self) -> &str {
        match self {
            TypeRef::Named(n) => n,
            TypeRef::List(t) | TypeRef::NonNull(t) => t.named(),
        }
    }

    /// `getNullableType`
    pub fn nullable(&self) -> &TypeRef {
        match self {
            TypeRef::NonNull(t) => t,
            other => other,
        }
    }

    pub fn is_non_null(&self) -> bool {
        matches!(self, TypeRef::NonNull(_))
    }

    pub fn is_list(&self) -> bool {
        matches!(self, TypeRef::List(_))
    }

    pub fn non_null(inner: TypeRef) -> TypeRef {
        TypeRef::NonNull(Box::new(inner))
    }

    pub fn list(inner: TypeRef) -> TypeRef {
        TypeRef::List(Box::new(inner))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    Scalar,
    Object,
    Interface,
    Union,
    Enum,
    InputObject,
}

impl TypeKind {
    pub fn introspection_name(self) -> &'static str {
        match self {
            TypeKind::Scalar => "SCALAR",
            TypeKind::Object => "OBJECT",
            TypeKind::Interface => "INTERFACE",
            TypeKind::Union => "UNION",
            TypeKind::Enum => "ENUM",
            TypeKind::InputObject => "INPUT_OBJECT",
        }
    }
}

/// How a scalar coerces values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarKind {
    String,
    Float,
    Boolean,
    Int,
    Id,
    /// graphql-scalars `GraphQLJSON`
    Json,
    /// an SDL scalar without resolvers: identity / `valueFromASTUntyped`
    Custom,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputValueDef {
    pub name: String,
    pub description: Option<String>,
    pub ty: TypeRef,
    /// already coerced (`valueFromAST(defaultValue, type)`)
    pub default_value: Option<JsValue>,
    pub deprecation_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
    pub name: String,
    pub description: Option<String>,
    pub args: Vec<InputValueDef>,
    pub ty: TypeRef,
    pub deprecation_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumValueDef {
    pub name: String,
    pub description: Option<String>,
    pub deprecation_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDef {
    pub name: String,
    pub kind: TypeKind,
    pub description: Option<String>,
    pub scalar: ScalarKind,
    pub specified_by_url: Option<String>,
    pub fields: IndexMap<String, FieldDef>,
    pub input_fields: IndexMap<String, InputValueDef>,
    pub enum_values: Vec<EnumValueDef>,
    pub interfaces: Vec<String>,
    pub union_members: Vec<String>,
    pub is_one_of: bool,
}

impl TypeDef {
    fn new(name: &str, kind: TypeKind, description: Option<String>) -> Self {
        TypeDef {
            name: name.to_owned(),
            kind,
            description,
            scalar: ScalarKind::Custom,
            specified_by_url: None,
            fields: IndexMap::new(),
            input_fields: IndexMap::new(),
            enum_values: Vec::new(),
            interfaces: Vec::new(),
            union_members: Vec::new(),
            is_one_of: false,
        }
    }

    pub fn is_leaf(&self) -> bool {
        matches!(self.kind, TypeKind::Scalar | TypeKind::Enum)
    }

    pub fn is_composite(&self) -> bool {
        matches!(
            self.kind,
            TypeKind::Object | TypeKind::Interface | TypeKind::Union
        )
    }

    pub fn is_abstract(&self) -> bool {
        matches!(self.kind, TypeKind::Interface | TypeKind::Union)
    }

    pub fn is_input(&self) -> bool {
        matches!(
            self.kind,
            TypeKind::Scalar | TypeKind::Enum | TypeKind::InputObject
        )
    }

    pub fn is_output(&self) -> bool {
        !matches!(self.kind, TypeKind::InputObject)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirectiveDef {
    pub name: String,
    pub description: Option<String>,
    pub locations: Vec<String>,
    pub args: Vec<InputValueDef>,
    pub is_repeatable: bool,
}

/// `GraphQLSchema`
#[derive(Debug, Clone)]
pub struct Schema {
    pub types: IndexMap<String, TypeDef>,
    pub query: String,
    pub mutation: Option<String>,
    pub subscription: Option<String>,
    pub directives: Vec<DirectiveDef>,
    pub meta_schema: FieldDef,
    pub meta_type: FieldDef,
    pub meta_typename: FieldDef,
}

const STRING_DESCRIPTION: &str = "The `String` scalar type represents textual data, represented as UTF-8 character sequences. The String type is most often used by GraphQL to represent free-form human-readable text.";
const FLOAT_DESCRIPTION: &str = "The `Float` scalar type represents signed double-precision fractional values as specified by [IEEE 754](https://en.wikipedia.org/wiki/IEEE_floating_point).";
const BOOLEAN_DESCRIPTION: &str = "The `Boolean` scalar type represents `true` or `false`.";
const INT_DESCRIPTION: &str = "The `Int` scalar type represents non-fractional signed whole numeric values. Int can represent values between -(2^31) and 2^31 - 1.";
const ID_DESCRIPTION: &str = "The `ID` scalar type represents a unique identifier, often used to refetch an object or as key for a cache. The ID type appears in a JSON response as a String; however, it is not intended to be human-readable. When expected as an input type, any string (such as `\"4\"`) or integer (such as `4`) input value will be accepted as an ID.";
/// graphql-scalars `GraphQLJSON`
pub const JSON_DESCRIPTION: &str = "The `JSON` scalar type represents JSON values as specified by [ECMA-404](http://www.ecma-international.org/publications/files/ECMA-ST/ECMA-404.pdf).";
const JSON_SPECIFIED_BY: &str =
    "http://www.ecma-international.org/publications/files/ECMA-ST/ECMA-404.pdf";

fn builtin_scalar(name: &str) -> Option<TypeDef> {
    let (kind, description) = match name {
        "String" => (ScalarKind::String, STRING_DESCRIPTION),
        "Float" => (ScalarKind::Float, FLOAT_DESCRIPTION),
        "Boolean" => (ScalarKind::Boolean, BOOLEAN_DESCRIPTION),
        "Int" => (ScalarKind::Int, INT_DESCRIPTION),
        "ID" => (ScalarKind::Id, ID_DESCRIPTION),
        _ => return None,
    };
    let mut def = TypeDef::new(name, TypeKind::Scalar, Some(description.to_owned()));
    def.scalar = kind;
    Some(def)
}

/// The introspection types (`type/introspection.js`) as SDL.
const INTROSPECTION_SDL: &str = r#"
"A GraphQL Schema defines the capabilities of a GraphQL server. It exposes all available types and directives on the server, as well as the entry points for query, mutation, and subscription operations."
type __Schema {
  description: String
  "A list of all types supported by this server."
  types: [__Type!]!
  "The type that query operations will be rooted at."
  queryType: __Type!
  "If this server supports mutation, the type that mutation operations will be rooted at."
  mutationType: __Type
  "If this server support subscription, the type that subscription operations will be rooted at."
  subscriptionType: __Type
  "A list of all directives supported by this server."
  directives(includeDeprecated: Boolean! = false): [__Directive!]!
}
"A Directive provides a way to describe alternate runtime execution and type validation behavior in a GraphQL document.\n\nIn some cases, you need to provide options to alter GraphQL's execution behavior in ways field arguments will not suffice, such as conditionally including or skipping a field. Directives provide this by describing additional information to the executor."
type __Directive {
  name: String!
  description: String
  isRepeatable: Boolean!
  locations: [__DirectiveLocation!]!
  args(includeDeprecated: Boolean = false): [__InputValue!]!
  isDeprecated: Boolean!
  deprecationReason: String
}
"A Directive can be adjacent to many parts of the GraphQL language, a __DirectiveLocation describes one such possible adjacencies."
enum __DirectiveLocation {
  "Location adjacent to a query operation."
  QUERY
  "Location adjacent to a mutation operation."
  MUTATION
  "Location adjacent to a subscription operation."
  SUBSCRIPTION
  "Location adjacent to a field."
  FIELD
  "Location adjacent to a fragment definition."
  FRAGMENT_DEFINITION
  "Location adjacent to a fragment spread."
  FRAGMENT_SPREAD
  "Location adjacent to an inline fragment."
  INLINE_FRAGMENT
  "Location adjacent to a variable definition."
  VARIABLE_DEFINITION
  "Location adjacent to a schema definition."
  SCHEMA
  "Location adjacent to a scalar definition."
  SCALAR
  "Location adjacent to an object type definition."
  OBJECT
  "Location adjacent to a field definition."
  FIELD_DEFINITION
  "Location adjacent to an argument definition."
  ARGUMENT_DEFINITION
  "Location adjacent to an interface definition."
  INTERFACE
  "Location adjacent to a union definition."
  UNION
  "Location adjacent to an enum definition."
  ENUM
  "Location adjacent to an enum value definition."
  ENUM_VALUE
  "Location adjacent to an input object type definition."
  INPUT_OBJECT
  "Location adjacent to an input object field definition."
  INPUT_FIELD_DEFINITION
  "Location adjacent to a directive definition."
  DIRECTIVE_DEFINITION
}
"The fundamental unit of any GraphQL Schema is the type. There are many kinds of types in GraphQL as represented by the `__TypeKind` enum.\n\nDepending on the kind of a type, certain fields describe information about that type. Scalar types provide no information beyond a name, description and optional `specifiedByURL`, while Enum types provide their values. Object and Interface types provide the fields they describe. Abstract types, Union and Interface, provide the Object types possible at runtime. List and NonNull types compose other types."
type __Type {
  kind: __TypeKind!
  name: String
  description: String
  specifiedByURL: String
  fields(includeDeprecated: Boolean = false): [__Field!]
  interfaces: [__Type!]
  possibleTypes: [__Type!]
  enumValues(includeDeprecated: Boolean = false): [__EnumValue!]
  inputFields(includeDeprecated: Boolean = false): [__InputValue!]
  ofType: __Type
  isOneOf: Boolean
}
"Object and Interface types are described by a list of Fields, each of which has a name, potentially a list of arguments, and a return type."
type __Field {
  name: String!
  description: String
  args(includeDeprecated: Boolean = false): [__InputValue!]!
  type: __Type!
  isDeprecated: Boolean!
  deprecationReason: String
}
"Arguments provided to Fields or Directives and the input fields of an InputObject are represented as Input Values which describe their type and optionally a default value."
type __InputValue {
  name: String!
  description: String
  type: __Type!
  "A GraphQL-formatted string representing the default value for this input value."
  defaultValue: String
  isDeprecated: Boolean!
  deprecationReason: String
}
"One possible value for a given Enum. Enum values are unique values, not a placeholder for a string or numeric value. However an Enum value is returned in a JSON response as a string."
type __EnumValue {
  name: String!
  description: String
  isDeprecated: Boolean!
  deprecationReason: String
}
"An enum describing what kind of type a given `__Type` is."
enum __TypeKind {
  "Indicates this type is a scalar."
  SCALAR
  "Indicates this type is an object. `fields` and `interfaces` are valid fields."
  OBJECT
  "Indicates this type is an interface. `fields`, `interfaces`, and `possibleTypes` are valid fields."
  INTERFACE
  "Indicates this type is a union. `possibleTypes` is a valid field."
  UNION
  "Indicates this type is an enum. `enumValues` is a valid field."
  ENUM
  "Indicates this type is an input object. `inputFields` is a valid field."
  INPUT_OBJECT
  "Indicates this type is a list. `ofType` is a valid field."
  LIST
  "Indicates this type is a non-null. `ofType` is a valid field."
  NON_NULL
}
"#;

/// graphql-js `specifiedDirectives`.
fn specified_directives() -> Vec<DirectiveDef> {
    let arg =
        |name: &str, description: &str, ty: TypeRef, default: Option<JsValue>| InputValueDef {
            name: name.to_owned(),
            description: Some(description.to_owned()),
            ty,
            default_value: default,
            deprecation_reason: None,
        };
    let boolean = || TypeRef::non_null(TypeRef::Named("Boolean".into()));
    let locations = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    vec![
        DirectiveDef {
            name: "include".into(),
            description: Some("Directs the executor to include this field or fragment only when the `if` argument is true.".into()),
            locations: locations(&["FIELD", "FRAGMENT_SPREAD", "INLINE_FRAGMENT"]),
            args: vec![arg("if", "Included when true.", boolean(), None)],
            is_repeatable: false,
        },
        DirectiveDef {
            name: "skip".into(),
            description: Some("Directs the executor to skip this field or fragment when the `if` argument is true.".into()),
            locations: locations(&["FIELD", "FRAGMENT_SPREAD", "INLINE_FRAGMENT"]),
            args: vec![arg("if", "Skipped when true.", boolean(), None)],
            is_repeatable: false,
        },
        DirectiveDef {
            name: "deprecated".into(),
            description: Some("Marks an element of a GraphQL schema as no longer supported.".into()),
            locations: locations(&["FIELD_DEFINITION", "ARGUMENT_DEFINITION", "INPUT_FIELD_DEFINITION", "ENUM_VALUE", "DIRECTIVE_DEFINITION"]),
            args: vec![arg(
                "reason",
                "Explains why this element was deprecated, usually also including a suggestion for how to access supported similar data. Formatted using the Markdown syntax, as specified by [CommonMark](https://commonmark.org/).",
                TypeRef::Named("String".into()),
                Some(JsValue::from("No longer supported")),
            )],
            is_repeatable: false,
        },
        DirectiveDef {
            name: "specifiedBy".into(),
            description: Some("Exposes a URL that specifies the behavior of this scalar.".into()),
            locations: locations(&["SCALAR"]),
            args: vec![arg(
                "url",
                "The URL that specifies the behavior of this scalar.",
                TypeRef::non_null(TypeRef::Named("String".into())),
                None,
            )],
            is_repeatable: false,
        },
        DirectiveDef {
            name: "oneOf".into(),
            description: Some("Indicates exactly one field must be supplied and this field must not be `null`.".into()),
            locations: locations(&["INPUT_OBJECT"]),
            args: Vec::new(),
            is_repeatable: false,
        },
    ]
}

fn type_ref(node: &TypeNode, renames: &IndexMap<String, String>) -> TypeRef {
    match node {
        TypeNode::Named(n) => {
            let name = &n.name.value;
            TypeRef::Named(renames.get(name).cloned().unwrap_or_else(|| name.clone()))
        }
        TypeNode::List(t, _) => TypeRef::list(type_ref(t, renames)),
        TypeNode::NonNull(t, _) => TypeRef::non_null(type_ref(t, renames)),
    }
}

/// A constant literal as a JS value (defaults in our SDL are plain).
fn const_value(value: &ast::Value) -> JsValue {
    match value {
        ast::Value::Int(s, _) | ast::Value::Float(s, _) => {
            JsValue::Number(s.parse().unwrap_or(f64::NAN))
        }
        ast::Value::String { value, .. } => JsValue::String(value.clone()),
        ast::Value::Boolean(b, _) => JsValue::Bool(*b),
        ast::Value::Null(_) => JsValue::Null,
        ast::Value::Enum(s, _) => JsValue::String(s.clone()),
        ast::Value::List(items, _) => JsValue::Array(items.iter().map(const_value).collect()),
        ast::Value::Object(fields, _) => JsValue::Object(
            fields
                .iter()
                .map(|f| (f.name.value.clone(), const_value(&f.value)))
                .collect(),
        ),
        ast::Value::Variable(_) => JsValue::Undefined,
    }
}

fn deprecation(directives: &[ast::Directive]) -> Option<String> {
    let d = directives.iter().find(|d| d.name.value == "deprecated")?;
    let reason = d
        .arguments
        .iter()
        .find(|a| a.name.value == "reason")
        .map(|a| const_value(&a.value));
    Some(match reason {
        Some(JsValue::String(s)) => s,
        _ => "No longer supported".to_owned(),
    })
}

fn input_value(
    def: &ast::InputValueDefinition,
    renames: &IndexMap<String, String>,
) -> InputValueDef {
    InputValueDef {
        name: def.name.value.clone(),
        description: def.description.clone(),
        ty: type_ref(&def.ty, renames),
        default_value: def.default_value.as_ref().map(const_value),
        deprecation_reason: deprecation(&def.directives),
    }
}

fn types_from_sdl(
    sdl: &str,
    renames: &IndexMap<String, String>,
    replaced: &IndexMap<String, TypeDef>,
) -> Result<Vec<TypeDef>, SyntaxError> {
    let source = utf16(sdl);
    let doc = parse(&source)?;
    let mut out = Vec::new();
    for def in &doc.definitions {
        let Definition::TypeSystem(def) = def else {
            continue;
        };
        let Some(name) = def.name.as_ref().map(|n| n.value.clone()) else {
            continue;
        };
        if let Some(replacement) = replaced.get(&name) {
            out.push(replacement.clone());
            continue;
        }
        let kind = match def.kind {
            TypeSystemKind::Scalar => TypeKind::Scalar,
            TypeSystemKind::Object => TypeKind::Object,
            TypeSystemKind::Interface => TypeKind::Interface,
            TypeSystemKind::Union => TypeKind::Union,
            TypeSystemKind::Enum => TypeKind::Enum,
            TypeSystemKind::InputObject => TypeKind::InputObject,
            TypeSystemKind::Schema | TypeSystemKind::Directive => continue,
        };
        let mut t = TypeDef::new(&name, kind, def.description.clone());
        for f in &def.fields {
            t.fields.insert(
                f.name.value.clone(),
                FieldDef {
                    name: f.name.value.clone(),
                    description: f.description.clone(),
                    args: f
                        .arguments
                        .iter()
                        .map(|a| input_value(a, renames))
                        .collect(),
                    ty: type_ref(&f.ty, renames),
                    deprecation_reason: deprecation(&f.directives),
                },
            );
        }
        for f in &def.input_fields {
            t.input_fields
                .insert(f.name.value.clone(), input_value(f, renames));
        }
        t.enum_values = def
            .values
            .iter()
            .map(|v| EnumValueDef {
                name: v.name.value.clone(),
                description: v.description.clone(),
                deprecation_reason: deprecation(&v.directives),
            })
            .collect();
        t.interfaces = def
            .interfaces
            .iter()
            .map(|i| i.name.value.clone())
            .collect();
        t.union_members = def.types.iter().map(|i| i.name.value.clone()).collect();
        t.is_one_of = def.directives.iter().any(|d| d.name.value == "oneOf");
        out.push(t);
    }
    Ok(out)
}

impl Schema {
    /// [`Schema::try_from_sdl`] for SDL known to parse.
    ///
    /// # Panics
    /// when `sdl` does not parse.
    pub fn from_sdl(sdl: &str, json_scalar: Option<&str>) -> Schema {
        Self::try_from_sdl(sdl, json_scalar).expect("SDL parses")
    }

    /// `makeExecutableSchema({ typeDefs, resolvers: { JSONB: GraphQLJSON } })`:
    /// `json_scalar` names the SDL scalar replaced by graphql-scalars' JSON.
    /// SDL that does not parse is `gql(sdl)`'s syntax error (P26).
    pub fn try_from_sdl(sdl: &str, json_scalar: Option<&str>) -> Result<Schema, SyntaxError> {
        let mut renames = IndexMap::new();
        let mut replaced = IndexMap::new();
        if let Some(name) = json_scalar {
            renames.insert(name.to_owned(), "JSON".to_owned());
            let mut json =
                TypeDef::new("JSON", TypeKind::Scalar, Some(JSON_DESCRIPTION.to_owned()));
            json.scalar = ScalarKind::Json;
            json.specified_by_url = Some(JSON_SPECIFIED_BY.to_owned());
            replaced.insert(name.to_owned(), json);
        }
        let config_types = types_from_sdl(sdl, &renames, &replaced)?;
        let introspection: IndexMap<String, TypeDef> =
            types_from_sdl(INTROSPECTION_SDL, &IndexMap::new(), &IndexMap::new())
                .expect("introspection SDL parses")
                .into_iter()
                .map(|t| (t.name.clone(), t))
                .collect();

        let mut available: IndexMap<String, TypeDef> = IndexMap::new();
        for t in config_types.iter().chain(introspection.values()) {
            available.insert(t.name.clone(), t.clone());
        }
        for name in ["String", "Float", "Boolean", "Int", "ID"] {
            if !available.contains_key(name) {
                available.insert(name.to_owned(), builtin_scalar(name).expect("builtin"));
            }
        }

        // `GraphQLSchema` constructor: `allReferencedTypes`
        let mut set: IndexSet<String> = config_types.iter().map(|t| t.name.clone()).collect();
        fn collect(name: &str, set: &mut IndexSet<String>, available: &IndexMap<String, TypeDef>) {
            if set.contains(name) {
                return;
            }
            set.insert(name.to_owned());
            let Some(t) = available.get(name) else { return };
            for i in &t.interfaces {
                collect(i, set, available);
            }
            for m in &t.union_members {
                collect(m, set, available);
            }
            for f in t.fields.values() {
                collect(f.ty.named(), set, available);
                for a in &f.args {
                    collect(a.ty.named(), set, available);
                }
            }
            for f in t.input_fields.values() {
                collect(f.ty.named(), set, available);
            }
        }
        for t in &config_types {
            set.shift_remove(&t.name);
            collect(&t.name, &mut set, &available);
        }
        let query = "Query".to_owned();
        let mutation = available
            .contains_key("Mutation")
            .then(|| "Mutation".to_owned());
        let subscription = available
            .contains_key("Subscription")
            .then(|| "Subscription".to_owned());
        for root in [Some(&query), mutation.as_ref(), subscription.as_ref()]
            .into_iter()
            .flatten()
        {
            collect(root, &mut set, &available);
        }
        let directives = specified_directives();
        for d in &directives {
            for a in &d.args {
                collect(a.ty.named(), &mut set, &available);
            }
        }
        collect("__Schema", &mut set, &available);

        let types: IndexMap<String, TypeDef> = set
            .into_iter()
            .filter_map(|n| available.get(&n).cloned().map(|t| (n, t)))
            .collect();

        let meta =
            |name: &str, description: &str, ty: TypeRef, args: Vec<InputValueDef>| FieldDef {
                name: name.to_owned(),
                description: Some(description.to_owned()),
                args,
                ty,
                deprecation_reason: None,
            };
        Ok(Schema {
            types,
            query,
            mutation,
            subscription,
            directives,
            meta_schema: meta(
                "__schema",
                "Access the current type schema of this server.",
                TypeRef::non_null(TypeRef::Named("__Schema".into())),
                Vec::new(),
            ),
            meta_type: meta(
                "__type",
                "Request the type information of a single type.",
                TypeRef::Named("__Type".into()),
                vec![InputValueDef {
                    name: "name".into(),
                    description: None,
                    ty: TypeRef::non_null(TypeRef::Named("String".into())),
                    default_value: None,
                    deprecation_reason: None,
                }],
            ),
            meta_typename: meta(
                "__typename",
                "The name of the current Object type at runtime.",
                TypeRef::non_null(TypeRef::Named("String".into())),
                Vec::new(),
            ),
        })
    }

    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.types.get(name)
    }

    /// `schema.getRootType(operation)`
    pub fn root_type(&self, op: ast::OperationType) -> Option<&TypeDef> {
        let name = match op {
            ast::OperationType::Query => Some(&self.query),
            ast::OperationType::Mutation => self.mutation.as_ref(),
            ast::OperationType::Subscription => self.subscription.as_ref(),
        }?;
        self.get(name)
    }

    pub fn directive(&self, name: &str) -> Option<&DirectiveDef> {
        self.directives.iter().find(|d| d.name == name)
    }

    /// `getFieldDef(schema, parentType, fieldNode)` including meta fields.
    pub fn field_def(&self, parent: &str, field: &str) -> Option<&FieldDef> {
        let t = self.get(parent)?;
        if field == "__schema" && parent == self.query {
            return Some(&self.meta_schema);
        }
        if field == "__type" && parent == self.query {
            return Some(&self.meta_type);
        }
        if field == "__typename" && t.is_composite() {
            return Some(&self.meta_typename);
        }
        if matches!(t.kind, TypeKind::Object | TypeKind::Interface) {
            return t.fields.get(field);
        }
        None
    }

    /// `typeFromAST(schema, typeNode)`; `None` for unknown named types.
    pub fn type_from_ast(&self, node: &TypeNode) -> Option<TypeRef> {
        match node {
            TypeNode::Named(n) => self
                .get(&n.name.value)
                .map(|t| TypeRef::Named(t.name.clone())),
            TypeNode::List(t, _) => self.type_from_ast(t).map(TypeRef::list),
            TypeNode::NonNull(t, _) => self.type_from_ast(t).map(TypeRef::non_null),
        }
    }

    pub fn named(&self, ty: &TypeRef) -> Option<&TypeDef> {
        self.get(ty.named())
    }

    pub fn is_input_type(&self, ty: &TypeRef) -> bool {
        self.named(ty).is_some_and(TypeDef::is_input)
    }

    pub fn is_output_type(&self, ty: &TypeRef) -> bool {
        self.named(ty).is_some_and(TypeDef::is_output)
    }

    /// `schema.isSubType(abstract, maybeSub)`
    pub fn is_sub_type(&self, abstract_type: &TypeDef, maybe_sub: &TypeDef) -> bool {
        match abstract_type.kind {
            TypeKind::Union => abstract_type.union_members.contains(&maybe_sub.name),
            TypeKind::Interface => maybe_sub.interfaces.contains(&abstract_type.name),
            _ => false,
        }
    }

    /// `schema.getPossibleTypes(abstract)`
    pub fn possible_types(&self, abstract_type: &TypeDef) -> Vec<&TypeDef> {
        self.types
            .values()
            .filter(|t| t.kind == TypeKind::Object && self.is_sub_type(abstract_type, t))
            .collect()
    }

    /// `doTypesOverlap(schema, a, b)`
    pub fn do_types_overlap(&self, a: &TypeDef, b: &TypeDef) -> bool {
        if a.name == b.name {
            return true;
        }
        if a.is_abstract() {
            if b.is_abstract() {
                return self
                    .possible_types(a)
                    .iter()
                    .any(|t| self.is_sub_type(b, t));
            }
            return self.is_sub_type(a, b);
        }
        if b.is_abstract() {
            return self.is_sub_type(b, a);
        }
        false
    }

    /// `isTypeSubTypeOf(schema, maybeSubType, superType)`
    pub fn is_type_sub_type_of(&self, sub: &TypeRef, sup: &TypeRef) -> bool {
        if sub == sup {
            return true;
        }
        if let TypeRef::NonNull(sup_inner) = sup {
            if let TypeRef::NonNull(sub_inner) = sub {
                return self.is_type_sub_type_of(sub_inner, sup_inner);
            }
            return false;
        }
        if let TypeRef::NonNull(sub_inner) = sub {
            return self.is_type_sub_type_of(sub_inner, sup);
        }
        if let TypeRef::List(sup_inner) = sup {
            if let TypeRef::List(sub_inner) = sub {
                return self.is_type_sub_type_of(sub_inner, sup_inner);
            }
            return false;
        }
        if sub.is_list() {
            return false;
        }
        match (self.named(sup), self.named(sub)) {
            (Some(sup), Some(sub)) => {
                sup.is_abstract()
                    && (sub.kind == TypeKind::Interface || sub.kind == TypeKind::Object)
                    && self.is_sub_type(sup, sub)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P26: SDL that does not parse is an error carrying graphql-js's
    /// message, not a panic (a column named `1col`).
    #[test]
    fn rejects_sdl_it_cannot_parse() {
        let Err(error) = Schema::try_from_sdl("type Query {\n  1col: String\n}", Some("JSONB"))
        else {
            panic!("expected a syntax error");
        };
        assert_eq!(
            error.message,
            "Syntax Error: Invalid number, expected digit but got: \"c\"."
        );
        assert!(Schema::try_from_sdl("type Query {\n  col: String\n}", None).is_ok());
    }
}
