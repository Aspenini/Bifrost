//! The line-based text form of [`CpuConfig`].

use crate::{CpuConfig, Endianness, OptionValue, valid_name};
use alloc::{
    format,
    string::{String, ToString},
};
use core::fmt;

/// A line of configuration text that cannot be parsed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextError {
    /// The 1-based line number, or 0 when the text ends without an `architecture` line.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for TextError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

impl core::error::Error for TextError {}

pub(crate) fn write(config: &CpuConfig) -> String {
    let mut out = format!("architecture = {}\n", config.architecture);
    if let Some(revision) = &config.revision {
        out.push_str(&format!("revision = {revision}\n"));
    }
    for extension in &config.enable {
        out.push_str(&format!("extension = +{extension}\n"));
    }
    for extension in &config.disable {
        out.push_str(&format!("extension = -{extension}\n"));
    }
    for (name, value) in &config.options {
        out.push_str(&format!("option {name} = {value}\n"));
    }
    if let Some(order) = config.endianness {
        out.push_str(&format!("endianness = {}\n", order.name()));
    }
    if let Some(bits) = config.address_bits {
        out.push_str(&format!("address-bits = {bits}\n"));
    }
    out
}

fn parse_value(text: &str) -> OptionValue {
    match text {
        "true" => OptionValue::Bool(true),
        "false" => OptionValue::Bool(false),
        _ => text.parse().map_or_else(
            |_| OptionValue::Choice(text.to_string()),
            OptionValue::Integer,
        ),
    }
}

pub(crate) fn parse(source: &str) -> Result<CpuConfig, TextError> {
    let mut config: Option<CpuConfig> = None;
    for (index, raw) in source.lines().enumerate() {
        let line = index + 1;
        let error = |message: String| TextError { line, message };
        let content = raw.split('#').next().unwrap_or_default().trim();
        if content.is_empty() {
            continue;
        }
        let (key, value) = content
            .split_once('=')
            .map(|(key, value)| (key.trim(), value.trim()))
            .ok_or_else(|| error("expected `key = value`".to_string()))?;
        if value.is_empty() {
            return Err(error(format!("`{key}` has no value")));
        }
        let Some(current) = config.as_mut() else {
            if key != "architecture" {
                return Err(error(
                    "the first setting must be `architecture`".to_string(),
                ));
            }
            if !valid_name(value) {
                return Err(error(format!("invalid architecture name `{value}`")));
            }
            config = Some(CpuConfig::new(value));
            continue;
        };
        let check_name = |name: &str| {
            if valid_name(name) {
                Ok(())
            } else {
                Err(error(format!("invalid name `{name}`")))
            }
        };
        if let Some(name) = key.strip_prefix("option ") {
            let name = name.trim();
            check_name(name)?;
            if current.options.contains_key(name) {
                return Err(error(format!("option `{name}` is set twice")));
            }
            current.options.insert(name.to_string(), parse_value(value));
            continue;
        }
        match key {
            "architecture" => return Err(error("`architecture` appears twice".to_string())),
            "revision" => {
                check_name(value)?;
                if current.revision.replace(value.to_string()).is_some() {
                    return Err(error("`revision` appears twice".to_string()));
                }
            }
            "extension" => {
                let (set, name) = if let Some(name) = value.strip_prefix('+') {
                    (&mut current.enable, name)
                } else if let Some(name) = value.strip_prefix('-') {
                    (&mut current.disable, name)
                } else {
                    return Err(error("extensions start with `+` or `-`".to_string()));
                };
                check_name(name)?;
                if !set.insert(name.to_string()) {
                    return Err(error(format!("extension `{name}` is listed twice")));
                }
            }
            "endianness" => {
                let order = Endianness::from_name(value)
                    .ok_or_else(|| error(format!("unknown byte order `{value}`")))?;
                if current.endianness.replace(order).is_some() {
                    return Err(error("`endianness` appears twice".to_string()));
                }
            }
            "address-bits" => {
                let bits = value
                    .parse()
                    .map_err(|_| error(format!("invalid address width `{value}`")))?;
                if current.address_bits.replace(bits).is_some() {
                    return Err(error("`address-bits` appears twice".to_string()));
                }
            }
            _ => return Err(error(format!("unknown setting `{key}`"))),
        }
    }
    config.ok_or(TextError {
        line: 0,
        message: "missing `architecture`".to_string(),
    })
}
