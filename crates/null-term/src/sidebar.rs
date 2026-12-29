//! Which parts of the sidebar are out of sight, also after a restart.

use gpui::{App, Global};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sidebar {
    pub hidden: bool,
    /// The titles of the parts of which only the title shows.
    pub folded: BTreeSet<String>,
}

/// What the user chose last, in any window. New windows start with it.
#[derive(Default)]
struct Last {
    sidebar: Sidebar,
    /// `None` keeps it only until the app quits.
    file: Option<PathBuf>,
}

impl Global for Last {}

pub fn init(file: PathBuf, cx: &mut App) {
    let sidebar = load(&file);
    cx.set_global(Last {
        sidebar,
        file: Some(file),
    });
}

pub fn last(cx: &App) -> Sidebar {
    cx.try_global::<Last>()
        .map(|last| last.sidebar.clone())
        .unwrap_or_default()
}

pub fn keep(sidebar: &Sidebar, cx: &mut App) {
    let last = cx.default_global::<Last>();
    last.sidebar = sidebar.clone();
    // It is tiny, and in the background a later choice could be overtaken by an earlier one.
    if let Some(file) = &last.file
        && let Err(error) = save(file, sidebar)
    {
        eprintln!("could not save the state of the sidebar: {error}");
    }
}

/// Nothing depends on the file, so one that is missing or damaged counts as empty.
fn load(file: &Path) -> Sidebar {
    let text = fs::read(file).unwrap_or_default();
    let (hidden, folded) = serde_json::from_slice(&text).unwrap_or_default();
    Sidebar { hidden, folded }
}

fn save(file: &Path, sidebar: &Sidebar) -> std::io::Result<()> {
    fs::write(
        file,
        serde_json::to_vec(&(sidebar.hidden, &sidebar.folded))?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn the_last_choice_survives_a_restart(cx: &mut TestAppContext) {
        let file = std::env::temp_dir().join(format!("nt-sidebar-{}", std::process::id()));
        fs::write(&file, "[true, [\"Ho").unwrap();
        cx.update(|cx| init(file.clone(), cx));
        assert_eq!(cx.update(|cx| last(cx)), Sidebar::default());
        let chosen = Sidebar {
            hidden: true,
            folded: ["Hosts".to_owned()].into(),
        };
        cx.update(|cx| keep(&chosen, cx));
        cx.update(|cx| init(file.clone(), cx));
        assert_eq!(cx.update(|cx| last(cx)), chosen);
        fs::remove_file(&file).unwrap();
    }
}
