//! Settings that are lists of tables, such as `[[snippets]]`, for a form that edits `config.toml`.

use crate::{Config, FILE, document, edit, read, resolve, save_checked};
use std::path::Path;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, TableLike, Value};

/// Where a list is in the file, and what its entries have.
#[derive(Debug)]
pub struct List {
    pub path: &'static [&'static str],
    /// Leaves out the entries without this key.
    pub having: Option<&'static str>,
    pub fields: &'static [ListField],
}

#[derive(Debug)]
pub struct ListField {
    /// Within the entry.
    pub path: &'static [&'static str],
    pub kind: FieldKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    /// Text in which `\r`, `\n`, `\t`, `\e`, `\\` and `\u{1b}` stand for characters. Spaces
    /// around it count.
    Escaped,
    /// A command, written like in a shell.
    Words,
    /// `true` or `false`.
    Flag,
}

/// The text of each field, which is empty where the file has nothing. `None` for what can only be
/// changed in the file, such as a theme for each mode of the system.
pub type Entry = Vec<Option<String>>;

pub fn entries(dir: &Path, list: &List) -> Result<Vec<Entry>, String> {
    let text = read(dir)?;
    resolve(&text, dir)?;
    let entries = entries_of(&document(&text)?, list);
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

/// Puts `new` in the place of the entry at that index, or at the end without one. `old` is what
/// the user saw there. Without `new`, the entry is removed.
pub fn save_entry(
    dir: &Path,
    list: &List,
    old: Option<(usize, &Entry)>,
    new: Option<&Entry>,
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let values = new.map(|new| values(list, new)).transpose()?;
    let changed = edit(&read(dir)?, |file| {
        let index = match old {
            Some((index, old)) => match entries_of(file, list).get(index) {
                Some((place, now)) if now == old => Some(*place),
                _ => return Err(format!("{FILE} has changed. Try again")),
            },
            None => None,
        };
        let entries = list_item(file, list.path)?;
        let Some(values) = values else {
            if let Some(index) = index {
                remove(entries, |at, _| at == index);
            }
            return Ok(());
        };
        let fill = |table: &mut dyn TableLike| {
            for (field, value) in list.fields.iter().zip(values) {
                // What the form cannot show stays.
                if let Some(value) = value {
                    set(table, field.path, value)?;
                }
            }
            Ok(())
        };
        match (entries, index) {
            (Item::ArrayOfTables(tables), Some(index)) => {
                fill(tables.get_mut(index).expect("the entry was found"))
            }
            (Item::ArrayOfTables(tables), None) => {
                let mut table = toml_edit::Table::new();
                fill(&mut table)?;
                tables.push(table);
                Ok(())
            }
            (Item::Value(Value::Array(tables)), Some(index)) => {
                let table = tables.get_mut(index).and_then(Value::as_inline_table_mut);
                fill(table.expect("the entry was found"))
            }
            (Item::Value(Value::Array(tables)), None) => {
                let mut table = InlineTable::new();
                fill(&mut table)?;
                tables.push(table);
                Ok(())
            }
            _ => Err(format!("{FILE}: {} must be a list", list.path.join("."))),
        }
    })?;
    save_checked(dir, changed, check)
}

/// Removes the key bindings that `removes` finds by their key and action, and adds others at the
/// end, where they win.
pub fn save_keys(
    dir: &Path,
    removes: impl Fn(&str, &str) -> bool,
    adds: &[(String, String)],
    check: impl FnOnce(&Config) -> Result<(), String>,
) -> Result<Config, String> {
    let changed = edit(&read(dir)?, |file| {
        let bindings = list_item(file, &["keybindings"])?;
        remove(bindings, |_, table| {
            let text = |key| table.get(key).and_then(Item::as_str);
            text("key")
                .zip(text("action"))
                .is_some_and(|(key, action)| removes(key, action))
        });
        for (key, action) in adds {
            let pairs = [("key", key.as_str()), ("action", action.as_str())];
            match bindings {
                Item::ArrayOfTables(tables) => {
                    let mut table = toml_edit::Table::new();
                    for (name, text) in pairs {
                        table.insert(name, toml_edit::value(text));
                    }
                    tables.push(table);
                }
                Item::Value(Value::Array(tables)) => tables.push(InlineTable::from_iter(pairs)),
                _ => return Err(format!("{FILE}: keybindings must be a list")),
            }
        }
        Ok(())
    })?;
    save_checked(dir, changed, check)
}

/// `None` where the field stays as it is, and `Some(None)` where it is taken out.
fn values(list: &List, entry: &Entry) -> Result<Vec<Option<Option<Value>>>, String> {
    let fields = list.fields.iter().zip(entry);
    fields
        .map(|(field, text)| {
            let Some(text) = text.as_deref() else {
                return Ok(None);
            };
            let text = match field.kind {
                FieldKind::Escaped => text,
                _ => text.trim(),
            };
            if text.is_empty() {
                return Ok(Some(None));
            }
            Ok(Some(Some(match field.kind {
                FieldKind::Text => text.into(),
                FieldKind::Escaped => unescape(text)?.into(),
                FieldKind::Flag => (text == "true").into(),
                FieldKind::Words => {
                    let words = shlex::split(text);
                    let words = words.ok_or_else(|| format!("A quote is not closed: {text}"))?;
                    Array::from_iter(words).into()
                }
            })))
        })
        .collect()
}

/// With their places in the file.
fn entries_of(file: &DocumentMut, list: &List) -> Vec<(usize, Entry)> {
    let mut item = Some(file.as_item());
    for key in list.path {
        item = item.and_then(|item| item.as_table_like()?.get(key));
    }
    let entry = |table: &dyn TableLike| {
        let fields = list.fields.iter();
        fields.map(|field| text(table, field)).collect()
    };
    let is_listed = |table: &dyn TableLike| list.having.is_none_or(|key| table.contains_key(key));
    match item {
        Some(Item::ArrayOfTables(tables)) => {
            let tables = tables.iter().enumerate();
            let tables = tables.filter(|(_, table)| is_listed(*table));
            tables.map(|(at, table)| (at, entry(table))).collect()
        }
        Some(Item::Value(Value::Array(tables))) => {
            let tables = tables.iter().enumerate();
            let tables = tables.filter_map(|(at, table)| Some((at, table.as_inline_table()?)));
            let tables = tables.filter(|(_, table)| is_listed(*table));
            tables.map(|(at, table)| (at, entry(table))).collect()
        }
        _ => Vec::new(),
    }
}

fn text(table: &dyn TableLike, field: &ListField) -> Option<String> {
    let (first, rest) = field.path.split_first()?;
    let mut item = table.get(first);
    for key in rest {
        item = match item {
            // The name of a profile is short for one that only inherits it.
            Some(name) if name.is_str() => item.filter(|_| *key == "inherits"),
            Some(table) => table.as_table_like()?.get(key),
            None => None,
        };
    }
    let Some(item) = item else {
        return Some(String::new());
    };
    match field.kind {
        FieldKind::Text => item.as_str().map(str::to_owned),
        FieldKind::Escaped => item.as_str().map(escape),
        FieldKind::Flag => item.as_bool().map(|on| on.to_string()),
        FieldKind::Words => {
            let words: Option<Vec<_>> = item.as_array()?.iter().map(Value::as_str).collect();
            shlex::try_join(words?).ok()
        }
    }
}

fn escape(text: &str) -> String {
    let mut escaped = String::new();
    for char in text.chars() {
        match char {
            '\r' => escaped.push_str("\\r"),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\u{1b}' => escaped.push_str("\\e"),
            '\\' => escaped.push_str("\\\\"),
            char if char.is_control() => escaped.extend(char.escape_unicode()),
            char => escaped.push(char),
        }
    }
    escaped
}

fn unescape(text: &str) -> Result<String, String> {
    let mut plain = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('\\') {
        plain.push_str(before);
        let mut chars = after.chars();
        let escaped = match chars.next() {
            Some('r') => Some('\r'),
            Some('n') => Some('\n'),
            Some('t') => Some('\t'),
            Some('e') => Some('\u{1b}'),
            Some('\\') => Some('\\'),
            Some('u') => {
                let code = chars.as_str().strip_prefix('{');
                code.and_then(|code| code.split_once('}'))
                    .and_then(|(code, after)| {
                        chars = after.chars();
                        char::from_u32(u32::from_str_radix(code, 16).ok()?)
                    })
            }
            _ => None,
        };
        plain.push(escaped.ok_or("After \\ comes r, n, t, e, u{1b} or another \\")?);
        rest = chars.as_str();
    }
    plain.push_str(rest);
    Ok(plain)
}

fn set(table: &mut dyn TableLike, path: &[&str], value: Option<Value>) -> Result<(), String> {
    let (key, rest) = path.split_first().expect("the path has a key");
    if !rest.is_empty() {
        let item = table
            .entry(key)
            .or_insert_with(|| toml_edit::value(InlineTable::new()));
        if let Some(name) = item.as_str() {
            let inherits = InlineTable::from_iter([("inherits", name)]);
            *item = toml_edit::value(inherits);
        }
        let inner = item.as_table_like_mut();
        let inner = inner.ok_or_else(|| format!("{FILE}: \"{key}\" must be a table"))?;
        return set(inner, rest, value);
    }
    let Some(mut value) = value else {
        table.remove(key);
        return Ok(());
    };
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
    }
    table.insert(key, Item::Value(value));
    Ok(())
}

