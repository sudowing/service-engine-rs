//! Port of graphql-js 16.15 `language/lexer.js` and `language/parser.js`:
//! the same grammar, the same token positions (UTF-16 code units) and the
//! same `Syntax Error: …` messages.

use super::ast::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Sof,
    Eof,
    Bang,
    Dollar,
    Amp,
    ParenL,
    ParenR,
    Dot,
    Spread,
    Colon,
    Equals,
    At,
    BracketL,
    BracketR,
    BraceL,
    Pipe,
    BraceR,
    Name,
    Int,
    Float,
    String,
    BlockString,
    Comment,
}

impl TokenKind {
    fn desc(self) -> &'static str {
        match self {
            TokenKind::Sof => "<SOF>",
            TokenKind::Eof => "<EOF>",
            TokenKind::Bang => "\"!\"",
            TokenKind::Dollar => "\"$\"",
            TokenKind::Amp => "\"&\"",
            TokenKind::ParenL => "\"(\"",
            TokenKind::ParenR => "\")\"",
            TokenKind::Dot => "\".\"",
            TokenKind::Spread => "\"...\"",
            TokenKind::Colon => "\":\"",
            TokenKind::Equals => "\"=\"",
            TokenKind::At => "\"@\"",
            TokenKind::BracketL => "\"[\"",
            TokenKind::BracketR => "\"]\"",
            TokenKind::BraceL => "\"{\"",
            TokenKind::Pipe => "\"|\"",
            TokenKind::BraceR => "\"}\"",
            TokenKind::Name => "Name",
            TokenKind::Int => "Int",
            TokenKind::Float => "Float",
            TokenKind::String => "String",
            TokenKind::BlockString => "BlockString",
            TokenKind::Comment => "Comment",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
    pub value: Option<String>,
}

/// `GraphQLSyntaxError`: message with the `Syntax Error: ` prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    pub position: usize,
}

type PResult<T> = Result<T, SyntaxError>;

fn syntax_error(position: usize, description: impl Into<String>) -> SyntaxError {
    SyntaxError {
        message: format!("Syntax Error: {}", description.into()),
        position,
    }
}

fn token_desc(token: &Token) -> String {
    match &token.value {
        Some(v) => format!("{} \"{v}\"", token.kind.desc()),
        None => token.kind.desc().to_owned(),
    }
}

fn is_digit(c: Option<u16>) -> bool {
    matches!(c, Some(0x30..=0x39))
}

fn is_letter(c: u16) -> bool {
    (0x61..=0x7a).contains(&c) || (0x41..=0x5a).contains(&c)
}

fn is_name_start(c: Option<u16>) -> bool {
    matches!(c, Some(c) if is_letter(c) || c == 0x5f)
}

fn is_name_continue(c: Option<u16>) -> bool {
    matches!(c, Some(c) if is_letter(c) || (0x30..=0x39).contains(&c) || c == 0x5f)
}

fn is_unicode_scalar(c: u32) -> bool {
    c <= 0xd7ff || (0xe000..=0x10ffff).contains(&c)
}

fn is_leading_surrogate(c: u32) -> bool {
    (0xd800..=0xdbff).contains(&c)
}

fn is_trailing_surrogate(c: u32) -> bool {
    (0xdc00..=0xdfff).contains(&c)
}

struct Lexer {
    body: Vec<u16>,
}

impl Lexer {
    fn at(&self, i: usize) -> Option<u16> {
        self.body.get(i).copied()
    }

    fn slice(&self, a: usize, b: usize) -> String {
        String::from_utf16_lossy(&self.body[a.min(self.body.len())..b.min(self.body.len())])
    }

    fn is_supplementary(&self, i: usize) -> bool {
        matches!((self.at(i), self.at(i + 1)), (Some(a), Some(b)) if is_leading_surrogate(a.into()) && is_trailing_surrogate(b.into()))
    }

