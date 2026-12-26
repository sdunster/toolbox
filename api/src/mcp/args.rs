//! A tool's arguments as a struct: [`tool_args!`] declares the fields once,
//! and both the tool's `inputSchema` and the reading of a call come from that
//! declaration, so they can't disagree.
//!
//! ```ignore
//! tool_args! {
//!     pub struct FinalizeInvoice {
//!         invoice_id: String,
//!         issue_date: String = "YYYY-MM-DD; may be in the past.",
//!         number: Option<WholeNumber> = "Owner-only: …" => { "minimum": 1 },
//!         due_date: Option<String> = "YYYY-MM-DD, on or after issueDate. Optional.",
//!     }
//! }
//! ```
//!
//! A field is `name: Type`, then optionally `= "description"`, then optionally
//! `=> { … }` with further JSON Schema keywords. Its JSON name is the field's
//! in camelCase. **The type says everything else** (see [`Arg`]'s
//! implementations): an `Option`, a `Vec`, a `bool` or an [`OrDefault`] may be
//! left out, anything else is required. A struct declared this way is itself
//! an [`Arg`], for an object or (in a `Vec`) a list of them, and [`Flat`]
//! includes its fields in another's.
//!
//! **Reading is lenient**, as an AI client's calls need: an argument of the
//! wrong type counts as left out, and one the tool doesn't have is ignored. A
//! required one that is missing is refused by name. A struct can ask for more
//! care with `reading: …` (see [`Reading`]), for when guessing what was meant
//! would do harm. So can a list, by its type ([`Every`], [`OrOne`]).
//!
//! Only the shape is checked here. What a value may be (a real date, a price
//! in range, an id the caller can see) is the service's to say.

use serde_json::{Map, Value, json};

/// One argument, or one element of a list of them.
pub trait Arg: Sized {
    /// Its JSON Schema, without a description.
    fn schema() -> Value;

    /// Read it from what the caller sent. `Ok(None)` is a value of the wrong
    /// type; an `Err` is a message for the caller. `path` names it there.
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String>;

    /// Its value when it is left out, or `None` if it can't be.
    fn absent() -> Option<Self> {
        None
    }

    /// The schema's `default`, for a type whose [`absent`](Self::absent)
    /// value is worth stating.
    fn default_json() -> Option<Value> {
        None
    }

    /// Add it to the schema of the struct it is a field of.
    fn describe(name: &str, notes: Notes, object: &mut ObjectSchema) {
        let mut schema = Self::schema();
        if let Some(default) = Self::default_json() {
            schema["default"] = default;
        }
        if let Some(description) = notes.description {
            schema["description"] = json!(description);
        }
        if let Some(Value::Object(more)) = notes.more {
            for (key, value) in more {
                schema[key.as_str()] = value;
            }
        }
        if Self::absent().is_none() {
            object.required.push(name.to_string());
        }
        object.properties.insert(name.to_string(), schema);
    }

    /// Read it as a field of a struct. `None` if it can't be, which `from`
    /// has then taken note of.
    fn read(name: &str, from: &mut Reader<'_>) -> Option<Self> {
        from.field(name)
    }
}

/// What a struct makes of arguments it doesn't understand. In all but
/// [`Strict`](Self::Strict) a `null` is an argument left out, and a required
/// one of the wrong type is a missing one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// One of the wrong type is left out, and an unknown one ignored.
    Lenient,
    /// One of the wrong type is refused, and an unknown one ignored.
    Typed,
    /// Both are refused.
    Exact,
    /// Both are refused, and so is a `null`.
    Strict,
}

/// A struct declared with [`tool_args!`].
pub trait Fields: Sized {
    const READING: Reading;
    /// How the required arguments are named when one is missing: the first of
    /// these with a missing one in it. Empty means all of them together.
    const MISSING: &'static [&'static str];

    fn describe_fields(object: &mut ObjectSchema);
    fn read_fields(from: &mut Reader<'_>) -> Option<Self>;
}

/// What a field's declaration says beyond its type.
pub struct Notes {
    pub description: Option<String>,
    pub more: Option<Value>,
}