/// The list at the path, which is empty if the file does not have it.
fn list_item<'a>(file: &'a mut DocumentMut, path: &[&str]) -> Result<&'a mut Item, String> {
    let (last, tables) = path.split_last().expect("the path has a key");
    let mut item = file.as_item_mut();
    for key in tables {
        let table = item.as_table_like_mut();
        let table = table.ok_or_else(|| format!("{FILE}: \"{key}\" must be in a table"))?;
        item = table.entry(key).or_insert_with(|| {
            let mut table = toml_edit::Table::new();
            table.set_implicit(true);
            Item::Table(table)
        });
    }
    // Only values fit in an inline table.
    let is_inline = item.is_inline_table();
    let table = item.as_table_like_mut();
    let table = table.ok_or_else(|| format!("{FILE}: \"{last}\" must be in a table"))?;
    Ok(table.entry(last).or_insert_with(|| match is_inline {
        true => toml_edit::value(Array::new()),
        false => Item::ArrayOfTables(ArrayOfTables::new()),
    }))
}

fn remove(list: &mut Item, removes: impl Fn(usize, &dyn TableLike) -> bool) {
    let mut index = 0;
    let mut stays = |table: Option<&dyn TableLike>| {
        let stays = table.is_none_or(|table| !removes(index, table));
        index += 1;
        stays
    };
    match list {
        Item::ArrayOfTables(tables) => tables.retain(|table| stays(Some(table))),
        Item::Value(Value::Array(tables)) => tables.retain(|table| {
            let table = table.as_inline_table();
            stays(table.map(|table| table as &dyn TableLike))
        }),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs};

    const AGENTS: List = List {
        path: &["acp_agents"],
        having: None,
        fields: &[
            ListField {
                path: &["name"],
                kind: FieldKind::Text,
            },
            ListField {
                path: &["command"],
                kind: FieldKind::Words,
            },
        ],
    };
    const RULES: List = List {
        path: &["appearance", "rules"],
        having: None,
        fields: &[
            ListField {
                path: &["when", "focused"],
                kind: FieldKind::Flag,
            },
            ListField {
                path: &["profile", "inherits"],
                kind: FieldKind::Text,
            },
            ListField {
                path: &["profile", "theme"],
                kind: FieldKind::Text,
            },
        ],
    };

    fn entry(texts: &[&str]) -> Entry {
        texts.iter().map(|text| Some((*text).to_owned())).collect()
    }

    #[test]
    fn entries_change_and_leave_the_rest_of_the_file() {
        let dir = env::temp_dir().join(format!("nt-entries-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = |_: &Config| Ok(());
        for before in [
            "# mine\n",
            "acp_agents = [{ name = \"x\", command = [\"x\"], resume = \"x {{session}}\" }] # old\n",
            "[[acp_agents]]\nname = \"x\" # old\ncommand = [\"x\"]\nresume = \"x {{session}}\"\n",
        ] {
            fs::write(dir.join(FILE), before).unwrap();
            let count = entries(&dir, &AGENTS).unwrap().len();
            let new = entry(&["b", "run 'a b' --acp"]);
            let saved = save_entry(&dir, &AGENTS, None, Some(&new), ok).unwrap();
            assert_eq!(saved.acp_agents[count].command, ["run", "a b", "--acp"]);
            let all = entries(&dir, &AGENTS).unwrap();
            assert_eq!(all[count], new);

            let changed = entry(&["c", "y"]);
            let saved = save_entry(&dir, &AGENTS, Some((0, &all[0])), Some(&changed), ok).unwrap();
            assert_eq!(saved.acp_agents[0].name, "c");
            // The form does not know this one.
            assert_eq!(saved.acp_agents[0].resume.is_some(), count == 1);
            // Someone else changed the file since.
            assert!(save_entry(&dir, &AGENTS, Some((0, &all[0])), None, ok).is_err());
            save_entry(&dir, &AGENTS, Some((0, &changed)), None, ok).unwrap();
            assert_eq!(entries(&dir, &AGENTS).unwrap().len(), count);
        }
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        for wrong in [entry(&["", "y"]), entry(&["d", ""]), entry(&["d", "'y"])] {
            assert!(save_entry(&dir, &AGENTS, None, Some(&wrong), ok).is_err());
        }
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), text);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rules_can_name_a_profile_or_have_parts_of_one() {
        let dir = env::temp_dir().join(format!("nt-rules-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = |_: &Config| Ok(());
        let before = "[[appearance.rules]]\nwhen = {}\nprofile = \"default\"\n\
                      [[appearance.rules]]\nwhen.host = \"db\"\n\
                      profile = { font.size = 20, theme = { dark = \"null-dark\", light = \"null-light\" } }\n";
        fs::write(dir.join(FILE), before).unwrap();
        let all = entries(&dir, &RULES).unwrap();
        assert_eq!(all[0], entry(&["", "default", ""]));
        let both = vec![Some(String::new()), Some(String::new()), None];
        assert_eq!(all[1], both);

        let new = entry(&["true", "default", "null-light"]);
        save_entry(&dir, &RULES, Some((0, &all[0])), Some(&new), ok).unwrap();
        let mut focused = both.clone();
        focused[0] = Some("false".into());
        save_entry(&dir, &RULES, Some((1, &both)), Some(&focused), ok).unwrap();
        assert_eq!(entries(&dir, &RULES).unwrap(), [new, focused]);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        for kept in ["font.size = 20", "host = \"db\"", "light = \"null-light\""] {
            assert!(text.contains(kept), "{text}");
        }
        // A rule needs both of its tables, also if they are empty.
        fs::write(dir.join(FILE), "appearance = { rules = [] }\n").unwrap();
        save_entry(&dir, &RULES, None, Some(&entry(&["", "", ""])), ok).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn some_entries_are_left_out_and_keep_their_place() {
        const TEXTS: List = List {
            path: &["keybindings"],
            having: Some("send_text"),
            fields: &[
                ListField {
                    path: &["key"],
                    kind: FieldKind::Text,
                },
                ListField {
                    path: &["send_text"],
                    kind: FieldKind::Escaped,
                },
            ],
        };
        let dir = env::temp_dir().join(format!("nt-texts-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ok = |_: &Config| Ok(());
        for before in [
            "[[keybindings]]\nkey = \"f5\"\naction = \"tab::new\"\n\
             [[keybindings]]\nkey = \"f6\"\nsend_text = \"a\\r\"\n",
            "keybindings = [{ key = \"f5\", action = \"tab::new\" }, { key = \"f6\", send_text = \"a\\r\" }]\n",
        ] {
            fs::write(dir.join(FILE), before).unwrap();
            let all = entries(&dir, &TEXTS).unwrap();
            assert_eq!(all, [entry(&["f6", "a\\r"])]);
            let new = entry(&["f7", " \\e[A\\\\\\u{7f} "]);
            let saved = save_entry(&dir, &TEXTS, Some((0, &all[0])), Some(&new), ok).unwrap();
            let last = saved.keybindings.last().unwrap();
            let text = " \u{1b}[A\\\u{7f} ".to_owned();
            assert_eq!(last.command, crate::Command::SendText(text));
            assert_eq!(entries(&dir, &TEXTS).unwrap(), std::slice::from_ref(&new));
            for wrong in ["", "\\", "\\x", "\\u{d800}", "\\u{1b"] {
                let wrong = entry(&["f8", wrong]);
                assert!(save_entry(&dir, &TEXTS, None, Some(&wrong), ok).is_err());
            }
            let saved = save_entry(&dir, &TEXTS, Some((0, &new)), None, ok).unwrap();
            assert_eq!(saved.keybindings.last().unwrap().key, "f5");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keys_are_taken_out_and_added_at_the_end() {
        let dir = env::temp_dir().join(format!("nt-keys-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bound = |key: &str, action: &str| (key.to_owned(), action.to_owned());
        for before in [
            "[[keybindings]]\nkey = \"f5\"\naction = \"tab::new\"\n\
             [[keybindings]]\nkey = \"f6\"\nsend_text = \"x\"\n",
            "keybindings = [{ key = \"f5\", action = \"tab::new\" }, { key = \"f6\", send_text = \"x\" }]\n",
        ] {
            fs::write(dir.join(FILE), before).unwrap();
            let adds = [bound("f7", "tab::new")];
            let removes = |_: &str, action: &str| action == "tab::new";
            let saved = save_keys(&dir, removes, &adds, |_| Ok(())).unwrap();
            let keys: Vec<_> = saved.keybindings.iter().map(|it| it.key.as_str()).collect();
            assert!(keys.ends_with(&["f6", "f7"]), "{keys:?}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
