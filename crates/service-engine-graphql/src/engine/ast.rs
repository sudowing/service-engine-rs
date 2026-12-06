//! graphql-js 16 AST (`language/ast.ts`), positions in UTF-16 code units
//! like graphql-js `loc.start`.

/// Start offset of a node (its first token), UTF-16 code units.
pub type Pos = usize;

#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub value: String,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub definitions: Vec<Definition>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Definition {
    Operation(OperationDefinition),
    Fragment(FragmentDefinition),
    TypeSystem(TypeSystemDefinition),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationType {
    Query,
    Mutation,
    Subscription,
}

impl OperationType {
    pub fn as_str(self) -> &'static str {
        match self {
            OperationType::Query => "query",
            OperationType::Mutation => "mutation",
            OperationType::Subscription => "subscription",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OperationDefinition {
    pub operation: OperationType,
    pub name: Option<Name>,
    pub variable_definitions: Vec<VariableDefinition>,
    pub directives: Vec<Directive>,
    pub selection_set: SelectionSet,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariableDefinition {
    pub variable: Variable,
    pub ty: TypeNode,
    pub default_value: Option<Value>,
    pub directives: Vec<Directive>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: Name,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionSet {
    pub selections: Vec<Selection>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Selection {
    Field(Field),
    FragmentSpread(FragmentSpread),
    InlineFragment(InlineFragment),
}

impl Selection {
    pub fn directives(&self) -> &[Directive] {
        match self {
            Selection::Field(f) => &f.directives,
            Selection::FragmentSpread(s) => &s.directives,
            Selection::InlineFragment(i) => &i.directives,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub alias: Option<Name>,
    pub name: Name,
    pub arguments: Vec<Argument>,
    pub directives: Vec<Directive>,
    pub selection_set: Option<SelectionSet>,
    pub pos: Pos,
}

impl Field {
    pub fn response_key(&self) -> &str {
        self.alias.as_ref().unwrap_or(&self.name).value.as_str()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Argument {
    pub name: Name,
    pub value: Value,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FragmentSpread {
    pub name: Name,
    pub directives: Vec<Directive>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InlineFragment {
    pub type_condition: Option<NamedType>,
    pub directives: Vec<Directive>,
    pub selection_set: SelectionSet,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FragmentDefinition {
    pub name: Name,
    pub type_condition: NamedType,
    pub directives: Vec<Directive>,
    pub selection_set: SelectionSet,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Variable(Variable),
    Int(String, Pos),
    Float(String, Pos),
    String {
        value: String,
        block: bool,
        pos: Pos,
    },
    Boolean(bool, Pos),
    Null(Pos),
    Enum(String, Pos),
    List(Vec<Value>, Pos),
    Object(Vec<ObjectField>, Pos),
}

impl Value {
    pub fn pos(&self) -> Pos {
        match self {
            Value::Variable(v) => v.pos,
            Value::Int(_, p)
            | Value::Float(_, p)
            | Value::Boolean(_, p)
            | Value::Null(p)
            | Value::Enum(_, p)
            | Value::List(_, p)
            | Value::Object(_, p) => *p,
            Value::String { pos, .. } => *pos,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectField {
    pub name: Name,
    pub value: Value,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Directive {
    pub name: Name,
    pub arguments: Vec<Argument>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NamedType {
    pub name: Name,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeNode {
    Named(NamedType),
    List(Box<TypeNode>, Pos),
    NonNull(Box<TypeNode>, Pos),
}

impl TypeNode {
    pub fn pos(&self) -> Pos {
        match self {
            TypeNode::Named(n) => n.pos,
            TypeNode::List(_, p) | TypeNode::NonNull(_, p) => *p,
        }
    }

    pub fn named(&self) -> &NamedType {
        match self {
            TypeNode::Named(n) => n,
            TypeNode::List(t, _) | TypeNode::NonNull(t, _) => t.named(),
        }
    }
}

// ---------------------------------------------------------------- type system

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeSystemKind {
    Schema,
    Scalar,
    Object,
    Interface,
    Union,
    Enum,
    InputObject,
    Directive,
}

/// A type-system definition or extension (`extension` set).
#[derive(Debug, Clone, PartialEq)]
pub struct TypeSystemDefinition {
    pub kind: TypeSystemKind,
    pub extension: bool,
    pub description: Option<String>,
    /// absent for schema definitions / extensions
    pub name: Option<Name>,
    pub directives: Vec<Directive>,
    /// schema: operation types
    pub operation_types: Vec<(OperationType, NamedType, Pos)>,
    /// object / interface implements
    pub interfaces: Vec<NamedType>,
    /// object / interface fields
    pub fields: Vec<FieldDefinition>,
    /// input object fields and directive arguments
    pub input_fields: Vec<InputValueDefinition>,
    /// union members
    pub types: Vec<NamedType>,
    /// enum values
    pub values: Vec<EnumValueDefinition>,
    /// directive definition
    pub repeatable: bool,
    pub locations: Vec<Name>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDefinition {
    pub description: Option<String>,
    pub name: Name,
    pub arguments: Vec<InputValueDefinition>,
    pub ty: TypeNode,
    pub directives: Vec<Directive>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputValueDefinition {
    pub description: Option<String>,
    pub name: Name,
    pub ty: TypeNode,
    pub default_value: Option<Value>,
    pub directives: Vec<Directive>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumValueDefinition {
    pub description: Option<String>,
    pub name: Name,
    pub directives: Vec<Directive>,
    pub pos: Pos,
}

/// `getLocation(source, position)`: 1-based line and column.
pub fn location(source: &[u16], position: usize) -> (usize, usize) {
    let mut line = 1;
    let mut line_start = 0;
    let mut i = 0;
    while i < position.min(source.len()) {
        match source[i] {
            0x0a => {
                line += 1;
                line_start = i + 1;
            }
            0x0d => {
                if source.get(i + 1) == Some(&0x0a) {
                    i += 1;
                }
                line += 1;
                line_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    (line, position + 1 - line_start)
}
