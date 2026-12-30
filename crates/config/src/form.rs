//! The settings one by one, for a form that edits `config.toml`.

use crate::{
    Config, ConfigFile, DEFAULT_PROFILE, FILE, ProfileChoice, edit, parse, profile, read, resolve,
    save_checked, schema::schema_value, with_value, without_value,
};
use serde_json::Value as Json;
use std::{path::Path, sync::LazyLock};
use toml::{Table, Value};
use toml_edit::{Array, Item, Key, TableLike};

/// A value in `config.toml`. Tables with entries of their own, such as hosts, are not among them.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    /// Where it is in the file. Part of the profile in use for all that has to do with looks.
    path: Vec<String>,
    /// The table that has it, such as `terminal`, or `font` of the profile.
    pub table: String,
    /// The key in that table, such as `border.width`.
    pub name: String,
    /// One paragraph. Can be empty.
    pub help: String,
    pub kind: Kind,
    /// What is in use, as `save_setting` takes it.
    pub text: String,
    /// Whether the file has it at `path`, so that `reset_setting` changes something.
    pub is_set: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// `true` or `false`.
    Switch,
    /// One of these.
    Choice(Vec<String>),
    Whole,
    Number,
    Text,
    /// Like `#88c0d0`.
    Color,
    /// Separated by commas. See `join_texts`.
    Texts,
    Numbers,
}

/// Every setting with its current value, in the order of the schema.
pub fn settings(dir: &Path) -> Result<Vec<Setting>, String> {
    let text = read(dir)?;
    // With a mistake in the file, the values would not be the ones in use.
    resolve(&text, dir)?;
    let file: Table = parse(&text, FILE)?;
    let in_use = parse::<ConfigFile>(&text, FILE)?.appearance.profile;
    let merged = profile(ProfileChoice::Named(in_use.clone()), &file)?;
    static SCHEMA: LazyLock<Json> = LazyLock::new(schema_value);
    let schema = &*SCHEMA;

    let mut names = vec![DEFAULT_PROFILE.to_owned()];
    let profiles = at(&file, &["appearance", "profiles"]).and_then(Value::as_table);
    names.extend(profiles.into_iter().flat_map(|table| table.keys().cloned()));
    names.sort();
    names.dedup();
    let mut found = vec![Setting {
        path: vec!["appearance".into(), "profile".into()],
        table: "appearance".into(),
        name: "profile".into(),
        help: "The profile that the pages about looks change.".into(),
        kind: Kind::Choice(names),
        is_set: at(&file, &["appearance", "profile"]).is_some(),
        text: in_use.clone(),
    }];
    let of_profile = ["appearance", "profiles", &in_use].map(str::to_owned);
    for (root, base, values) in [
        (schema, &[][..], &file),
        (&schema["definitions"]["Profile"], &of_profile[..], &merged),
    ] {
        for (table, property) in properties(root) {
            if table == "appearance" {
                continue;
            }
            let Some(inner) = target(schema, property).filter(|to| to["properties"].is_object())
            else {
                continue;
            };
            let place = Place {
                schema,
                file: &file,
                values,
                base,
                table,
            };
            place.add(inner, &mut Vec::new(), &mut found);
        }
    }
    Ok(found)
}

/// Changes one setting in the file, unless the settings would have a mistake. Without text, it
/// goes back to its default. `check` finds mistakes that only the app knows of.
pub fn save_setting(
    dir: &Path,
    setting: &Setting,
    text: &str,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let text = text.trim();
    if text.is_empty() {
        return reset_setting(dir, setting, check);
    }
    let number = |text: &str| {
        let number = text.trim().parse::<f64>().ok();
        let number = number.filter(|number| number.is_finite());
        number.ok_or_else(|| format!("\"{}\" is not a number", text.trim()))
    };
    let value: toml_edit::Value = match setting.kind {
        Kind::Switch => (text == "true").into(),
        Kind::Whole => {
            let number = text.parse::<i64>();
            number
                .map_err(|_| format!("\"{text}\" is not a whole number"))?
                .into()
        }
        Kind::Number => number(text)?.into(),
        Kind::Choice(_) | Kind::Text | Kind::Color => text.into(),
        Kind::Texts => Array::from_iter(split_texts(text)?).into(),
        Kind::Numbers => {
            let numbers: Result<Vec<_>, _> = text.split(',').map(number).collect();
            Array::from_iter(numbers?).into()
        }
    };
    let changed = with_value(&read(dir)?, &setting.keys(), value)?;
    save_checked(dir, changed, check)
}