    /// `printCodePointAt`
    fn print_code_point_at(&self, i: usize) -> String {
        let Some(c) = self.at(i) else {
            return "<EOF>".into();
        };
        let code: u32 = if self.is_supplementary(i) {
            let hi = u32::from(c);
            let lo = u32::from(self.at(i + 1).unwrap_or(0));
            0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)
        } else {
            u32::from(c)
        };
        if (0x20..=0x7e).contains(&code) {
            let ch = char::from_u32(code).unwrap_or('?');
            return if ch == '"' {
                "'\"'".into()
            } else {
                format!("\"{ch}\"")
            };
        }
        format!("U+{:04X}", code)
    }

    fn token(kind: TokenKind, start: usize, end: usize, value: Option<String>) -> Token {
        Token {
            kind,
            start,
            end,
            value,
        }
    }

    /// `readNextToken`, comments included.
    fn read_next(&self, start: usize) -> PResult<Token> {
        let len = self.body.len();
        let mut p = start;
        while p < len {
            let c = self.body[p];
            let punct = |k| Ok(Self::token(k, p, p + 1, None));
            match c {
                0xfeff | 0x09 | 0x20 | 0x2c | 0x0a | 0x0d => {
                    p += 1;
                    continue;
                }
                0x23 => return Ok(self.read_comment(p)),
                0x21 => return punct(TokenKind::Bang),
                0x24 => return punct(TokenKind::Dollar),
                0x26 => return punct(TokenKind::Amp),
                0x28 => return punct(TokenKind::ParenL),
                0x29 => return punct(TokenKind::ParenR),
                0x2e => {
                    if self.at(p + 1) == Some(0x2e) && self.at(p + 2) == Some(0x2e) {
                        return Ok(Self::token(TokenKind::Spread, p, p + 3, None));
                    }
                }
                0x3a => return punct(TokenKind::Colon),
                0x3d => return punct(TokenKind::Equals),
                0x40 => return punct(TokenKind::At),
                0x5b => return punct(TokenKind::BracketL),
                0x5d => return punct(TokenKind::BracketR),
                0x7b => return punct(TokenKind::BraceL),
                0x7c => return punct(TokenKind::Pipe),
                0x7d => return punct(TokenKind::BraceR),
                0x22 => {
                    if self.at(p + 1) == Some(0x22) && self.at(p + 2) == Some(0x22) {
                        return self.read_block_string(p);
                    }
                    return self.read_string(p);
                }
                _ => {}
            }
            if is_digit(Some(c)) || c == 0x2d {
                return self.read_number(p, c);
            }
            if is_name_start(Some(c)) {
                return Ok(self.read_name(p));
            }
            let message = if c == 0x27 {
                "Unexpected single quote character ('), did you mean to use a double quote (\")?"
                    .to_owned()
            } else if is_unicode_scalar(c.into()) || self.is_supplementary(p) {
                format!("Unexpected character: {}.", self.print_code_point_at(p))
            } else {
                format!("Invalid character: {}.", self.print_code_point_at(p))
            };
            return Err(syntax_error(p, message));
        }
        Ok(Self::token(TokenKind::Eof, len, len, None))
    }

    fn read_comment(&self, start: usize) -> Token {
        let mut p = start + 1;
        while let Some(c) = self.at(p) {
            if c == 0x0a || c == 0x0d {
                break;
            }
            if is_unicode_scalar(c.into()) {
                p += 1;
            } else if self.is_supplementary(p) {
                p += 2;
            } else {
                break;
            }
        }
        Self::token(TokenKind::Comment, start, p, Some(self.slice(start + 1, p)))
    }

    fn read_number(&self, start: usize, first: u16) -> PResult<Token> {
        let mut p = start;
        let mut code = Some(first);
        let mut is_float = false;
        if code == Some(0x2d) {
            p += 1;
            code = self.at(p);
        }
        if code == Some(0x30) {
            p += 1;
            code = self.at(p);
            if is_digit(code) {
                return Err(syntax_error(
                    p,
                    format!(
                        "Invalid number, unexpected digit after 0: {}.",
                        self.print_code_point_at(p)
                    ),
                ));
            }
        } else {
            p = self.read_digits(p, code)?;
            code = self.at(p);
        }
        if code == Some(0x2e) {
            is_float = true;
            p += 1;
            code = self.at(p);
            p = self.read_digits(p, code)?;
            code = self.at(p);
        }
        if code == Some(0x45) || code == Some(0x65) {
            is_float = true;
            p += 1;
            code = self.at(p);
            if code == Some(0x2b) || code == Some(0x2d) {
                p += 1;
                code = self.at(p);
            }
            p = self.read_digits(p, code)?;
            code = self.at(p);
        }
        if code == Some(0x2e) || is_name_start(code) {
            return Err(syntax_error(
                p,
                format!(
                    "Invalid number, expected digit but got: {}.",
                    self.print_code_point_at(p)
                ),
            ));
        }
        let kind = if is_float {
            TokenKind::Float
        } else {
            TokenKind::Int
        };
        Ok(Self::token(kind, start, p, Some(self.slice(start, p))))
    }

    fn read_digits(&self, start: usize, first: Option<u16>) -> PResult<usize> {
        if !is_digit(first) {
            return Err(syntax_error(
                start,
                format!(
                    "Invalid number, expected digit but got: {}.",
                    self.print_code_point_at(start)
                ),
            ));
        }
        let mut p = start + 1;
        while is_digit(self.at(p)) {
            p += 1;
        }
        Ok(p)
    }

    fn read_string(&self, start: usize) -> PResult<Token> {
        let len = self.body.len();
        let mut p = start + 1;
        let mut chunk = p;
        let mut value: Vec<u16> = Vec::new();
        while p < len {
            let c = self.body[p];
            if c == 0x22 {
                value.extend_from_slice(&self.body[chunk..p]);
                return Ok(Self::token(
                    TokenKind::String,
                    start,
                    p + 1,
                    Some(String::from_utf16_lossy(&value)),
                ));
            }
            if c == 0x5c {
                value.extend_from_slice(&self.body[chunk..p]);
                let (escaped, size) = if self.at(p + 1) == Some(0x75) {
                    if self.at(p + 2) == Some(0x7b) {
                        self.read_escaped_unicode_variable(p)?
                    } else {
                        self.read_escaped_unicode_fixed(p)?
                    }
                } else {
                    self.read_escaped_character(p)?
                };
                value.extend(escaped);
                p += size;
                chunk = p;
                continue;
            }
            if c == 0x0a || c == 0x0d {
                break;
            }
            if is_unicode_scalar(c.into()) {
                p += 1;
            } else if self.is_supplementary(p) {
                p += 2;
            } else {
                return Err(syntax_error(
                    p,
                    format!(
                        "Invalid character within String: {}.",
                        self.print_code_point_at(p)
                    ),
                ));
            }
        }
        Err(syntax_error(p, "Unterminated string."))
    }

    fn hex(c: Option<u16>) -> i64 {
        match c {
            Some(c @ 0x30..=0x39) => i64::from(c - 0x30),
            Some(c @ 0x41..=0x46) => i64::from(c - 0x37),
            Some(c @ 0x61..=0x66) => i64::from(c - 0x57),
            _ => -1,
        }
    }

    fn read_escaped_unicode_variable(&self, p: usize) -> PResult<(Vec<u16>, usize)> {
        let mut point: i64 = 0;
        let mut size = 3;
        while size < 12 {
            let c = self.at(p + size);
            size += 1;
            if c == Some(0x7d) {
                if size < 5 || point < 0 || !is_unicode_scalar(point as u32) {
                    break;
                }
                let ch = char::from_u32(point as u32).unwrap_or('\u{fffd}');
                let mut buf = [0u16; 2];
                return Ok((ch.encode_utf16(&mut buf).to_vec(), size));
            }
            // JS `(point << 4) | hex` on int32
            point = i64::from(((point as i32).wrapping_shl(4)) | (Self::hex(c) as i32));
            if point < 0 {
                break;
            }
        }
        Err(syntax_error(
            p,
            format!(
                "Invalid Unicode escape sequence: \"{}\".",
                self.slice(p, p + size)
            ),
        ))
    }

    fn read_16bit_hex(&self, p: usize) -> i64 {
        let parts = [
            Self::hex(self.at(p)),
            Self::hex(self.at(p + 1)),
            Self::hex(self.at(p + 2)),
            Self::hex(self.at(p + 3)),
        ];
        // `(a << 12) | (b << 8) | (c << 4) | d` with -1 for bad digits
        let v = ((parts[0] as i32) << 12)
            | ((parts[1] as i32) << 8)
            | ((parts[2] as i32) << 4)
            | (parts[3] as i32);
        i64::from(v)
    }

    fn read_escaped_unicode_fixed(&self, p: usize) -> PResult<(Vec<u16>, usize)> {
        let code = self.read_16bit_hex(p + 2);
        if code >= 0 && is_unicode_scalar(code as u32) {
            return Ok((vec![code as u16], 6));
        }
        if code >= 0
            && is_leading_surrogate(code as u32)
            && self.at(p + 6) == Some(0x5c)
            && self.at(p + 7) == Some(0x75)
        {
            let trailing = self.read_16bit_hex(p + 8);
            if trailing >= 0 && is_trailing_surrogate(trailing as u32) {
                return Ok((vec![code as u16, trailing as u16], 12));
            }
        }
        Err(syntax_error(
            p,
            format!(
                "Invalid Unicode escape sequence: \"{}\".",
                self.slice(p, p + 6)
            ),
        ))
    }

    fn read_escaped_character(&self, p: usize) -> PResult<(Vec<u16>, usize)> {
        let v: u16 = match self.at(p + 1) {
            Some(0x22) => 0x22,
            Some(0x5c) => 0x5c,
            Some(0x2f) => 0x2f,
            Some(0x62) => 0x08,
            Some(0x66) => 0x0c,
            Some(0x6e) => 0x0a,
            Some(0x72) => 0x0d,
            Some(0x74) => 0x09,
            _ => {
                return Err(syntax_error(
                    p,
                    format!(
                        "Invalid character escape sequence: \"{}\".",
                        self.slice(p, p + 2)
                    ),
                ));
            }
        };
        Ok((vec![v], 2))
    }

    fn read_block_string(&self, start: usize) -> PResult<Token> {
        let len = self.body.len();
        let mut p = start + 3;
        let mut chunk = p;
        let mut current: Vec<u16> = Vec::new();
        let mut lines: Vec<Vec<u16>> = Vec::new();
        while p < len {
            let c = self.body[p];
            if c == 0x22 && self.at(p + 1) == Some(0x22) && self.at(p + 2) == Some(0x22) {
                current.extend_from_slice(&self.body[chunk..p]);
                lines.push(current);
                let value = dedent_block_string_lines(&lines)
                    .iter()
                    .map(|l| String::from_utf16_lossy(l))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(Self::token(
                    TokenKind::BlockString,
                    start,
                    p + 3,
                    Some(value),
                ));
            }
            if c == 0x5c
                && self.at(p + 1) == Some(0x22)
                && self.at(p + 2) == Some(0x22)
                && self.at(p + 3) == Some(0x22)
            {
                current.extend_from_slice(&self.body[chunk..p]);
                chunk = p + 1;
                p += 4;
                continue;
            }
            if c == 0x0a || c == 0x0d {
                current.extend_from_slice(&self.body[chunk..p]);
                lines.push(std::mem::take(&mut current));
                if c == 0x0d && self.at(p + 1) == Some(0x0a) {
                    p += 2;
                } else {
                    p += 1;
                }
                chunk = p;
                continue;
            }
            if is_unicode_scalar(c.into()) {
                p += 1;
            } else if self.is_supplementary(p) {
                p += 2;
            } else {
                return Err(syntax_error(
                    p,
                    format!(
                        "Invalid character within String: {}.",
                        self.print_code_point_at(p)
                    ),
                ));
            }
        }
        Err(syntax_error(p, "Unterminated string."))
    }

    fn read_name(&self, start: usize) -> Token {
        let mut p = start + 1;
        while is_name_continue(self.at(p)) {
            p += 1;
        }
        Self::token(TokenKind::Name, start, p, Some(self.slice(start, p)))
    }
}

