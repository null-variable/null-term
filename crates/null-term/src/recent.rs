//! The hosts that the user connected to last, by their names. They come first in the lists.

use config::Host;
use gpui::{App, Global};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MOST: usize = 100;

/// The last one first.
#[derive(Default)]
struct Recent {
    names: Vec<String>,
    /// `None` keeps them only until the app quits.
    file: Option<PathBuf>,
}

impl Global for Recent {}

pub fn init(file: PathBuf, cx: &mut App) {
    let names = load(&file);
    cx.set_global(Recent {
        names,
        file: Some(file),
    });
}

/// Call when the user connects to the host.
pub fn add(name: &str, cx: &mut App) {
    let recent = cx.default_global::<Recent>();
    put_first(&mut recent.names, name);
    let (names, file) = (recent.names.clone(), recent.file.clone());
    let Some(file) = file else { return };
    let saving = async move {
        if let Err(error) = save(&file, &names) {
            eprintln!("could not save the recent connections: {error}");
        }
    };
    cx.background_executor().spawn(saving).detach();
}

/// Those that were never used stay in their order after the others.
pub fn sort(hosts: &mut [Host], cx: &App) {
    if let Some(recent) = cx.try_global::<Recent>() {
        sort_by_names(hosts, &recent.names);
    }
}

fn put_first(names: &mut Vec<String>, name: &str) {
    names.retain(|old| old != name);
    names.insert(0, name.to_owned());
    names.truncate(MOST);
}

fn sort_by_names(hosts: &mut [Host], names: &[String]) {
    hosts.sort_by_key(|host| {
        let place = names.iter().position(|name| *name == host.name);
        place.unwrap_or(names.len())
    });
}

/// Nothing depends on the file, so one that is missing or damaged counts as empty.
fn load(file: &Path) -> Vec<String> {
    let text = fs::read(file).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn save(file: &Path, names: &[String]) -> std::io::Result<()> {
    fs::write(file, serde_json::to_vec(names)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_host_comes_first() {
        let mut names = Vec::new();
        for name in ["db", "gone", "web", "db"] {
            put_first(&mut names, name);
        }
        assert_eq!(names, ["db", "web", "gone"]);
        let mut hosts = ["a", "web", "b", "db"].map(|name| Host::named(name.into()));
        sort_by_names(&mut hosts, &names);
        assert_eq!(hosts.map(|host| host.name), ["db", "web", "a", "b"]);

        for index in 0..=MOST {
            put_first(&mut names, &index.to_string());
        }
        assert_eq!((names.len(), &*names[0]), (MOST, "100"));
    }

    #[test]
    fn names_survive_a_restart_and_damage_does_no_harm() {
        let file = std::env::temp_dir().join(format!("nt-recent-{}", std::process::id()));
        let _ = fs::remove_file(&file);
        assert!(load(&file).is_empty());
        let names = ["웹".to_owned(), "db".to_owned()];
        save(&file, &names).unwrap();
        assert_eq!(load(&file), names);
        fs::write(&file, "[\"db").unwrap();
        assert!(load(&file).is_empty());
        fs::remove_file(&file).unwrap();
    }
}