/// Adds a profile that starts as the one in use, and uses it.
pub fn add_profile(
    dir: &Path,
    name: &str,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let text = read(dir)?;
    let name = free_name(&parse(&text, FILE)?, name)?;
    let in_use = parse::<ConfigFile>(&text, FILE)?.appearance.profile;
    let text = with_value(&text, &["appearance", "profile"], name)?;
    let path = ["appearance", "profiles", name, "inherits"];
    save_checked(dir, with_value(&text, &path, in_use)?, check)
}

fn free_name<'a>(file: &Table, name: &'a str) -> Result<&'a str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The profile needs a name".into());
    }
    if name == DEFAULT_PROFILE || at(file, &["appearance", "profiles", name]).is_some() {
        return Err(format!("There already is a profile \"{name}\""));
    }
    Ok(name)
}

/// Renames the profile in use, also where other profiles and rules name it.
pub fn rename_profile(
    dir: &Path,
    name: &str,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let text = read(dir)?;
    let name = free_name(&parse(&text, FILE)?, name)?;
    let old = in_use_but_default(&text)?;
    let text = edit(&text, |file| {
        let appearance = file.get_mut("appearance");
        let Some(appearance) = appearance.and_then(Item::as_table_like_mut) else {
            return Ok(());
        };
        rename(appearance.get_mut("profile"), &old, name);
        let profiles = appearance.get_mut("profiles");
        if let Some(profiles) = profiles.and_then(Item::as_table_like_mut) {
            rename_key(profiles, &old, name);
            for (_, profile) in profiles.iter_mut() {
                rename_parent(profile, &old, name);
            }
        }
        let rules: Vec<&mut dyn TableLike> = match appearance.get_mut("rules") {
            Some(Item::ArrayOfTables(rules)) => rules.iter_mut().map(|rule| rule as _).collect(),
            Some(Item::Value(toml_edit::Value::Array(rules))) => rules
                .iter_mut()
                .filter_map(|rule| Some(rule.as_inline_table_mut()? as _))
                .collect(),
            _ => Vec::new(),
        };
        for profile in rules.into_iter().filter_map(|rule| rule.get_mut("profile")) {
            rename_parent(profile, &old, name);
            rename(Some(profile), &old, name);
        }
        Ok(())
    })?;
    save_checked(dir, text, check)
}

/// Deletes the profile in use, and uses the one it inherits from.
pub fn remove_profile(
    dir: &Path,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let text = read(dir)?;
    let old = in_use_but_default(&text)?;
    let file: Table = parse(&text, FILE)?;
    let names_it = |value: &Value| value.as_str() == Some(&old);
    let inherits_it = |profile: &Value| profile.get("inherits").is_some_and(names_it);
    let profiles = at(&file, &["appearance", "profiles"]).and_then(Value::as_table);
    let mut profiles = profiles.into_iter().flatten();
    if let Some((heir, _)) = profiles.find(|(_, profile)| inherits_it(profile)) {
        return Err(format!("The profile \"{heir}\" inherits from \"{old}\""));
    }
    let rules = at(&file, &["appearance", "rules"]).and_then(Value::as_array);
    let mut used = rules
        .into_iter()
        .flatten()
        .filter_map(|it| it.get("profile"));
    if used.any(|profile| names_it(profile) || inherits_it(profile)) {
        return Err(format!("A rule uses the profile \"{old}\""));
    }
    let path = ["appearance", "profiles", &old];
    let parent = at(&file, &[&path[..], &["inherits"]].concat()).and_then(Value::as_str);
    let parent = parent.unwrap_or(DEFAULT_PROFILE);
    let text = with_value(&text, &["appearance", "profile"], parent)?;
    save_checked(dir, without_value(&text, &path)?, check)
}

/// `default` always exists, even without a table in the file.
fn in_use_but_default(text: &str) -> Result<String, String> {
    let name = parse::<ConfigFile>(text, FILE)?.appearance.profile;
    match name == DEFAULT_PROFILE {
        true => Err(format!("The profile \"{name}\" always stays")),
        false => Ok(name),
    }
}

fn rename_parent(profile: &mut Item, old: &str, new: &str) {
    let profile = profile.as_table_like_mut();
    rename(profile.and_then(|it| it.get_mut("inherits")), old, new);
}