/// `dedentBlockStringLines`
fn dedent_block_string_lines(lines: &[Vec<u16>]) -> Vec<Vec<u16>> {
    let leading = |l: &[u16]| l.iter().take_while(|&&c| c == 0x20 || c == 0x09).count();
    let mut common = usize::MAX;
    let mut first_non_empty: Option<usize> = None;
    let mut last_non_empty: isize = -1;
    for (i, line) in lines.iter().enumerate() {
        let indent = leading(line);
        if indent == line.len() {
            continue;
        }
        first_non_empty.get_or_insert(i);
        last_non_empty = i as isize;
        if i != 0 && indent < common {
            common = indent;
        }
    }
    let first = first_non_empty.unwrap_or(0);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                l.clone()
            } else {
                l[common.min(l.len())..].to_vec()
            }
        })
        .skip(first)
        .take((last_non_empty + 1 - first as isize).max(0) as usize)
        .collect()
}

/// The parser over a lexer (`Parser`).
pub struct Parser {
    lexer: Lexer,
    token: Token,
}

impl Parser {
    fn new(source: &[u16]) -> Self {
        Parser {
            lexer: Lexer {
                body: source.to_vec(),
            },
            token: Token {
                kind: TokenKind::Sof,
                start: 0,
                end: 0,
                value: None,
            },
        }
    }

