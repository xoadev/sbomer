//! One value of a YAML, JSON or TOML document, by its path, with the bytes it takes in the text.

use serde::Deserialize;
use serde::de::{DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub enum Format {
    Yaml,
    Json,
    Toml,
}

impl Format {
    pub fn of(file: &str) -> Option<Self> {
        match Path::new(file).extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "yaml" | "yml" => Some(Format::Yaml),
            "json" => Some(Format::Json),
            "toml" => Some(Format::Toml),
            _ => None,
        }
    }
}

/// The bytes of the value at `path`, as written: its quotes included, if it has them.
pub fn locate(format: Format, text: &str, path: &[String]) -> Result<Range<usize>, String> {
    match format {
        Format::Json => {
            let mut document = serde_json::Deserializer::from_str(text);
            let value: &RawValue = At::new(path).deserialize(&mut document).map_err(|error| error.to_string())?;
            let start = value.get().as_ptr() as usize - text.as_ptr() as usize;
            Ok(start..start + value.get().len())
        }
        Format::Toml => {
            let document = toml::Deserializer::parse(text).map_err(|error| error.message().to_owned())?;
            let value: toml::Spanned<toml::Value> =
                At::new(path).deserialize(document).map_err(|error| error.message().to_owned())?;
            Ok(value.span())
        }
        Format::Yaml => {
            let value: serde_saphyr::Spanned<String> =
                serde_saphyr::with_deserializer_from_str(text, |document| At::new(path).deserialize(document))
                    .map_err(|error| error.without_snippet().to_string())?;
            let span = value.defined.span();
            let bytes = span.byte_offset().zip(span.byte_len()).ok_or("the value has no position")?;
            let start = usize::try_from(bytes.0).map_err(|error| error.to_string())?;
            let length = usize::try_from(bytes.1).map_err(|error| error.to_string())?;
            Ok(start..start + length)
        }
    }
}

/// Deserializes only what `path` leads to, so that `Value` can borrow from the text or know its place in it.
struct At<'path, Value> {
    path: &'path [String],
    value: PhantomData<Value>,
}

impl<'path, Value> At<'path, Value> {
    fn new(path: &'path [String]) -> Self {
        At { path, value: PhantomData }
    }
}

impl<'de, Value: Deserialize<'de>> DeserializeSeed<'de> for At<'_, Value> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        match self.path {
            [] => Value::deserialize(deserializer),
            [key, rest @ ..] => deserializer.deserialize_any(Step { key, rest, value: PhantomData }),
        }
    }
}

struct Step<'path, Value> {
    key: &'path str,
    rest: &'path [String],
    value: PhantomData<Value>,
}

impl<'de, Value: Deserialize<'de>> Visitor<'de> for Step<'_, Value> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "something with `{}` inside", self.key)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == self.key && found.is_none() {
                found = Some(map.next_value_seed(At::new(self.rest))?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        found.ok_or_else(|| A::Error::custom(format_args!("there is no `{}`", self.key)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let missing = || A::Error::custom(format_args!("there is no `{}` in the list", self.key));
        let index: usize = self.key.parse().map_err(|_| missing())?;
        for _ in 0..index {
            seq.next_element::<IgnoredAny>()?.ok_or_else(missing)?;
        }
        let found = seq.next_element_seed(At::new(self.rest))?.ok_or_else(missing)?;
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(found)
    }
}