fn rename(item: Option<&mut Item>, old: &str, new: &str) {
    let value = item.and_then(Item::as_value_mut);
    if let Some(value) = value.filter(|value| value.as_str() == Some(old)) {
        let decor = value.decor().clone();
        *value = new.into();
        *value.decor_mut() = decor;
    }
}

/// Puts all entries back one by one, since a new one goes to the end.
fn rename_key(table: &mut dyn TableLike, old: &str, new: &str) {
    let keys: Vec<Key> = table
        .iter()
        .filter_map(|(key, _)| table.key(key).cloned())
        .collect();
    for key in keys {
        let Some(item) = table.remove(key.get()) else {
            continue;
        };
        let key = match key.get() == old {
            true => Key::new(new)
                .with_leaf_decor(key.leaf_decor().clone())
                .with_dotted_decor(key.dotted_decor().clone()),
            false => key,
        };
        table.entry_format(&key).or_insert(item);
    }
}

/// Takes the setting out of the file, so that the default or the inherited value applies.
pub fn reset_setting(
    dir: &Path,
    setting: &Setting,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    save_checked(dir, without_value(&read(dir)?, &setting.keys())?, check)
}

impl Setting {
    /// The same after another profile was chosen.
    pub fn id(&self) -> String {
        format!("{}.{}", self.table, self.name)
    }

    fn keys(&self) -> Vec<&str> {
        self.path.iter().map(String::as_str).collect()
    }
}

struct Place<'a> {
    schema: &'a Json,
    file: &'a Table,
    /// What applies, which a profile can inherit.
    values: &'a Table,
    /// Where `table` is in the file.
    base: &'a [String],
    table: &'a str,
}

impl Place<'_> {
    fn add(&self, of: &Json, keys: &mut Vec<String>, found: &mut Vec<Setting>) {
        for (key, property) in properties(of) {
            keys.push(key.clone());
            let target = target(self.schema, property);
            if let Some(kind) = target.and_then(kind) {
                let mut path = self.base.to_vec();
                path.push(self.table.to_owned());
                path.extend(keys.iter().cloned());
                let within = &path[self.base.len()..];
                let default = &property["default"];
                let text = at(self.values, within).map_or_else(|| json_text(default), toml_text);
                found.push(Setting {
                    table: self.table.to_owned(),
                    name: keys.join("."),
                    help: help(property),
                    kind,
                    text,
                    is_set: at(self.file, &path).is_some(),
                    path,
                });
            } else if let Some(inner) = target {
                self.add(inner, keys, found);
            }
            keys.pop();
        }
    }
}

fn properties(of: &Json) -> impl Iterator<Item = (&String, &Json)> {
    of["properties"].as_object().into_iter().flatten()
}

/// The definition that a property refers to, or the property itself.
fn target<'a>(schema: &'a Json, property: &'a Json) -> Option<&'a Json> {
    let reference = [&property["$ref"], &property["allOf"][0]["$ref"]];
    match reference.into_iter().find_map(Json::as_str) {
        Some(reference) => schema.pointer(reference.strip_prefix('#')?),
        None => Some(property),
    }
}

/// `None` for tables, and for lists of them.
fn kind(of: &Json) -> Option<Kind> {
    let choices = |of: &Json| -> Vec<String> {
        let several = of["enum"].as_array().into_iter().flatten();
        let all = several.chain([&of["const"]]);
        all.filter_map(|name| name.as_str().map(str::to_owned))
            .collect()
    };
    let mut names = choices(of);
    names.extend(
        of["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(choices),
    );
    if !names.is_empty() {
        return Some(Kind::Choice(names));
    }
    let is = |of: &Json, name: &str| {
        let kinds = &of["type"];
        kinds == name
            || kinds
                .as_array()
                .is_some_and(|all| all.iter().any(|one| one == name))
    };
    let pattern = of["pattern"].as_str();
    Some(match of {
        of if is(of, "boolean") => Kind::Switch,
        of if is(of, "integer") => Kind::Whole,
        of if is(of, "number") => Kind::Number,
        of if is(of, "string") && pattern.is_some_and(|it| it.starts_with("^#")) => Kind::Color,
        of if is(of, "string") => Kind::Text,
        of if is(of, "array") && is(&of["items"], "string") => Kind::Texts,
        of if is(of, "array") && is(&of["items"], "number") => Kind::Numbers,
        _ => return None,
    })
}

fn help(property: &Json) -> String {
    let help = property["description"].as_str().unwrap_or_default();
    // The schema is Markdown.
    help.replace('\n', " ").replace('`', "")
}

fn at<'a>(table: &'a Table, path: &[impl AsRef<str>]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let mut value = table.get(first.as_ref())?;
    for key in rest {
        value = value.get(key.as_ref())?;
    }
    Some(value)
}

