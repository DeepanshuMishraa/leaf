//! Community extension manifests and the settings leaf passes to an extension.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use toml::Value;

pub const API: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub api: u32,
    pub description: String,
    pub author: String,
    pub executable: String,
    #[serde(default)]
    pub settings: BTreeMap<String, Setting>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<Prompt>,
}

/// A question Rex's command palette asks before it runs the command, since
/// the palette has no other way to pass arguments. A nonempty answer becomes
/// the two arguments `--<name> <answer>`, in the order of the prompts.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    pub name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub placeholder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
}

pub const MAX_PROMPTS: usize = 8;
const MAX_CHOICES: usize = 50;
const MAX_PROMPT_TEXT: usize = 200;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    #[serde(rename = "type")]
    kind: String,
    default: Value,
    #[serde(default)]
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    choices: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<Value>,
}

fn valid_key(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

fn device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || matches!(
            stem.as_bytes(),
            [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
        )
}

pub fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !device_name(id)
}

pub fn valid_executable(name: &str) -> bool {
    name.len() <= 128
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "listing.toml" | "extension.toml"
        )
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !name.ends_with('.')
        && !device_name(name)
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let manifest: Self = toml::from_str(text).map_err(|error| {
            format!(
                "invalid extension manifest: {}",
                error.message().escape_debug()
            )
        })?;
        manifest.check()?;
        Ok(manifest)
    }

    pub fn check(&self) -> Result<(), String> {
        if !valid_id(&self.id) {
            return Err("extension id must start with a lowercase letter and use at most 64 lowercase ASCII letters, digits or hyphens. Device names are reserved.".into());
        }
        if self.version.split('.').any(|p| p.parse::<u32>().is_err())
            || !crate::upgrade::Version::parse(&self.version)
                .is_some_and(|v| v.to_string() == self.version)
        {
            return Err("extension version must be X.Y.Z, such as 1.0.0".into());
        }
        if self.api != API {
            return Err(format!(
                "extension needs API {}. This leaf supports API {API}.",
                self.api
            ));
        }
        if !valid_executable(&self.executable) {
            return Err("extension executable must be a single portable filename, such as clock or clock.py".into());
        }
        for (field, text) in [("description", &self.description), ("author", &self.author)] {
            if text.trim().is_empty() || text.contains(char::is_control) {
                return Err(format!(
                    "extension {field} must be one nonempty line without control characters"
                ));
            }
        }
        for (name, setting) in &self.settings {
            if !valid_key(name) {
                return Err(
                    "setting names start with a lowercase letter and use at most 64 lowercase ASCII letters, digits, underscores or hyphens".into(),
                );
            }
            setting
                .check()
                .map_err(|why| format!("settings.{name}: {why}"))?;
        }
        if self.prompts.len() > MAX_PROMPTS {
            return Err(format!(
                "an extension can have at most {MAX_PROMPTS} prompts"
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for (index, prompt) in self.prompts.iter().enumerate() {
            prompt
                .check()
                .map_err(|why| format!("prompts[{index}]: {why}"))?;
            if !names.insert(&prompt.name) {
                return Err(format!(
                    "prompts[{index}]: another prompt already uses the name {}",
                    prompt.name
                ));
            }
        }
        Ok(())
    }

    pub fn resolve(&self, settings: Option<&Value>) -> Result<Json, String> {
        self.check()?;
        let path = format!("extensions.{}", self.id);
        let mut resolved = serde_json::Map::new();
        if let Some(settings) = settings {
            let table = settings
                .as_table()
                .ok_or_else(|| format!("{path} must be a table"))?;
            for (name, value) in table {
                let setting = self
                    .settings
                    .get(name)
                    .ok_or_else(|| format!("unknown setting {path}.{}", name.escape_debug()))?;
                setting
                    .validate(value)
                    .map_err(|why| format!("{path}.{name} {why}"))?;
                resolved.insert(name.clone(), json!(value));
            }
        }
        for (name, setting) in &self.settings {
            resolved
                .entry(name.clone())
                .or_insert_with(|| json!(setting.default));
        }
        Ok(Json::Object(resolved))
    }

    pub fn examples(&self) -> String {
        if self.check().is_err() {
            return String::new();
        }
        let mut out = format!("[extensions.{}]\n", self.id);
        for (name, setting) in &self.settings {
            let default = json!(setting.default);
            out.push_str(&format!("{name} = {default} # {}", setting.kind));
            if let Some(choices) = &setting.choices {
                out.push_str(&format!(" {}", json!(choices)));
            }
            if !setting.description.is_empty() {
                out.push_str(&format!(": {}", setting.description));
            }
            out.push('\n');
        }
        out
    }
}

impl Prompt {
    fn check(&self) -> Result<(), String> {
        if !valid_key(&self.name) {
            return Err("name starts with a lowercase letter and uses at most 64 lowercase ASCII letters, digits, underscores or hyphens".into());
        }
        let line = |text: &str| !text.contains(char::is_control) && text.len() <= MAX_PROMPT_TEXT;
        if self.title.trim().is_empty() || !line(&self.title) {
            return Err(format!(
                "title must be one nonempty line of at most {MAX_PROMPT_TEXT} bytes"
            ));
        }
        if !line(&self.placeholder) {
            return Err(format!(
                "placeholder must be one line of at most {MAX_PROMPT_TEXT} bytes"
            ));
        }
        if let Some(choices) = &self.choices {
            if choices.is_empty() || choices.len() > MAX_CHOICES {
                return Err(format!("choices must list 1 to {MAX_CHOICES} answers"));
            }
            if choices.iter().any(|c| c.trim().is_empty() || !line(c)) {
                return Err(format!(
                    "each choice must be one nonempty line of at most {MAX_PROMPT_TEXT} bytes"
                ));
            }
            if choices
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != choices.len()
            {
                return Err("choices must be distinct".into());
            }
        }
        Ok(())
    }
}

impl Setting {
    fn check(&self) -> Result<(), String> {
        if self.description.contains(char::is_control)
            || self
                .default
                .as_str()
                .is_some_and(|s| s.contains(char::is_control))
            || self
                .choices
                .iter()
                .flatten()
                .any(|s| s.contains(char::is_control))
        {
            return Err("setting text must not contain control characters".into());
        }
        if self.choices.is_some() && self.kind != "string" {
            return Err("only a string can have choices".into());
        }
        if let Some(choices) = &self.choices
            && choices
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != choices.len()
        {
            return Err("choices must be distinct".into());
        }
        for (name, bound) in [("min", &self.min), ("max", &self.max)] {
            if let Some(bound) = bound {
                self.check_number(bound)
                    .map_err(|why| format!("{name} {why}"))?;
            }
        }
        if let (Some(min), Some(max)) = (&self.min, &self.max)
            && less_than(max, min)
        {
            return Err("min must not exceed max".into());
        }
        self.validate(&self.default)
            .map_err(|why| format!("default {why}"))
    }

    fn validate(&self, value: &Value) -> Result<(), String> {
        match self.kind.as_str() {
            "string" => {
                let text = value.as_str().ok_or("must be a string")?;
                if let Some(choices) = &self.choices
                    && !choices.iter().any(|choice| choice == text)
                {
                    return Err(format!("must be one of {}", json!(choices)));
                }
            }
            "boolean" => {
                if !value.is_bool() {
                    return Err("must be a boolean".into());
                }
            }
            "integer" | "number" => {
                self.check_number(value)?;
                if let Some(min) = &self.min
                    && less_than(value, min)
                {
                    return Err(format!("must be at least {}", json!(min)));
                }
                if let Some(max) = &self.max
                    && less_than(max, value)
                {
                    return Err(format!("must be at most {}", json!(max)));
                }
            }
            _ => return Err("type must be string, boolean, integer or number".into()),
        }
        Ok(())
    }

    fn check_number(&self, value: &Value) -> Result<(), &'static str> {
        match self.kind.as_str() {
            "integer" | "number" if value.is_integer() => Ok(()),
            "integer" => Err("must be an integer"),
            "number" if value.as_float().is_some_and(f64::is_finite) => Ok(()),
            "number" => Err("must be a finite number"),
            _ => Err("is only valid for an integer or number"),
        }
    }
}

fn less_than(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Integer(a), Value::Integer(b)) => a < b,
        (Value::Float(a), Value::Float(b)) => a < b,
        (Value::Integer(a), Value::Float(b)) => i128::from(*a) < b.ceil() as i128,
        (Value::Float(a), Value::Integer(b)) => (a.floor() as i128) < i128::from(*b),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: &str = r#"
id = "clock"
version = "1.2.3"
api = 1
description = "Show the time"
author = "Time team"
executable = "clock.py"
"#;

    const SETTINGS: &str = r#"
[settings.format]
type = "string"
default = "24h"
choices = ["12h", "24h"]
description = "Hour format"

[settings.show_seconds]
type = "boolean"
default = false

[settings.offset]
type = "integer"
default = 0
min = -12
max = 14

[settings.scale]
type = "number"
default = 1.5
min = 0.5
max = 2
"#;

    #[test]
    fn ids_and_executables_are_portable_single_names() {
        assert!(valid_id("day-2"));
        assert!(valid_id(&"a".repeat(64)));
        assert!(!valid_id(&"a".repeat(65)));
        for id in [
            "", "2day", "-a", "A", "ñ", "a.b", "a_b", "a/b", "con", "com1", "lpt9", "nul", "aux",
            "prn",
        ] {
            assert!(!valid_id(id), "{id}");
        }
        let mut manifest = Manifest::parse(CLOCK).unwrap();
        for name in ["clock", "clock.py", "Clock-2_x86.exe"] {
            manifest.executable = name.into();
            manifest.check().unwrap();
        }
        for name in [
            "",
            ".",
            "..",
            "/bin/sh",
            r"..\bin",
            "a/b",
            "sh -c",
            "-x",
            "C:clock",
            "clock.",
            "extension.toml",
            "Extension.TOML",
            "listing.toml",
            "Listing.TOML",
            "NUL.exe",
            "coM9.x.py",
            "LPT1",
        ] {
            manifest.executable = name.into();
            assert!(manifest.check().is_err(), "{name}");
        }
    }

    #[test]
    fn manifests_require_known_fields_a_release_version_and_a_supported_api() {
        for version in ["1.2", "v1.2.3", "1.2.03", " 1.2.3", "1.2.3-rc"] {
            assert!(Manifest::parse(&CLOCK.replace("1.2.3", version)).is_err());
        }
        for text in [
            CLOCK.replace("api = 1", "api = 2"),
            CLOCK.replace("author", "publisher"),
            CLOCK.replace("Show the time", " "),
            format!("{CLOCK}command = 'clock'"),
            format!("{CLOCK}[settings.test]\ntype = 'integer'"),
            format!("{CLOCK}{SETTINGS}extra = 1"),
            format!("{CLOCK}[settings.'a.b']\ntype = 'integer'\ndefault = 1"),
        ] {
            assert!(Manifest::parse(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn manifest_text_and_diagnostics_cannot_send_terminal_controls() {
        for text in [
            CLOCK.replace("Time team", r"\u001b[2J"),
            CLOCK.replace("Show the time", r"first\nsecond"),
            format!("{CLOCK}{SETTINGS}").replace("Hour format", r"\u009b"),
            format!("{CLOCK}{SETTINGS}").replace("24h", r"\t"),
            format!("{CLOCK}{SETTINGS}").replace("12h", r"\r"),
            format!("{CLOCK}\"\\u001b[2J\" = 1"),
        ] {
            let error = Manifest::parse(&text).unwrap_err();
            assert!(!error.contains(char::is_control), "{error:?}");
        }
        let mut unchecked = Manifest::parse(CLOCK).unwrap();
        unchecked.id = "\x1b[2J".into();
        assert!(unchecked.examples().is_empty());
    }

    #[test]
    fn prompts_keep_their_order_and_need_a_name_a_title_and_distinct_choices() {
        const PROMPTS: &str = r#"
[[prompts]]
name = "url"
title = "Video URL"
placeholder = "https://"

[[prompts]]
name = "format"
title = "Format"
choices = ["mp4", "mp3"]
"#;
        let manifest = Manifest::parse(&format!("{CLOCK}{PROMPTS}")).unwrap();
        let names: Vec<_> = manifest.prompts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["url", "format"]);
        assert_eq!(
            serde_json::to_value(&manifest.prompts[1]).unwrap(),
            json!({"name": "format", "title": "Format", "choices": ["mp4", "mp3"]})
        );
        assert!(
            !serde_json::to_string(&Manifest::parse(CLOCK).unwrap())
                .unwrap()
                .contains("prompts")
        );
        let many: String = (0..=MAX_PROMPTS)
            .map(|n| format!("[[prompts]]\nname = 'p{n}'\ntitle = 'P'\n"))
            .collect();
        for text in [
            format!("{CLOCK}{PROMPTS}").replace("\"format\"", "\"url\""),
            format!("{CLOCK}{PROMPTS}").replace("\"mp3\"", "\"mp4\""),
            format!("{CLOCK}{PROMPTS}").replace("[\"mp4\", \"mp3\"]", "[]"),
            format!("{CLOCK}{PROMPTS}").replace("Format", " "),
            format!("{CLOCK}{PROMPTS}").replace("\"url\"", "\"Url\""),
            format!("{CLOCK}{PROMPTS}").replace("https://", r"\u001b[2J"),
            format!("{CLOCK}{PROMPTS}command = 'x'"),
            format!("{CLOCK}{many}"),
        ] {
            let error = Manifest::parse(&text).unwrap_err();
            assert!(!error.contains(char::is_control), "{error:?}");
        }
        Manifest::parse(&format!("{CLOCK}{}", &many[..many.rfind("[[").unwrap()])).unwrap();
    }

    #[test]
    fn defaults_and_constraints_must_match_the_declared_type() {
        for fields in [
            "type = 'url', default = 'x'",
            "type = 'boolean', default = 1",
            "type = 'integer', default = 1.5",
            "type = 'integer', default = 4, min = 5",
            "type = 'integer', default = 9007199254740993, max = 9007199254740992",
            "type = 'integer', default = 4, min = 3.5",
            "type = 'number', default = nan",
            "type = 'number', default = 1, max = inf",
            "type = 'number', default = 1.5, min = 2, max = 1",
            "type = 'number', default = -1, max = -1.25",
            "type = 'number', default = -0.5, min = 0",
            "type = 'number', default = 9007199254740993, max = 9007199254740992.0",
            "type = 'string', default = 'x', choices = ['y']",
            "type = 'string', default = 'x', min = 0",
            "type = 'boolean', default = true, choices = ['true']",
        ] {
            let text = format!("{CLOCK}[settings]\nx = {{ {fields} }}");
            let error = Manifest::parse(&text).unwrap_err();
            assert!(error.contains("settings.x"), "{fields}: {error}");
        }
    }

    #[test]
    fn stored_number_defaults_keep_their_exact_bits() {
        for number in [1.8518721562561062_f64, 1.5] {
            let manifest = Manifest::parse(&format!(
                "{CLOCK}[settings.scale]\ntype = 'number'\ndefault = {number}\n"
            ))
            .unwrap();
            let bytes = serde_json::to_vec(&manifest).unwrap();
            let stored: Manifest = serde_json::from_slice(&bytes).unwrap();
            let scale = stored.resolve(None).unwrap()["scale"].as_f64().unwrap();
            assert_eq!(scale.to_bits(), number.to_bits());
        }
    }

    #[test]
    fn only_the_configured_settings_override_typed_defaults() {
        let manifest = Manifest::parse(&format!("{CLOCK}{SETTINGS}")).unwrap();
        let stored: Manifest = serde_json::from_value(json!(manifest)).unwrap();
        assert_eq!(stored, manifest);
        assert_eq!(
            stored.resolve(None).unwrap(),
            json!({
                "format": "24h", "show_seconds": false, "offset": 0, "scale": 1.5
            })
        );
        let config = toml::from_str("format = '12h'\noffset = -12\nscale = 2").unwrap();
        assert_eq!(
            stored.resolve(Some(&config)).unwrap(),
            json!({
                "format": "12h", "show_seconds": false, "offset": -12, "scale": 2
            })
        );
    }

    #[test]
    fn invalid_settings_name_the_full_key_but_not_the_value() {
        let manifest = Manifest::parse(&format!("{CLOCK}{SETTINGS}")).unwrap();
        for (key, value) in [
            ("unknown", "'private'"),
            ("show_seconds", "'private'"),
            ("offset", "1.0"),
            ("offset", "15"),
            ("scale", "0.4"),
            ("scale", "nan"),
            ("scale", "inf"),
            ("format", "'private'"),
            ("format", "{ key = 'private' }"),
        ] {
            let config = toml::from_str(&format!("{key} = {value}")).unwrap();
            let error = manifest.resolve(Some(&config)).unwrap_err();
            assert!(
                error.contains(&format!("extensions.clock.{key}")),
                "{error}"
            );
            assert!(!error.contains("private"), "{error}");
        }
        let error = manifest.resolve(Some(&Value::from("private"))).unwrap_err();
        assert!(error.contains("extensions.clock") && !error.contains("private"));
        let config = toml::from_str("\"\\u001B[2J\" = 'private'").unwrap();
        let error = manifest.resolve(Some(&config)).unwrap_err();
        assert!(!error.contains(char::is_control) && !error.contains("private"));
    }

    #[test]
    fn examples_parse_as_toml_and_resolve_to_the_defaults_even_without_settings() {
        let empty = Manifest::parse(CLOCK).unwrap();
        assert_eq!(empty.resolve(None).unwrap(), json!({}));
        let extra = r#"
[settings.label]
type = "string"
default = 'C:\Clock "東京" #1'
"#;
        for manifest in [
            empty,
            Manifest::parse(&format!("{CLOCK}{SETTINGS}{extra}")).unwrap(),
        ] {
            let config: Value = toml::from_str(&manifest.examples()).unwrap();
            assert_eq!(
                manifest
                    .resolve(Some(&config["extensions"]["clock"]))
                    .unwrap(),
                manifest.resolve(None).unwrap()
            );
        }
    }
}
