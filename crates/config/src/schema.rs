//! Describes the settings to editors.

use crate::ConfigFile;
use schemars::generate::SchemaSettings;
use serde_json::{Number, Value};

/// A JSON Schema of `config.toml`, for editors that check and complete it.
pub fn schema() -> String {
    format!("{:#}\n", schema_value())
}

pub(crate) fn schema_value() -> Value {
    // The newest version that the common TOML tools read.
    let generator = SchemaSettings::draft07().into_generator();
    let mut schema = generator.into_root_schema_for::<ConfigFile>().to_value();
    tidy(&mut schema);
    schema
}

/// Turns 0.800000011920929 back into 0.8, which it would not allow as a minimum. Removes defaults
/// of null, which TOML does not have.
fn tidy(value: &mut Value) {
    match value {
        Value::Number(number) if number.is_f64() => {
            let short = number.as_f64().map(|number| (number as f32).to_string());
            let short = short.and_then(|text| text.parse().ok());
            if let Some(short) = short.and_then(Number::from_f64) {
                *number = short;
            }
        }
        Value::Array(values) => values.iter_mut().for_each(tidy),
        Value::Object(table) => {
            table.retain(|key, value| key != "default" || !value.is_null());
            table.values_mut().for_each(tidy);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_schema_knows_what_the_settings_allow() {
        let schema: Value = serde_json::from_str(&schema()).unwrap();
        let property = |of: &str, name: &str| {
            let of = match of {
                "" => &schema,
                of => &schema["definitions"][of],
            };
            assert_eq!(of["additionalProperties"], json!(false), "{of}");
            let property = &of["properties"][name];
            assert!(property.is_object(), "{name} is missing");
            property.clone()
        };

        let height = property("Font", "line_height");
        assert_eq!(height["minimum"], json!(0.8));
        assert_eq!(height["maximum"], json!(3.0));
        assert_eq!(height["default"], json!(1.2));
        let scrollback = property("TerminalTable", "scrollback");
        assert_eq!(scrollback["maximum"], json!(1_000_000));
        let padding = property("Window", "padding");
        assert_eq!(padding["items"]["maximum"], json!(200.0));
        let position = property("Window", "position");
        assert_eq!(position["items"]["minimum"], json!(0.0));
        assert!(position.get("default").is_none());

        // As they are written, not as they are kept.
        let color = property("Pane", "divider_color");
        assert_eq!(color["type"], json!("string"));
        assert_eq!(color["pattern"], json!("^#[0-9a-fA-F]{6}$"));
        property("KeyBindingTable", "send_text");
        property("", "keybindings");
        let inline = schema["definitions"]["ProfileChoice"].to_string();
        assert!(inline.contains("#/definitions/Profile\""), "{inline}");
    }
}