fn json_text(value: &Json) -> String {
    match value {
        Json::Null => String::new(),
        Json::String(text) => text.clone(),
        Json::Number(number) => number
            .as_f64()
            .map_or_else(|| number.to_string(), |number| number.to_string()),
        Json::Array(values) if values.iter().all(Json::is_string) => {
            join_texts(values.iter().filter_map(Json::as_str))
        }
        Json::Array(values) => values.iter().map(json_text).collect::<Vec<_>>().join(", "),
        value => value.to_string(),
    }
}

/// Puts those in quotes that would not come back the same from `split_texts`.
pub fn join_texts<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let texts = texts.into_iter().map(|text| {
        let is_plain = !text.is_empty() && text.trim() == text && !text.contains([',', '"']);
        match is_plain {
            true => text.to_owned(),
            false => format!("\"{}\"", text.replace('"', "\"\"")),
        }
    });
    texts.collect::<Vec<_>>().join(", ")
}

/// Takes values that are separated by commas. One in double quotes can have commas, and two double
/// quotes stand for one.
pub fn split_texts(text: &str) -> Result<Vec<String>, String> {
    let mut texts = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.char_indices().peekable();
            let end = loop {
                match chars.next() {
                    Some((_, '"')) if chars.next_if(|(_, next)| *next == '"').is_some() => {
                        value.push('"');
                    }
                    Some((at, '"')) => break at + 1,
                    Some((_, char)) => value.push(char),
                    None => return Err(format!("A quote is not closed: {text}")),
                }
            };
            rest = quoted[end..].trim_start();
            if !rest.is_empty() && !rest.starts_with(',') {
                return Err(format!("A comma is missing after \"{value}\""));
            }
            texts.push(value);
            rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
        } else {
            let (value, after) = rest.split_once(',').unwrap_or((rest, ""));
            if !value.trim().is_empty() {
                texts.push(value.trim().to_owned());
            }
            rest = after.trim_start();
        }
    }
    Ok(texts)
}