/// The JSON Schema of an object, being put together.
#[derive(Default)]
pub struct ObjectSchema {
    properties: Map<String, Value>,
    required: Vec<String>,
}

/// The arguments of one object, being read.
pub struct Reader<'a> {
    /// `None` when the caller sent something that isn't an object.
    source: Option<&'a Map<String, Value>>,
    /// What the object is called in messages; empty at the top.
    path: &'a str,
    reading: Reading,
    known: Vec<String>,
    required: Vec<String>,
    missing: Vec<String>,
    /// The first thing wrong other than a missing argument.
    invalid: Option<String>,
}

impl Reader<'_> {
    fn path_of(&self, name: &str) -> String {
        if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.path)
        }
    }

    fn field<T: Arg>(&mut self, name: &str) -> Option<T> {
        self.known.push(name.to_string());
        let absent = T::absent();
        if absent.is_none() {
            self.required.push(name.to_string());
        }
        if let Some(value) = self.source.and_then(|s| s.get(name)) {
            let path = self.path_of(name);
            let problem = match T::parse(&path, value) {
                Ok(Some(parsed)) => return Some(parsed),
                Ok(None) => {
                    let refused = match self.reading {
                        Reading::Lenient => false,
                        Reading::Typed | Reading::Exact => absent.is_some() && !value.is_null(),
                        Reading::Strict => true,
                    };
                    refused.then(|| wrong_type(&path))
                }
                Err(problem) => Some(problem),
            };
            if let Some(problem) = problem {
                self.invalid.get_or_insert(problem);
                return None;
            }
        }
        if absent.is_none() {
            self.missing.push(name.to_string());
        }
        absent
    }

    /// The first problem met, if any: a missing argument before a bad one.
    fn problem(self, groups: &[&str]) -> Option<String> {
        if !self.missing.is_empty() {
            let all = self.required.join("/");
            let group = groups
                .iter()
                .copied()
                .find(|g| g.split('/').any(|n| self.missing.iter().any(|m| m == n)))
                .unwrap_or(&all);
            return Some(missing(&self.path_of(group)));
        }
        let ignores_unknown = matches!(self.reading, Reading::Lenient | Reading::Typed);
        if self.invalid.is_some() || ignores_unknown {
            return self.invalid;
        }
        self.source?
            .keys()
            .find(|k| !self.known.contains(k))
            .map(|k| format!("\"{}\" is not an argument here", self.path_of(k)))
    }
}

/// What a caller is told about a required argument they left out.
pub fn missing(name: &str) -> String {
    format!("Missing or invalid \"{name}\" argument")
}

/// What a caller is told of an argument of the wrong type.
pub fn wrong_type(path: &str) -> String {
    format!("\"{path}\" is the wrong type")
}

/// The `inputSchema` of a tool taking `T`.
pub fn object_schema<T: Fields>() -> Value {
    let mut object = ObjectSchema::default();
    T::describe_fields(&mut object);
    let mut schema = json!({ "type": "object", "properties": object.properties });
    if !object.required.is_empty() {
        schema["required"] = json!(object.required);
    }
    schema
}

/// Read a `T` from `value`, called `path` in messages (empty for a tool's own
/// arguments).
pub fn read_object<T: Fields>(path: &str, value: &Value) -> Result<T, String> {
    let mut reader = Reader {
        source: value.as_object(),
        path,
        reading: T::READING,
        known: vec![],
        required: vec![],
        missing: vec![],
        invalid: None,
    };
    let read = T::read_fields(&mut reader);
    match (reader.problem(T::MISSING), read) {
        (Some(problem), _) => Err(problem),
        (None, Some(args)) => Ok(args),
        (None, None) => Err("Invalid arguments".to_string()),
    }
}

/// `issue_date` as `issueDate`.
pub fn camel_case(field: &str) -> String {
    let mut words = field.trim_start_matches("r#").split('_');
    let mut name = words.next().unwrap_or_default().to_string();
    for word in words {
        let mut chars = word.chars();
        name.extend(chars.next().map(|c| c.to_ascii_uppercase()));
        name.push_str(chars.as_str());
    }
    name
}