    /// `lexer.lookahead()`: the next non-comment token after the current one.
    fn lookahead(&self) -> PResult<Token> {
        if self.token.kind == TokenKind::Eof {
            return Ok(self.token.clone());
        }
        let mut t = self.lexer.read_next(self.token.end)?;
        while t.kind == TokenKind::Comment {
            t = self.lexer.read_next(t.end)?;
        }
        Ok(t)
    }

    fn advance(&mut self) -> PResult<()> {
        self.token = self.lookahead()?;
        Ok(())
    }

    fn peek(&self, kind: TokenKind) -> bool {
        self.token.kind == kind
    }

    fn expect_token(&mut self, kind: TokenKind) -> PResult<Token> {
        if self.token.kind == kind {
            let t = self.token.clone();
            self.advance()?;
            return Ok(t);
        }
        Err(syntax_error(
            self.token.start,
            format!(
                "Expected {}, found {}.",
                kind.desc(),
                token_desc(&self.token)
            ),
        ))
    }

    fn expect_optional_token(&mut self, kind: TokenKind) -> PResult<bool> {
        if self.token.kind == kind {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect_keyword(&mut self, value: &str) -> PResult<()> {
        if self.token.kind == TokenKind::Name && self.token.value.as_deref() == Some(value) {
            return self.advance();
        }
        Err(syntax_error(
            self.token.start,
            format!("Expected \"{value}\", found {}.", token_desc(&self.token)),
        ))
    }

    fn expect_optional_keyword(&mut self, value: &str) -> PResult<bool> {
        if self.token.kind == TokenKind::Name && self.token.value.as_deref() == Some(value) {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn unexpected(&self, token: Option<&Token>) -> SyntaxError {
        let t = token.unwrap_or(&self.token);
        syntax_error(t.start, format!("Unexpected {}.", token_desc(t)))
    }

    fn any<T>(
        &mut self,
        open: TokenKind,
        mut f: impl FnMut(&mut Self) -> PResult<T>,
        close: TokenKind,
    ) -> PResult<Vec<T>> {
        self.expect_token(open)?;
        let mut nodes = Vec::new();
        while !self.expect_optional_token(close)? {
            nodes.push(f(self)?);
        }
        Ok(nodes)
    }

    fn optional_many<T>(
        &mut self,
        open: TokenKind,
        mut f: impl FnMut(&mut Self) -> PResult<T>,
        close: TokenKind,
    ) -> PResult<Vec<T>> {
        if self.expect_optional_token(open)? {
            let mut nodes = Vec::new();
            loop {
                nodes.push(f(self)?);
                if self.expect_optional_token(close)? {
                    break;
                }
            }
            return Ok(nodes);
        }
        Ok(Vec::new())
    }

    fn many<T>(
        &mut self,
        open: TokenKind,
        mut f: impl FnMut(&mut Self) -> PResult<T>,
        close: TokenKind,
    ) -> PResult<Vec<T>> {
        self.expect_token(open)?;
        let mut nodes = Vec::new();
        loop {
            nodes.push(f(self)?);
            if self.expect_optional_token(close)? {
                break;
            }
        }
        Ok(nodes)
    }

    fn delimited_many<T>(
        &mut self,
        delimiter: TokenKind,
        mut f: impl FnMut(&mut Self) -> PResult<T>,
    ) -> PResult<Vec<T>> {
        self.expect_optional_token(delimiter)?;
        let mut nodes = Vec::new();
        loop {
            nodes.push(f(self)?);
            if !self.expect_optional_token(delimiter)? {
                break;
            }
        }
        Ok(nodes)
    }

    fn parse_name(&mut self) -> PResult<Name> {
        let t = self.expect_token(TokenKind::Name)?;
        Ok(Name {
            value: t.value.unwrap_or_default(),
            pos: t.start,
        })
    }

    fn parse_document(&mut self) -> PResult<Document> {
        let definitions = self.many(TokenKind::Sof, Self::parse_definition, TokenKind::Eof)?;
        Ok(Document { definitions })
    }

    fn peek_description(&self) -> bool {
        self.peek(TokenKind::String) || self.peek(TokenKind::BlockString)
    }

    fn parse_description(&mut self) -> PResult<Option<String>> {
        if self.peek_description() {
            let t = self.token.clone();
            self.advance()?;
            return Ok(t.value);
        }
        Ok(None)
    }

    fn parse_definition(&mut self) -> PResult<Definition> {
        if self.peek(TokenKind::BraceL) {
            return Ok(Definition::Operation(self.parse_operation_definition()?));
        }
        let has_description = self.peek_description();
        let keyword = if has_description {
            self.lookahead()?
        } else {
            self.token.clone()
        };
        if has_description && keyword.kind == TokenKind::BraceL {
            return Err(syntax_error(
                self.token.start,
                "Unexpected description, descriptions are not supported on shorthand queries.",
            ));
        }
        if keyword.kind == TokenKind::Name {
            let kw = keyword.value.clone().unwrap_or_default();
            let ts = |kind| Some(kind);
            let type_system = match kw.as_str() {
                "schema" => ts(TypeSystemKind::Schema),
                "scalar" => ts(TypeSystemKind::Scalar),
                "type" => ts(TypeSystemKind::Object),
                "interface" => ts(TypeSystemKind::Interface),
                "union" => ts(TypeSystemKind::Union),
                "enum" => ts(TypeSystemKind::Enum),
                "input" => ts(TypeSystemKind::InputObject),
                "directive" => ts(TypeSystemKind::Directive),
                _ => None,
            };
            if let Some(kind) = type_system {
                return Ok(Definition::TypeSystem(
                    self.parse_type_system_definition(kind)?,
                ));
            }
            match kw.as_str() {
                "query" | "mutation" | "subscription" => {
                    return Ok(Definition::Operation(self.parse_operation_definition()?));
                }
                "fragment" => return Ok(Definition::Fragment(self.parse_fragment_definition()?)),
                _ => {}
            }
            if has_description {
                return Err(syntax_error(
                    self.token.start,
                    "Unexpected description, only GraphQL definitions support descriptions.",
                ));
            }
            if kw == "extend" {
                return Ok(Definition::TypeSystem(self.parse_type_system_extension()?));
            }
        }
        Err(self.unexpected(Some(&keyword)))
    }

    fn parse_operation_definition(&mut self) -> PResult<OperationDefinition> {
        let start = self.token.start;
        if self.peek(TokenKind::BraceL) {
            return Ok(OperationDefinition {
                operation: OperationType::Query,
                name: None,
                variable_definitions: Vec::new(),
                directives: Vec::new(),
                selection_set: self.parse_selection_set()?,
                pos: start,
            });
        }
        self.parse_description()?;
        let operation = self.parse_operation_type()?;
        let name = if self.peek(TokenKind::Name) {
            Some(self.parse_name()?)
        } else {
            None
        };
        Ok(OperationDefinition {
            operation,
            name,
            variable_definitions: self.parse_variable_definitions()?,
            directives: self.parse_directives(false)?,
            selection_set: self.parse_selection_set()?,
            pos: start,
        })
    }

    fn parse_operation_type(&mut self) -> PResult<OperationType> {
        let t = self.expect_token(TokenKind::Name)?;
        match t.value.as_deref() {
            Some("query") => Ok(OperationType::Query),
            Some("mutation") => Ok(OperationType::Mutation),
            Some("subscription") => Ok(OperationType::Subscription),
            _ => Err(self.unexpected(Some(&t))),
        }
    }

    fn parse_variable_definitions(&mut self) -> PResult<Vec<VariableDefinition>> {
        self.optional_many(
            TokenKind::ParenL,
            Self::parse_variable_definition,
            TokenKind::ParenR,
        )
    }

    fn parse_variable_definition(&mut self) -> PResult<VariableDefinition> {
        let start = self.token.start;
        self.parse_description()?;
        let variable = self.parse_variable()?;
        self.expect_token(TokenKind::Colon)?;
        let ty = self.parse_type_reference()?;
        let default_value = if self.expect_optional_token(TokenKind::Equals)? {
            Some(self.parse_value_literal(true)?)
        } else {
            None
        };
        Ok(VariableDefinition {
            variable,
            ty,
            default_value,
            directives: self.parse_directives(true)?,
            pos: start,
        })
    }

    fn parse_variable(&mut self) -> PResult<Variable> {
        let start = self.token.start;
        self.expect_token(TokenKind::Dollar)?;
        Ok(Variable {
            name: self.parse_name()?,
            pos: start,
        })
    }

    fn parse_selection_set(&mut self) -> PResult<SelectionSet> {
        let start = self.token.start;
        Ok(SelectionSet {
            selections: self.many(TokenKind::BraceL, Self::parse_selection, TokenKind::BraceR)?,
            pos: start,
        })
    }

    fn parse_selection(&mut self) -> PResult<Selection> {
        if self.peek(TokenKind::Spread) {
            self.parse_fragment()
        } else {
            Ok(Selection::Field(self.parse_field()?))
        }
    }

    fn parse_field(&mut self) -> PResult<Field> {
        let start = self.token.start;
        let name_or_alias = self.parse_name()?;
        let (alias, name) = if self.expect_optional_token(TokenKind::Colon)? {
            (Some(name_or_alias), self.parse_name()?)
        } else {
            (None, name_or_alias)
        };
        let arguments = self.parse_arguments(false)?;
        let directives = self.parse_directives(false)?;
        let selection_set = if self.peek(TokenKind::BraceL) {
            Some(self.parse_selection_set()?)
        } else {
            None
        };
        Ok(Field {
            alias,
            name,
            arguments,
            directives,
            selection_set,
            pos: start,
        })
    }

    fn parse_arguments(&mut self, is_const: bool) -> PResult<Vec<Argument>> {
        self.optional_many(
            TokenKind::ParenL,
            |p| p.parse_argument(is_const),
            TokenKind::ParenR,
        )
    }

    fn parse_argument(&mut self, is_const: bool) -> PResult<Argument> {
        let start = self.token.start;
        let name = self.parse_name()?;
        self.expect_token(TokenKind::Colon)?;
        Ok(Argument {
            name,
            value: self.parse_value_literal(is_const)?,
            pos: start,
        })
    }

    fn parse_fragment(&mut self) -> PResult<Selection> {
        let start = self.token.start;
        self.expect_token(TokenKind::Spread)?;
        let has_type_condition = self.expect_optional_keyword("on")?;
        if !has_type_condition && self.peek(TokenKind::Name) {
            let name = self.parse_fragment_name()?;
            return Ok(Selection::FragmentSpread(FragmentSpread {
                name,
                directives: self.parse_directives(false)?,
                pos: start,
            }));
        }
        let type_condition = if has_type_condition {
            Some(self.parse_named_type()?)
        } else {
            None
        };
        Ok(Selection::InlineFragment(InlineFragment {
            type_condition,
            directives: self.parse_directives(false)?,
            selection_set: self.parse_selection_set()?,
            pos: start,
        }))
    }

    fn parse_fragment_definition(&mut self) -> PResult<FragmentDefinition> {
        let start = self.token.start;
        self.parse_description()?;
        self.expect_keyword("fragment")?;
        let name = self.parse_fragment_name()?;
        self.expect_keyword("on")?;
        let type_condition = self.parse_named_type()?;
        Ok(FragmentDefinition {
            name,
            type_condition,
            directives: self.parse_directives(false)?,
            selection_set: self.parse_selection_set()?,
            pos: start,
        })
    }

    fn parse_fragment_name(&mut self) -> PResult<Name> {
        if self.token.value.as_deref() == Some("on") {
            return Err(self.unexpected(None));
        }
        self.parse_name()
    }

    fn parse_value_literal(&mut self, is_const: bool) -> PResult<Value> {
        let t = self.token.clone();
        match t.kind {
            TokenKind::BracketL => {
                let values = self.any(
                    TokenKind::BracketL,
                    |p| p.parse_value_literal(is_const),
                    TokenKind::BracketR,
                )?;
                Ok(Value::List(values, t.start))
            }
            TokenKind::BraceL => {
                let fields = self.any(
                    TokenKind::BraceL,
                    |p| p.parse_object_field(is_const),
                    TokenKind::BraceR,
                )?;
                Ok(Value::Object(fields, t.start))
            }
            TokenKind::Int => {
                self.advance()?;
                Ok(Value::Int(t.value.unwrap_or_default(), t.start))
            }
            TokenKind::Float => {
                self.advance()?;
                Ok(Value::Float(t.value.unwrap_or_default(), t.start))
            }
            TokenKind::String | TokenKind::BlockString => {
                self.advance()?;
                Ok(Value::String {
                    value: t.value.unwrap_or_default(),
                    block: t.kind == TokenKind::BlockString,
                    pos: t.start,
                })
            }
            TokenKind::Name => {
                self.advance()?;
                Ok(match t.value.as_deref() {
                    Some("true") => Value::Boolean(true, t.start),
                    Some("false") => Value::Boolean(false, t.start),
                    Some("null") => Value::Null(t.start),
                    _ => Value::Enum(t.value.unwrap_or_default(), t.start),
                })
            }
            TokenKind::Dollar => {
                if is_const {
                    self.expect_token(TokenKind::Dollar)?;
                    if self.token.kind == TokenKind::Name {
                        let var = self.token.value.clone().unwrap_or_default();
                        return Err(syntax_error(
                            t.start,
                            format!("Unexpected variable \"${var}\" in constant value."),
                        ));
                    }
                    return Err(self.unexpected(Some(&t)));
                }
                Ok(Value::Variable(self.parse_variable()?))
            }
            _ => Err(self.unexpected(None)),
        }
    }

    fn parse_object_field(&mut self, is_const: bool) -> PResult<ObjectField> {
        let start = self.token.start;
        let name = self.parse_name()?;
        self.expect_token(TokenKind::Colon)?;
        Ok(ObjectField {
            name,
            value: self.parse_value_literal(is_const)?,
            pos: start,
        })
    }

    fn parse_directives(&mut self, is_const: bool) -> PResult<Vec<Directive>> {
        let mut directives = Vec::new();
        while self.peek(TokenKind::At) {
            let start = self.token.start;
            self.expect_token(TokenKind::At)?;
            let name = self.parse_name()?;
            let arguments = self.parse_arguments(is_const)?;
            directives.push(Directive {
                name,
                arguments,
                pos: start,
            });
        }
        Ok(directives)
    }

    fn parse_type_reference(&mut self) -> PResult<TypeNode> {
        let start = self.token.start;
        let ty = if self.expect_optional_token(TokenKind::BracketL)? {
            let inner = self.parse_type_reference()?;
            self.expect_token(TokenKind::BracketR)?;
            TypeNode::List(Box::new(inner), start)
        } else {
            TypeNode::Named(self.parse_named_type()?)
        };
        if self.expect_optional_token(TokenKind::Bang)? {
            return Ok(TypeNode::NonNull(Box::new(ty), start));
        }
        Ok(ty)
    }

    fn parse_named_type(&mut self) -> PResult<NamedType> {
        let start = self.token.start;
        Ok(NamedType {
            name: self.parse_name()?,
            pos: start,
        })
    }

    // ------------------------------------------------------------ type system

    fn empty_definition(kind: TypeSystemKind, extension: bool, pos: usize) -> TypeSystemDefinition {
        TypeSystemDefinition {
            kind,
            extension,
            description: None,
            name: None,
            directives: Vec::new(),
            operation_types: Vec::new(),
            interfaces: Vec::new(),
            fields: Vec::new(),
            input_fields: Vec::new(),
            types: Vec::new(),
            values: Vec::new(),
            repeatable: false,
            locations: Vec::new(),
            pos,
        }
    }

    fn parse_type_system_definition(
        &mut self,
        kind: TypeSystemKind,
    ) -> PResult<TypeSystemDefinition> {
        let start = self.token.start;
        let mut def = Self::empty_definition(kind, false, start);
        def.description = self.parse_description()?;
        match kind {
            TypeSystemKind::Schema => {
                self.expect_keyword("schema")?;
                def.directives = self.parse_directives(true)?;
                def.operation_types = self.many(
                    TokenKind::BraceL,
                    Self::parse_operation_type_definition,
                    TokenKind::BraceR,
                )?;
            }
            TypeSystemKind::Scalar => {
                self.expect_keyword("scalar")?;
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
            }
            TypeSystemKind::Object | TypeSystemKind::Interface => {
                self.expect_keyword(if kind == TypeSystemKind::Object {
                    "type"
                } else {
                    "interface"
                })?;
                def.name = Some(self.parse_name()?);
                def.interfaces = self.parse_implements_interfaces()?;
                def.directives = self.parse_directives(true)?;
                def.fields = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_field_definition,
                    TokenKind::BraceR,
                )?;
            }
            TypeSystemKind::Union => {
                self.expect_keyword("union")?;
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.types = self.parse_union_member_types()?;
            }
            TypeSystemKind::Enum => {
                self.expect_keyword("enum")?;
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.values = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_enum_value_definition,
                    TokenKind::BraceR,
                )?;
            }
            TypeSystemKind::InputObject => {
                self.expect_keyword("input")?;
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.input_fields = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_input_value_def,
                    TokenKind::BraceR,
                )?;
            }
            TypeSystemKind::Directive => {
                self.expect_keyword("directive")?;
                self.expect_token(TokenKind::At)?;
                def.name = Some(self.parse_name()?);
                def.input_fields = self.optional_many(
                    TokenKind::ParenL,
                    Self::parse_input_value_def,
                    TokenKind::ParenR,
                )?;
                def.repeatable = self.expect_optional_keyword("repeatable")?;
                self.expect_keyword("on")?;
                def.locations =
                    self.delimited_many(TokenKind::Pipe, Self::parse_directive_location)?;
            }
        }
        Ok(def)
    }

    fn parse_operation_type_definition(&mut self) -> PResult<(OperationType, NamedType, Pos)> {
        let start = self.token.start;
        let operation = self.parse_operation_type()?;
        self.expect_token(TokenKind::Colon)?;
        Ok((operation, self.parse_named_type()?, start))
    }

    fn parse_implements_interfaces(&mut self) -> PResult<Vec<NamedType>> {
        if self.expect_optional_keyword("implements")? {
            return self.delimited_many(TokenKind::Amp, Self::parse_named_type);
        }
        Ok(Vec::new())
    }

    fn parse_field_definition(&mut self) -> PResult<FieldDefinition> {
        let start = self.token.start;
        let description = self.parse_description()?;
        let name = self.parse_name()?;
        let arguments = self.optional_many(
            TokenKind::ParenL,
            Self::parse_input_value_def,
            TokenKind::ParenR,
        )?;
        self.expect_token(TokenKind::Colon)?;
        let ty = self.parse_type_reference()?;
        let directives = self.parse_directives(true)?;
        Ok(FieldDefinition {
            description,
            name,
            arguments,
            ty,
            directives,
            pos: start,
        })
    }

    fn parse_input_value_def(&mut self) -> PResult<InputValueDefinition> {
        let start = self.token.start;
        let description = self.parse_description()?;
        let name = self.parse_name()?;
        self.expect_token(TokenKind::Colon)?;
        let ty = self.parse_type_reference()?;
        let default_value = if self.expect_optional_token(TokenKind::Equals)? {
            Some(self.parse_value_literal(true)?)
        } else {
            None
        };
        let directives = self.parse_directives(true)?;
        Ok(InputValueDefinition {
            description,
            name,
            ty,
            default_value,
            directives,
            pos: start,
        })
    }

    fn parse_union_member_types(&mut self) -> PResult<Vec<NamedType>> {
        if self.expect_optional_token(TokenKind::Equals)? {
            return self.delimited_many(TokenKind::Pipe, Self::parse_named_type);
        }
        Ok(Vec::new())
    }

    fn parse_enum_value_definition(&mut self) -> PResult<EnumValueDefinition> {
        let start = self.token.start;
        let description = self.parse_description()?;
        if matches!(self.token.value.as_deref(), Some("true" | "false" | "null")) {
            return Err(syntax_error(
                self.token.start,
                format!(
                    "{} is reserved and cannot be used for an enum value.",
                    token_desc(&self.token)
                ),
            ));
        }
        let name = self.parse_name()?;
        let directives = self.parse_directives(true)?;
        Ok(EnumValueDefinition {
            description,
            name,
            directives,
            pos: start,
        })
    }

    fn parse_directive_location(&mut self) -> PResult<Name> {
        let start = self.token.clone();
        let name = self.parse_name()?;
        if super::schema::DIRECTIVE_LOCATIONS.contains(&name.value.as_str()) {
            return Ok(name);
        }
        Err(self.unexpected(Some(&start)))
    }

    fn parse_type_system_extension(&mut self) -> PResult<TypeSystemDefinition> {
        let keyword = self.lookahead()?;
        if keyword.kind == TokenKind::Name {
            let kind = match keyword.value.as_deref() {
                Some("schema") => Some(TypeSystemKind::Schema),
                Some("scalar") => Some(TypeSystemKind::Scalar),
                Some("type") => Some(TypeSystemKind::Object),
                Some("interface") => Some(TypeSystemKind::Interface),
                Some("union") => Some(TypeSystemKind::Union),
                Some("enum") => Some(TypeSystemKind::Enum),
                Some("input") => Some(TypeSystemKind::InputObject),
                _ => None,
            };
            if let Some(kind) = kind {
                return self.parse_extension(kind, keyword.value.unwrap_or_default());
            }
        }
        Err(self.unexpected(Some(&keyword)))
    }

    fn parse_extension(
        &mut self,
        kind: TypeSystemKind,
        keyword: String,
    ) -> PResult<TypeSystemDefinition> {
        let start = self.token.start;
        self.expect_keyword("extend")?;
        self.expect_keyword(&keyword)?;
        let mut def = Self::empty_definition(kind, true, start);
        let empty = match kind {
            TypeSystemKind::Schema => {
                def.directives = self.parse_directives(true)?;
                def.operation_types = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_operation_type_definition,
                    TokenKind::BraceR,
                )?;
                def.directives.is_empty() && def.operation_types.is_empty()
            }
            TypeSystemKind::Scalar => {
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.directives.is_empty()
            }
            TypeSystemKind::Object | TypeSystemKind::Interface => {
                def.name = Some(self.parse_name()?);
                def.interfaces = self.parse_implements_interfaces()?;
                def.directives = self.parse_directives(true)?;
                def.fields = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_field_definition,
                    TokenKind::BraceR,
                )?;
                def.interfaces.is_empty() && def.directives.is_empty() && def.fields.is_empty()
            }
            TypeSystemKind::Union => {
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.types = self.parse_union_member_types()?;
                def.directives.is_empty() && def.types.is_empty()
            }
            TypeSystemKind::Enum => {
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.values = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_enum_value_definition,
                    TokenKind::BraceR,
                )?;
                def.directives.is_empty() && def.values.is_empty()
            }
            TypeSystemKind::InputObject => {
                def.name = Some(self.parse_name()?);
                def.directives = self.parse_directives(true)?;
                def.input_fields = self.optional_many(
                    TokenKind::BraceL,
                    Self::parse_input_value_def,
                    TokenKind::BraceR,
                )?;
                def.directives.is_empty() && def.input_fields.is_empty()
            }
            TypeSystemKind::Directive => true,
        };
        if empty {
            return Err(self.unexpected(None));
        }
        Ok(def)
    }
}