fn toml_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Float(number) => number.to_string(),
        Value::Array(values) if values.iter().all(Value::is_str) => {
            join_texts(values.iter().filter_map(Value::as_str))
        }
        Value::Array(values) => values.iter().map(toml_text).collect::<Vec<_>>().join(", "),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Conditions, load};
    use std::{env, fs};

    const LIGHT: Conditions = Conditions {
        dark: false,
        focused: Some(false),
        process: "",
        cwd: None,
        host: None,
        host_tags: &[],
    };

    fn find(dir: &Path, table: &str, name: &str) -> Setting {
        let all = settings(dir).unwrap();
        let found = all
            .into_iter()
            .find(|it| it.table == table && it.name == name);
        found.unwrap_or_else(|| panic!("no {table}.{name}"))
    }

    #[test]
    fn every_setting_takes_its_own_value_back() {
        let dir = env::temp_dir().join(format!("nt-form-all-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let before = load(&dir).unwrap();
        let all = settings(&dir).unwrap();
        assert!(all.len() > 60, "{}", all.len());
        for setting in &all {
            assert!(!setting.is_set, "{setting:?}");
            let is_optional = matches!(setting.kind, Kind::Text | Kind::Color | Kind::Texts)
                || setting.name == "position";
            assert!(!setting.text.is_empty() || is_optional, "{setting:?}");
            if let Kind::Choice(names) = &setting.kind {
                assert!(names.contains(&setting.text), "{setting:?}");
            }
            save_setting(&dir, setting, &setting.text, |_| Ok(())).unwrap();
        }
        let mut after = load(&dir).unwrap();
        assert_eq!(
            after.looks.appearance(&LIGHT),
            before.looks.appearance(&LIGHT)
        );
        // The profile now names what it left to the defaults.
        after.looks = before.looks.clone();
        assert_eq!(after, before);
        for (old, new) in all.iter().zip(settings(&dir).unwrap()) {
            assert_eq!(new.is_set, !old.text.is_empty(), "{new:?}");
            assert_eq!(new.text, old.text);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn values_of_a_list_can_have_commas() {
        for (texts, shown) in [
            (&["a", "b c"][..], "a, b c"),
            (&["a,b", "c"], "\"a,b\", c"),
            (
                &["say \"hi\"", "", " x"],
                "\"say \"\"hi\"\"\", \"\", \" x\"",
            ),
            (&[], ""),
        ] {
            assert_eq!(join_texts(texts.iter().copied()), shown);
            assert_eq!(split_texts(shown).unwrap(), texts);
        }
        assert_eq!(split_texts(" a ,, b,").unwrap(), ["a", "b"]);
        assert_eq!(split_texts("5\" disk").unwrap(), ["5\" disk"]);
        for wrong in ["\"a", "\"a\" b", "a, \"b,"] {
            assert!(split_texts(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_new_profile_starts_as_the_one_in_use() {
        let dir = env::temp_dir().join(format!("nt-form-new-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = |_: &Config| Ok(());
        for before in [
            "# mine\n",
            "# mine\nappearance = { theme = \"null-light\" }\n",
            "# mine\n[appearance]\nprofile = \"default\"\n[appearance.profiles.default]\nfont.size = 20\n",
        ] {
            fs::write(dir.join(FILE), before).unwrap();
            let size = load(&dir).unwrap().dark.font.size;
            add_profile(&dir, " my work ", ok).unwrap();
            let shown = find(&dir, "font", "size");
            assert_eq!((shown.text, shown.is_set), (size.to_string(), false));
            assert_eq!(find(&dir, "appearance", "profile").text, "my work");
            // Changes stay in the new one.
            let size_setting = find(&dir, "font", "size");
            save_setting(&dir, &size_setting, "30", ok).unwrap();
            let profile = find(&dir, "appearance", "profile");
            let saved = save_setting(&dir, &profile, "default", ok).unwrap();
            assert_eq!(saved.dark.font.size, size);
            let text = fs::read_to_string(dir.join(FILE)).unwrap();
            assert!(text.starts_with("# mine\n"), "{text}");
            for wrong in ["", " ", "default", "my work"] {
                assert!(add_profile(&dir, wrong, ok).is_err(), "{wrong:?}");
            }
            assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), text);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_renamed_profile_keeps_its_place_and_whoever_names_it() {
        let dir = env::temp_dir().join(format!("nt-form-rename-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = |_: &Config| Ok(());
        for before in [
            r#"# top
[appearance]
profile = "work" # in use

# about work
[appearance.profiles.work]
font.size = 20 # big
[appearance.profiles.work.window]
padding = [3, 3]
# about home
[appearance.profiles.home]
inherits = "work"

[[appearance.rules]]
when.focused = true
profile = "work"
[[appearance.rules]]
when.focused = false
profile = { inherits = "work", font.size = 9 }
"#,
            r#"# top
appearance.profile = "work"
# about work
appearance.profiles.work.font.size = 20
appearance.profiles.work.window.padding = [3, 3]
# about home
appearance.profiles.home.inherits = "work" # why
appearance.rules = [{ when.focused = true, profile = "work" }]
"#,
            r#"[appearance]
profile = "work"
profiles = { work = { font = { size = 20 } }, home = { inherits = "work" } }
"#,
        ] {
            fs::write(dir.join(FILE), before).unwrap();
            let old = load(&dir).unwrap();
            let new = rename_profile(&dir, " my job ", ok).unwrap();
            assert_eq!(new.dark.font.size, old.dark.font.size);
            let after = fs::read_to_string(dir.join(FILE)).unwrap();
            let expected = before
                .replace("\"work\"", "\"my job\"")
                .replace("profiles.work", "profiles.\"my job\"")
                .replace("{ work =", "{ \"my job\" =");
            assert_eq!(after, expected);
            for wrong in ["", "default", "home", "my job"] {
                assert!(rename_profile(&dir, wrong, ok).is_err(), "{wrong:?}");
            }
            assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), after);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_profile_goes_unless_something_needs_it() {
        let dir = env::temp_dir().join(format!("nt-form-remove-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = |_: &Config| Ok(());
        let base = r#"[appearance]
profile = "work"
# stays
[appearance.profiles.base]
font.size = 20
[appearance.profiles.work]
inherits = "base"
font.size = 30
[appearance.profiles.work.window]
padding = [3, 3]
"#;
        for (more, problem) in [
            (
                "[appearance.profiles.home]\ninherits = \"work\"\n",
                "\"home\" inherits",
            ),
            (
                "[[appearance.rules]]\nwhen.focused = true\nprofile = \"work\"\n",
                "A rule",
            ),
            (
                "[[appearance.rules]]\nwhen.focused = true\nprofile.inherits = \"work\"\n",
                "A rule",
            ),
        ] {
            let text = format!("{base}{more}");
            fs::write(dir.join(FILE), &text).unwrap();
            let error = remove_profile(&dir, ok).unwrap_err();
            assert!(error.contains(problem), "{error}");
            assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), text);
        }
        fs::write(dir.join(FILE), base).unwrap();
        assert_eq!(remove_profile(&dir, ok).unwrap().dark.font.size, 20.);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains("work") && text.contains("# stays"), "{text}");
        remove_profile(&dir, ok).unwrap();
        assert_eq!(find(&dir, "appearance", "profile").text, "default");
        // That one always exists.
        assert!(remove_profile(&dir, ok).is_err());
        assert!(rename_profile(&dir, "mine", ok).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_change_in_the_profile_in_use_and_go_back() {
        let dir = env::temp_dir().join(format!("nt-form-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let before = "# mine\n[appearance]\nprofile = \"big\" # now\n\
                      [appearance.profiles.base]\nfont.size = 20\n\
                      [appearance.profiles.big]\ninherits = \"base\"\n";
        fs::write(dir.join(FILE), before).unwrap();
        let ok = |_: &Config| Ok(());
        let size = find(&dir, "font", "size");
        assert_eq!((&*size.text, size.is_set), ("20", false));
        let profile = find(&dir, "appearance", "profile");
        let names = ["base", "big", "default"].map(str::to_owned);
        assert_eq!(profile.kind, Kind::Choice(names.into()));

        let saved = save_setting(&dir, &size, "24.5", ok).unwrap();
        assert_eq!(saved.dark.font.size, 24.5);
        let size = find(&dir, "font", "size");
        assert_eq!((&*size.text, size.is_set), ("24.5", true));
        assert_eq!(reset_setting(&dir, &size, ok).unwrap().dark.font.size, 20.);

        let border = find(&dir, "window", "border.width");
        assert_eq!(
            save_setting(&dir, &border, "3", ok)
                .unwrap()
                .dark
                .window
                .border
                .width,
            3.
        );
        let padding = find(&dir, "window", "padding");
        assert_eq!(padding.text, "12, 14");
        let saved = save_setting(&dir, &padding, "1,2", ok).unwrap();
        assert_eq!(saved.dark.window.padding, [1., 2.]);
        let fallback = find(&dir, "font", "fallback");
        let saved = save_setting(&dir, &fallback, "A B, C,", ok).unwrap();
        assert_eq!(saved.dark.font.fallback, ["A B", "C"]);
        // Nothing typed is the default again.
        let saved = save_setting(&dir, &fallback, " ", ok).unwrap();
        assert!(saved.dark.font.fallback.is_empty());

        // The first setting goes below the comments, also without a line break at the end.
        let other = dir.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join(FILE), "# top").unwrap();
        save_setting(&other, &find(&other, "mux", "keep_alive"), "true", ok).unwrap();
        let text = fs::read_to_string(other.join(FILE)).unwrap();
        assert_eq!(text, "# top\n[mux]\nkeep_alive = true\n");

        // Mistakes leave the file alone.
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(text.contains("# mine") && text.contains("# now"), "{text}");
        for (table, name, typed, problem) in [
            ("font", "size", "1000", "from 4 to 128"),
            ("font", "size", "big", "\"big\" is not a number"),
            ("font", "size", "NaN", "\"NaN\" is not a number"),
            ("terminal", "scrollback", "1.5", "not a whole number"),
            ("terminal", "shell", "zsh", "not \"zsh\""),
            ("window", "padding", "1", ""),
            ("pane", "divider_color", "red", "\"red\" is not a color"),
        ] {
            let error = save_setting(&dir, &find(&dir, table, name), typed, ok).unwrap_err();
            assert!(error.contains(problem), "{error:?} lacks {problem:?}");
        }
        let refuse = |_: &Config| Err("no".to_owned());
        assert_eq!(save_setting(&dir, &size, "9", refuse), Err("no".into()));
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), text);
        fs::remove_dir_all(&dir).unwrap();
    }
}