/// Declare a tool's arguments. See the [module](self).
macro_rules! tool_args {
    ($(
        $(#[$meta:meta])*
        $vis:vis struct $name:ident
        $(, missing: [$($group:literal),+ $(,)?])?
        $(, reading: $reading:ident)?
        {
            $(
                $(#[$field_meta:meta])*
                $field:ident : $ty:ty $(= $description:expr)? $(=> $more:tt)?
            ),* $(,)?
        }
    )*) => {$(
        $(#[$meta])*
        #[derive(Clone, Debug)]
        $vis struct $name {
            $($(#[$field_meta])* pub $field: $ty,)*
        }

        impl $crate::mcp::args::Fields for $name {
            const READING: $crate::mcp::args::Reading = {
                use $crate::mcp::args::Reading;
                let given: &[Reading] = &[$(Reading::$reading)?];
                if given.is_empty() { Reading::Lenient } else { given[0] }
            };
            const MISSING: &'static [&'static str] = &[$($($group),+)?];

            #[allow(unused_variables)] // for a struct with no fields
            fn describe_fields(object: &mut $crate::mcp::args::ObjectSchema) {
                $(<$ty as $crate::mcp::args::Arg>::describe(
                    &$crate::mcp::args::camel_case(stringify!($field)),
                    $crate::mcp::args::Notes {
                        description: None $(.or(Some($description.to_string())))?,
                        more: None $(.or(Some(serde_json::json!($more))))?,
                    },
                    object,
                );)*
            }

            #[allow(unused_variables)]
            fn read_fields(from: &mut $crate::mcp::args::Reader<'_>) -> Option<Self> {
                // Each is read before any is given up on, so that every
                // missing one is known.
                $(let $field = <$ty as $crate::mcp::args::Arg>::read(
                    &$crate::mcp::args::camel_case(stringify!($field)),
                    from,
                );)*
                Some(Self { $($field: $field?),* })
            }
        }

        impl $crate::mcp::args::Arg for $name {
            fn schema() -> serde_json::Value {
                $crate::mcp::args::object_schema::<Self>()
            }
            fn parse(
                path: &str,
                value: &serde_json::Value,
            ) -> Result<Option<Self>, String> {
                let read = $crate::mcp::args::read_object(path, value)?;
                // Without a required field, anything reads as an empty one.
                Ok(value.is_object().then_some(read))
            }
        }
    )*};
}
pub(crate) use tool_args;

// ── The types an argument can have ──────────────────────────────────────────

impl Arg for String {
    fn schema() -> Value {
        json!({ "type": "string" })
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(value.as_str().map(str::to_string))
    }
}

impl Arg for i64 {
    fn schema() -> Value {
        json!({ "type": "integer" })
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(value.as_i64())
    }
}

impl Arg for i32 {
    fn schema() -> Value {
        i64::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        value
            .as_i64()
            .map(|n| i32::try_from(n).map_err(|_| format!("\"{path}\" is out of range")))
            .transpose()
    }
}

/// Off unless it is given; use `Option<bool>` when leaving it out means
/// something else.
impl Arg for bool {
    fn schema() -> Value {
        json!({ "type": "boolean" })
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(value.as_bool())
    }
    fn absent() -> Option<Self> {
        Some(false)
    }
    fn default_json() -> Option<Value> {
        Some(json!(false))
    }
}

impl<T: Arg> Arg for Option<T> {
    fn schema() -> Value {
        T::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(T::parse(path, value)?.map(Some))
    }
    fn absent() -> Option<Self> {
        Some(None)
    }
}

/// Empty when left out. An element of the wrong type is left out too.
impl<T: Arg> Arg for Vec<T> {
    fn schema() -> Value {
        json!({ "type": "array", "items": T::schema() })
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        let Some(elements) = value.as_array() else {
            return Ok(None);
        };
        let mut parsed = Vec::with_capacity(elements.len());
        for (i, element) in elements.iter().enumerate() {
            parsed.extend(T::parse(&format!("{path}[{i}]"), element)?);
        }
        Ok(Some(parsed))
    }
    fn absent() -> Option<Self> {
        Some(vec![])
    }
}

/// A list that must have something in it.
#[derive(Clone, Debug)]
pub struct NonEmpty<T>(pub Vec<T>);

impl<T: Arg> Arg for NonEmpty<T> {
    fn schema() -> Value {
        json!({ "type": "array", "items": T::schema(), "minItems": 1 })
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(Vec::parse(path, value)?.filter(|v| !v.is_empty()).map(Self))
    }
}

/// A list that is refused for having an element of the wrong type in it. It
/// can be empty, but not left out.
#[derive(Clone, Debug)]
pub struct Every<T>(pub Vec<T>);

impl<T: Arg> Arg for Every<T> {
    fn schema() -> Value {
        Vec::<T>::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        let Some(elements) = value.as_array() else {
            return Ok(None);
        };
        elements
            .iter()
            .enumerate()
            .map(|(i, element)| {
                let path = format!("{path}[{i}]");
                T::parse(&path, element)?.ok_or_else(|| wrong_type(&path))
            })
            .collect::<Result<_, _>>()
            .map(|parsed| Some(Self(parsed)))
    }
}

/// An [`Every`] that takes a lone value as a list of one.
#[derive(Clone, Debug)]
pub struct OrOne<T>(pub Vec<T>);

impl<T: Arg> Arg for OrOne<T> {
    fn schema() -> Value {
        Vec::<T>::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        if value.is_array() {
            return Ok(Every::parse(path, value)?.map(|e| Self(e.0)));
        }
        if value.is_null() {
            return Ok(None);
        }
        Ok(T::parse(path, value)?.map(|one| Self(vec![one])))
    }
}

/// The fields of `T` as fields of the struct this is in, each read as `T` reads
/// its own.
#[derive(Clone, Debug)]
pub struct Flat<T>(pub T);

impl<T: Fields> Arg for Flat<T> {
    fn schema() -> Value {
        object_schema::<T>()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        read_object(path, value).map(|v| Some(Self(v)))
    }
    fn describe(_: &str, _: Notes, object: &mut ObjectSchema) {
        T::describe_fields(object);
    }
    fn read(_: &str, from: &mut Reader<'_>) -> Option<Self> {
        let outer = std::mem::replace(&mut from.reading, T::READING);
        let read = T::read_fields(from);
        from.reading = outer;
        read.map(Self)
    }
}

/// A decimal as text, which the service parses. A JSON number is taken too,
/// as it is written, and never computed with.
#[derive(Clone, Debug)]
pub struct Decimal(pub String);

impl Arg for Decimal {
    fn schema() -> Value {
        String::schema()
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(match value {
            Value::String(s) => Some(Self(s.clone())),
            Value::Number(n) => Some(Self(n.to_string())),
            _ => None,
        })
    }
}

/// An id. A whole number is taken too, as it is written, so that the service
/// can say there is no such record.
#[derive(Clone, Debug, PartialEq)]
pub struct Id(pub String);

impl Arg for Id {
    fn schema() -> Value {
        String::schema()
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(match value {
            Value::String(s) => Some(Self(s.clone())),
            Value::Number(n) if !n.is_f64() => Some(Self(n.to_string())),
            _ => None,
        })
    }
}

/// A number that is refused, not ignored, when it isn't a whole one: for
/// where leaving it out would do something else that can't be undone.
#[derive(Clone, Copy, Debug)]
pub struct WholeNumber(pub i32);

impl Arg for WholeNumber {
    fn schema() -> Value {
        i32::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(|n| Some(Self(n)))
            .ok_or_else(|| format!("{path} must be a whole number"))
    }
}

/// A field of a tool that changes only what it is given. Text is cleared by
/// an empty string, a number by an explicit `null`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Patch<T> {
    Keep,
    Clear,
    Set(T),
}

impl<T> Patch<T> {
    /// The new value of a field that is now `current`.
    pub fn over(self, current: Option<T>) -> Option<T> {
        match self {
            Self::Keep => current,
            Self::Clear => None,
            Self::Set(value) => Some(value),
        }
    }
}

impl Arg for Patch<String> {
    fn schema() -> Value {
        String::schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(String::parse(path, value)?.map(|s| {
            if s.is_empty() {
                Self::Clear
            } else {
                Self::Set(s)
            }
        }))
    }
    fn absent() -> Option<Self> {
        Some(Self::Keep)
    }
}

/// A [`Patch`] of a number.
macro_rules! number_patch {
    ($($number:ty),*) => {$(
        impl Arg for Patch<$number> {
            fn schema() -> Value {
                json!({ "type": ["integer", "null"] })
            }
            fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
                if value.is_null() {
                    return Ok(Some(Self::Clear));
                }
                Ok(<$number>::parse(path, value)?.map(Self::Set))
            }
            fn absent() -> Option<Self> {
                Some(Self::Keep)
            }
        }
    )*};
}
number_patch!(i32, i64);

/// One of a fixed list of names, which are the schema's `enum`. Declared with
/// [`choices!`], or by hand for an enum that already knows its names, with
/// [`choice_args!`] to make it an [`Arg`].
pub trait Choice: Copy + 'static {
    const ALL: &'static [Self];

    /// The value as the tools write it, e.g. `BANK_FEES`.
    fn name(self) -> String;

    /// What a caller who gave something else is told.
    fn refusal(path: &str, given: &str) -> String {
        format!(
            "\"{given}\" is not a valid \"{path}\" (use one of {})",
            Self::names().join(", ")
        )
    }

    fn names() -> Vec<String> {
        Self::ALL.iter().map(|c| c.name()).collect()
    }

    fn choice_schema() -> Value {
        json!({ "type": "string", "enum": Self::names() })
    }

    fn parse_choice(path: &str, value: &Value) -> Result<Option<Self>, String> {
        let Some(given) = value.as_str() else {
            return Ok(None);
        };
        Self::ALL
            .iter()
            .find(|c| c.name() == given)
            .map(|c| Some(*c))
            .ok_or_else(|| Self::refusal(path, given))
    }
}

/// Make each [`Choice`] an [`Arg`].
macro_rules! choice_args {
    ($($choice:ty),* $(,)?) => {$(
        impl $crate::mcp::args::Arg for $choice {
            fn schema() -> serde_json::Value {
                <Self as $crate::mcp::args::Choice>::choice_schema()
            }
            fn parse(
                path: &str,
                value: &serde_json::Value,
            ) -> Result<Option<Self>, String> {
                <Self as $crate::mcp::args::Choice>::parse_choice(path, value)
            }
        }
    )*};
}
pub(crate) use choice_args;

/// Name an enum's values and make it an [`Arg`]:
/// `choices! { Basis { Cash => "CASH", Accrual => "ACCRUAL" } }`. The order is
/// the schema's; leaving a value out doesn't compile.
macro_rules! choices {
    ($($choice:ty { $($value:ident => $name:literal),+ $(,)? })*) => {$(
        impl $crate::mcp::args::Choice for $choice {
            const ALL: &'static [Self] = &[$(<$choice>::$value),+];
            fn name(self) -> String {
                match self {
                    $(<$choice>::$value => $name.to_string(),)+
                }
            }
        }
        $crate::mcp::args::choice_args!($choice);
    )*};
}
pub(crate) use choices;

/// A [`Choice`] with a default, stated in the schema, for when it's left out.
#[derive(Clone, Copy, Debug)]
pub struct OrDefault<T>(pub T);

impl<T: Choice + Default> Arg for OrDefault<T> {
    fn schema() -> Value {
        T::choice_schema()
    }
    fn parse(path: &str, value: &Value) -> Result<Option<Self>, String> {
        Ok(T::parse_choice(path, value)?.map(Self))
    }
    fn absent() -> Option<Self> {
        Some(Self(T::default()))
    }
    fn default_json() -> Option<Value> {
        Some(json!(T::default().name()))
    }
}

const DEFAULT_PAGE_SIZE: i32 = 20;
const MAX_PAGE_SIZE: i32 = 50;

/// How many rows a page has. Brought into range rather than refused.
#[derive(Clone, Copy, Debug)]
pub struct PageSize(pub i32);

impl Arg for PageSize {
    fn schema() -> Value {
        json!({ "type": "integer", "minimum": 1, "maximum": MAX_PAGE_SIZE })
    }
    fn parse(_: &str, value: &Value) -> Result<Option<Self>, String> {
        let in_range = |n: i64| n.clamp(1, i64::from(MAX_PAGE_SIZE)) as i32;
        Ok(value.as_i64().map(|n| Self(in_range(n))))
    }
    fn absent() -> Option<Self> {
        Some(Self(DEFAULT_PAGE_SIZE))
    }
    fn default_json() -> Option<Value> {
        Some(json!(DEFAULT_PAGE_SIZE))
    }
}

tool_args! {
    /// The arguments of every paged list.
    pub struct Paging {
        first: PageSize,
        after: Option<String> = "`endCursor` from the previous page.",
    }
}

impl From<Paging> for crate::page::PageRequest {
    fn from(p: Paging) -> Self {
        Self {
            first: Some(p.first.0),
            after: p.after,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum Colour {
        #[default]
        Red,
        DarkBlue,
    }
    choices! { Colour { Red => "RED", DarkBlue => "DARK_BLUE" } }

    tool_args! {
        struct Shared {
            note: Option<String> = "A note.",
            on_date: String,
        }

        struct Part, reading: Strict {
            amount_cents: i64,
            colour: Option<Colour>,
        }

        /// The shapes the tools use between them, the household ones included.
        struct Everything, missing: ["id", "onDate/tags"] {
            on: bool,
            shared: Flat<Shared>,
            id: String,
            tags: NonEmpty<String>,
            parts: Vec<Part> = "The parts." => { "maxItems": 20 },
            only: Option<Part>,
            colour: OrDefault<Colour>,
            colours: Vec<Colour>,
            terms: Patch<i32>,
            name: Patch<String>,
            number: Option<WholeNumber> => { "minimum": 1 },
            quantity: Option<Decimal>,
        }
    }

    fn read(value: Value) -> Result<Everything, String> {
        read_object("", &value)
    }

    fn with(key: &str, value: Value) -> Result<Everything, String> {
        let mut args = json!({ "id": "a", "onDate": "d", "tags": ["t"] });
        args[key] = value;
        read(args)
    }

    tool_args! {
        struct Nothing {}
    }

    #[test]
    fn a_tool_can_take_no_arguments() {
        let schema = object_schema::<Nothing>();
        assert_eq!(schema, json!({ "type": "object", "properties": {} }));
        for given in [json!({}), json!({ "a": 1 }), json!(null)] {
            assert!(read_object::<Nothing>("", &given).is_ok());
        }
    }

    #[test]
    fn the_schema_comes_from_the_declaration() {
        let part = json!({
            "type": "object",
            "properties": {
                "amountCents": { "type": "integer" },
                "colour": { "type": "string", "enum": ["RED", "DARK_BLUE"] },
            },
            "required": ["amountCents"],
        });
        assert_eq!(
            object_schema::<Everything>(),
            json!({
                "type": "object",
                "properties": {
                    "on": { "type": "boolean", "default": false },
                    "note": { "type": "string", "description": "A note." },
                    "onDate": { "type": "string" },
                    "id": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                    "parts": {
                        "type": "array", "items": part, "description": "The parts.", "maxItems": 20,
                    },
                    "only": part,
                    "colour": { "type": "string", "enum": ["RED", "DARK_BLUE"], "default": "RED" },
                    "colours": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["RED", "DARK_BLUE"] },
                    },
                    "terms": { "type": ["integer", "null"] },
                    "name": { "type": "string" },
                    "number": { "type": "integer", "minimum": 1 },
                    "quantity": { "type": "string" },
                },
                "required": ["onDate", "id", "tags"],
            })
        );
    }

    #[test]
    fn every_field_is_read() {
        let args = read(json!({
            "on": true, "note": "n", "onDate": "d", "id": "a", "tags": ["t"],
            "parts": [{ "amountCents": 5, "colour": "DARK_BLUE" }], "only": { "amountCents": 6 },
            "colours": ["RED", "DARK_BLUE"], "number": 3,
        }))
        .unwrap();
        assert!(args.on);
        assert_eq!(args.id, "a");
        let Flat(shared) = args.shared;
        assert_eq!(
            (shared.note.as_deref(), shared.on_date.as_str()),
            (Some("n"), "d")
        );
        let part = &args.parts[0];
        assert_eq!(
            (part.amount_cents, part.colour),
            (5, Some(Colour::DarkBlue))
        );
        assert_eq!(args.only.unwrap().amount_cents, 6);
        assert_eq!(args.colours, [Colour::Red, Colour::DarkBlue]);
        assert_eq!(args.number.unwrap().0, 3);
    }

    #[test]
    fn a_missing_argument_is_named_with_its_group() {
        let refusal = |v| read(v).unwrap_err();
        for nothing in [json!({}), json!(null), json!([]), json!("x")] {
            assert_eq!(refusal(nothing), "Missing or invalid \"id\" argument");
        }
        assert_eq!(
            refusal(json!({ "id": "a", "onDate": "d", "tags": [] })),
            "Missing or invalid \"onDate/tags\" argument"
        );
        // Without groups, all of them.
        assert_eq!(
            read_object::<Shared>("things[2]", &json!({ "onDate": 5 })).unwrap_err(),
            "Missing or invalid \"things[2].onDate\" argument"
        );
    }

    #[test]
    fn the_wrong_type_counts_as_left_out() {
        let args = with("on", json!("yes")).unwrap();
        assert!(!args.on);
        assert_eq!(args.colour.0, Colour::Red);
        assert_eq!(with("tags", json!([1, "a", null])).unwrap().tags.0, ["a"]);
        assert!(with("parts", json!("all")).unwrap().parts.is_empty());
        assert!(with("bogus", json!(1)).is_ok());
    }

    #[test]
    fn a_patch_tells_keep_from_clear() {
        let terms = |v| with("terms", v).unwrap().terms.over(Some(7));
        assert_eq!(terms(json!(null)), None);
        assert_eq!(terms(json!(30)), Some(30));
        assert_eq!(terms(json!("30")), Some(7));
        let name = |v| with("name", v).unwrap().name.over(Some("old".into()));
        assert_eq!(name(json!("")), None);
        assert_eq!(name(json!(null)).as_deref(), Some("old"));
        assert_eq!(name(json!("new")).as_deref(), Some("new"));
    }

    #[test]
    fn bad_values_are_refused_by_name() {
        assert_eq!(
            with("colour", json!("GREEN")).unwrap_err(),
            "\"GREEN\" is not a valid \"colour\" (use one of RED, DARK_BLUE)"
        );
        assert_eq!(
            with("terms", json!(3_000_000_000_i64)).unwrap_err(),
            "\"terms\" is out of range"
        );
        for bad in [json!("5"), json!(1.5), json!(3_000_000_000_i64)] {
            assert_eq!(
                with("number", bad).unwrap_err(),
                "number must be a whole number"
            );
        }
        assert!(with("number", json!(null)).unwrap().number.is_none());
        let quantity = |v| with("quantity", v).unwrap().quantity.map(|q| q.0);
        assert_eq!(quantity(json!(1.5)).as_deref(), Some("1.5"));
        assert_eq!(quantity(json!("1.50")).as_deref(), Some("1.50"));
    }

    #[test]
    fn a_strict_struct_refuses_what_it_does_not_know() {
        let part = |v| with("parts", json!([{ "amountCents": 1 }, v])).map(|a| a.parts.len());
        assert_eq!(part(json!({ "amountCents": 2, "colour": "RED" })), Ok(2));
        assert_eq!(
            part(json!({ "amountCents": 2, "color": "RED" })),
            Err("\"parts[1].color\" is not an argument here".to_string())
        );
        assert_eq!(
            part(json!({ "amountCents": 2, "colour": null })),
            Err("\"parts[1].colour\" is the wrong type".to_string())
        );
        assert_eq!(
            part(json!(null)),
            Err("Missing or invalid \"parts[1].amountCents\" argument".to_string())
        );
    }

    tool_args! {
        struct Details, reading: Typed {
            text: Option<String>,
            total: Option<i64>,
        }

        struct Line, reading: Exact {
            name: String,
            tags: Option<OrOne<String>>,
            only: Option<Details>,
        }

        struct Careful {
            id: Option<String>,
            details: Flat<Details>,
            lines: Every<Line>,
            nested: Option<Details>,
        }
    }

    #[test]
    fn a_struct_says_how_carefully_it_is_read() {
        let read = |v| read_object::<Careful>("", &v);
        let line = |v| read(json!({ "lines": [v] })).map(|a| a.lines.0[0].clone());

        // A flat struct's fields are read its way, the others the outer one's.
        let args = read(json!({ "id": 5, "text": null, "lines": [], "more": 1 })).unwrap();
        assert!(args.id.is_none() && args.details.0.text.is_none());
        assert_eq!(args.details.0.total, None);
        assert_eq!(
            read(json!({ "lines": [], "total": "5" })).unwrap_err(),
            "\"total\" is the wrong type"
        );
        // Without a required field, a struct can still tell it wasn't given one.
        let nested = |v| read(json!({ "lines": [], "nested": v })).unwrap().nested;
        assert!(nested(json!("x")).is_none());
        assert!(nested(json!({ "more": 1 })).is_some());

        let bare = line(json!({ "name": "a", "tags": null })).unwrap();
        assert_eq!(bare.name, "a");
        assert!(bare.tags.is_none() && bare.only.is_none());
        for (bad, refusal) in [
            (
                json!({ "name": 5 }),
                "Missing or invalid \"lines[0].name\" argument",
            ),
            (json!(7), "Missing or invalid \"lines[0].name\" argument"),
            (
                json!({ "name": "a", "tags": 5 }),
                "\"lines[0].tags\" is the wrong type",
            ),
            (
                json!({ "name": "a", "only": 5 }),
                "\"lines[0].only\" is the wrong type",
            ),
            (
                json!({ "name": "a", "bogus": 5 }),
                "\"lines[0].bogus\" is not an argument here",
            ),
        ] {
            assert_eq!(line(bad).unwrap_err(), refusal);
        }
    }

    #[test]
    fn a_careful_list_drops_nothing() {
        assert_eq!(
            Every::<Id>::parse("a", &json!(["x"])).unwrap().unwrap().0,
            [Id("x".into())]
        );
        assert!(Every::<Id>::parse("a", &json!("x")).unwrap().is_none());
        assert!(Every::<Id>::absent().is_none());
        let ids = |v| OrOne::<Id>::parse("a", &v).map(|l| l.map(|l| l.0));
        assert_eq!(ids(json!("x")), Ok(Some(vec![Id("x".into())])));
        assert_eq!(
            ids(json!([7, "x"])),
            Ok(Some(vec![Id("7".into()), Id("x".into())]))
        );
        assert_eq!(ids(json!([])), Ok(Some(vec![])));
        assert_eq!(ids(json!(null)), Ok(None));
        assert_eq!(
            ids(json!(["x", null])),
            Err("\"a[1]\" is the wrong type".to_string())
        );
        assert_eq!(
            ids(json!([1.5])),
            Err("\"a[0]\" is the wrong type".to_string())
        );
    }

    #[test]
    fn a_page_size_is_brought_into_range() {
        let first = |v| {
            read_object::<Paging>("", &json!({ "first": v }))
                .unwrap()
                .first
                .0
        };
        assert_eq!(first(json!(0)), 1);
        assert_eq!(first(json!(5)), 5);
        assert_eq!(first(json!(9_000_000_000_i64)), 50);
        assert_eq!(first(json!("5")), 20);
    }
}