/// UTF-16 code units of a source text.
pub fn utf16(source: &str) -> Vec<u16> {
    source.encode_utf16().collect()
}

/// `parse(source)`
pub fn parse(source: &[u16]) -> Result<Document, SyntaxError> {
    let mut parser = Parser::new(source);
    parser.parse_document()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(src: &str) -> (String, (usize, usize)) {
        let s = utf16(src);
        let e = parse(&s).unwrap_err();
        (e.message, location(&s, e.position))
    }

    #[test]
    fn syntax_errors_match_graphql_js() {
        assert_eq!(
            err("{ nope"),
            ("Syntax Error: Expected Name, found <EOF>.".into(), (1, 7))
        );
        assert_eq!(
            err("{ a(x: 01) }").0,
            "Syntax Error: Invalid number, unexpected digit after 0: \"1\"."
        );
        assert_eq!(
            err("{ a(x: 'b') }").0,
            "Syntax Error: Unexpected single quote character ('), did you mean to use a double quote (\")?"
        );
        assert_eq!(err("query { a } ]").0, "Syntax Error: Unexpected \"]\".");
        assert_eq!(
            err("fragment on on X { a }").0,
            "Syntax Error: Unexpected Name \"on\"."
        );
        assert_eq!(
            err("{ a(x: \"\\q\") }").0,
            "Syntax Error: Invalid character escape sequence: \"\\q\"."
        );
        assert_eq!(err("").0, "Syntax Error: Unexpected <EOF>.");
        assert_eq!(
            err("{ a(x: 1.) }").0,
            "Syntax Error: Invalid number, expected digit but got: \")\"."
        );
        assert_eq!(err("\n\n  { a(x: \"x) }").1, (3, 15));
    }

    #[test]
    fn parses_operations_and_type_system() {
        let s = utf16(
            "query Q($a: [Int!]! = [1]) @x { a: b(c: {d: $a}) ...F ... on T { e } } fragment F on T { f } type T { f(a: Int = 1): String @deprecated }",
        );
        let doc = parse(&s).unwrap();
        assert_eq!(doc.definitions.len(), 3);
        let s = utf16("\"\"\"\n  hi\n    there\n\"\"\" scalar X");
        let doc = parse(&s).unwrap();
        match &doc.definitions[0] {
            Definition::TypeSystem(d) => assert_eq!(d.description.as_deref(), Some("hi\n  there")),
            _ => panic!(),
        }
    }
}
