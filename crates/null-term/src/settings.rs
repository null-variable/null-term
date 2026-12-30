//! Applies the user's settings, again whenever their files change.

use crate::{keymap, picture, quick, windows::Program};
use config::{Appearance, Changes, Conditions, Config, Host};
use futures::{FutureExt, StreamExt, channel::mpsc};
use gpui::{App, Global, SharedString, WindowAppearance};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Editors save in several steps, between which the file can be missing or empty.
pub const SETTLE: Duration = Duration::from_millis(100);

/// Observers hear about every change to how something looks.
pub struct Settings {
    dir: PathBuf,
    /// The last settings without a mistake.
    config: Config,
    problem: Option<SharedString>,
    /// Whether `config` may have a theme that is not in the file.
    previews: bool,
    /// Passes on the settings that the mux applies.
    configure: Box<dyn Fn(&config::Config)>,
}

impl Global for Settings {}

pub fn init(dir: PathBuf, configure: impl Fn(&config::Config) + 'static, cx: &mut App) {
    let (sender, mut changes) = mpsc::unbounded();
    // Watching starts before the first read, so no change is missed.
    let watcher = watch(&dir, move || {
        let _ = sender.unbounded_send(());
    });
    cx.set_global(Settings {
        dir: dir.clone(),
        config: Config::default(),
        problem: None,
        previews: false,
        configure: Box::new(configure),
    });
    update(config::load(&dir), cx);
    let watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            eprintln!("changed settings need a restart to apply: {error}");
            return;
        }
    };
    cx.spawn(async move |cx| {
        let _watcher = watcher;
        while changes.next().await.is_some() {
            cx.background_executor().timer(SETTLE).await;
            while let Some(Some(())) = changes.next().now_or_never() {}
            let dir = dir.clone();
            let loading = async move { config::load(&dir) };
            let result = cx.background_executor().spawn(loading).await;
            cx.update(|cx| update(result, cx));
        }
    })
    .detach();
}

pub fn watch(
    dir: &Path,
    changed: impl Fn() + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    // Only a directory that exists can be watched.
    fs::create_dir_all(dir)?;
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // Reading the settings must not count as a change to them.
        if !event.is_ok_and(|event| event.kind.is_access()) {
            changed();
        }
    })?;
    watcher.watch(&dir.canonicalize()?, RecursiveMode::Recursive)?;
    Ok(watcher)
}

fn update(result: Result<Config, String>, cx: &mut App) {
    let result = result.and_then(|config| {
        quick::parse_hotkey(&config.quick_terminal.hotkey)?;
        Ok((keymap::load(&config.keybindings, cx)?, config))
    });
    let settings = cx.global_mut::<Settings>();
    match result {
        Ok((keys, config)) => {
            (settings.configure)(&config);
            let looks_change = settings.config.looks != config.looks;
            settings.config = config;
            settings.previews = false;
            settings.problem = None;
            let copies = settings.config.copy_on_ctrl_c;
            let confirm = settings.config.confirm_paste;
            let config = &settings.config;
            let suggests = config.suggest_on_hash && !config.acp_agents.is_empty();
            terminal_view::set_copy_on_ctrl_c(copies, cx);
            terminal_view::set_confirm_paste(confirm, cx);
            terminal_view::set_suggest_on_hash(suggests, cx);
            keymap::apply(keys, cx);
            if looks_change {
                picture::forget(cx);
            }
        }
        Err(problem) => settings.problem = Some(problem.into()),
    }
    apply(cx);
}

/// The names of all themes, and of the one in use.
pub fn themes(cx: &App) -> (Vec<String>, String) {
    let Some(settings) = cx.try_global::<Settings>() else {
        return Default::default();
    };
    let current = settings.config.looks.theme(is_dark(cx)).to_owned();
    (config::themes(&settings.dir), current)
}

/// Shows a theme everywhere until `end_preview` or `save_theme`.
pub fn preview_theme(name: &str, cx: &mut App) {
    let dark = is_dark(cx);
    preview(|dir| config::preview_theme(dir, name, dark), cx);
}

/// How everything would look with the theme, without showing it anywhere.
pub fn theme_look(name: &str, cx: &App) -> Result<Arc<Appearance>, String> {
    let settings = cx.try_global::<Settings>();
    let settings = settings.ok_or("The settings are not available")?;
    let dark = is_dark(cx);
    let config = config::preview_theme(&settings.dir, name, dark)?;
    Ok(if dark { config.dark } else { config.light })
}

/// Shows the theme in use with other colors, until `end_preview` or `save_colors`.
pub fn preview_colors(name: &str, changes: &Changes, cx: &mut App) {
    preview(|dir| config::preview_colors(dir, name, changes), cx);
}

pub fn is_previewing(cx: &App) -> bool {
    cx.try_global::<Settings>()
        .is_some_and(|settings| settings.previews)
}

/// The file of the theme as `save_colors` would write it.
pub fn colors_text(name: &str, changes: &Changes, cx: &App) -> Result<String, String> {
    let settings = cx.try_global::<Settings>();
    let settings = settings.ok_or("The settings are not available")?;
    config::colors_text(&settings.dir, name, changes)
}

/// Returns whether it worked. If not, `problem` says why.
pub fn save_colors(name: &str, changes: &Changes, cx: &mut App) -> bool {
    let dark = is_dark(cx);
    save(|dir| config::save_colors(dir, name, changes, dark), cx)
}

/// Uses the theme in the file of another terminal from now on.
pub fn import_theme(file: &Path, cx: &mut App) -> Result<(), String> {
    let settings = cx.try_global::<Settings>();
    let settings = settings.ok_or("The settings are not available")?;
    let name = config::import_theme(file, &settings.dir)?;
    save_theme(&name, cx);
    Ok(())
}

fn preview(change: impl FnOnce(&Path) -> Result<Config, String>, cx: &mut App) {
    if !cx.has_global::<Settings>() {
        return;
    }
    let settings = cx.global_mut::<Settings>();
    settings.previews = true;
    match change(&settings.dir) {
        Ok(config) => {
            settings.config.dark = config.dark;
            settings.config.light = config.light;
            settings.config.looks = config.looks;
            settings.problem = None;
        }
        Err(problem) => settings.problem = Some(problem.into()),
    }
    apply(cx);
}

/// Goes back to what the files say.
pub fn end_preview(cx: &mut App) {
    if cx
        .try_global::<Settings>()
        .is_some_and(|settings| settings.previews)
    {
        let settings = cx.global_mut::<Settings>();
        settings.previews = false;
        let result = config::load(&settings.dir);
        update(result, cx);
    }
}

/// Returns whether it worked. If not, `problem` says why.
pub fn save_theme(name: &str, cx: &mut App) -> bool {
    let dark = is_dark(cx);
    let settings = cx.global_mut::<Settings>();
    let result = config::save_theme(&settings.dir, name, dark);
    let is_saved = result.is_ok();
    settings.previews = !is_saved;
    update(result, cx);
    is_saved
}

/// What programs write and read in sessions without their own choice.
pub fn encoding(cx: &App) -> String {
    match cx.try_global::<Settings>() {
        Some(settings) => settings.config.terminal.encoding.clone(),
        None => "UTF-8".into(),
    }
}

/// The settings for a form, with what the file has now.
pub fn all(cx: &App) -> Result<Vec<config::Setting>, String> {
    let settings = cx.try_global::<Settings>();
    config::settings(&settings.ok_or("The settings are not available")?.dir)
}

/// Without text, the default applies again.
pub fn save_setting(
    setting: &config::Setting,
    text: Option<&str>,
    cx: &mut App,
) -> Result<(), String> {
    change(cx, |dir, _, check| match text {
        Some(text) => config::save_setting(dir, setting, text, check),
        None => config::reset_setting(dir, setting, check),
    })
}

/// Adds a profile that starts as the one in use, and uses it.
pub fn add_profile(name: &str, cx: &mut App) -> Result<(), String> {
    change(cx, |dir, _, check| config::add_profile(dir, name, check))
}

/// Renames the profile in use, also where other profiles and rules name it.
pub fn rename_profile(name: &str, cx: &mut App) -> Result<(), String> {
    change(cx, |dir, _, check| config::rename_profile(dir, name, check))
}

/// Deletes the profile in use, and uses the one it inherits from.
pub fn remove_profile(cx: &mut App) -> Result<(), String> {
    change(cx, |dir, _, check| config::remove_profile(dir, check))
}

/// The entries of a list for a form, as the file has them now.
pub fn entries(list: &config::List, cx: &App) -> Result<Vec<config::Entry>, String> {
    let settings = cx.try_global::<Settings>();
    config::entries(&settings.ok_or("The settings are not available")?.dir, list)
}

/// Adds an entry without `old`, and removes it without `new`.
pub fn save_entry(
    list: &config::List,
    old: Option<(usize, &config::Entry)>,
    new: Option<&config::Entry>,
    cx: &mut App,
) -> Result<(), String> {
    change(cx, |dir, _, check| {
        config::save_entry(dir, list, old, new, check)
    })
}

/// The default key bindings, and then those of the user.
pub fn key_bindings(cx: &App) -> Option<Vec<config::KeyBinding>> {
    let settings = cx.try_global::<Settings>()?;
    Some(settings.config.keybindings.clone())
}

/// Takes out the bindings that `removes` finds by their key and action, and adds others.
pub fn save_keys(
    removes: impl Fn(&str, &str, &App) -> bool,
    adds: &[(String, String)],
    cx: &mut App,
) -> Result<(), String> {
    change(cx, |dir, cx, check| {
        config::save_keys(dir, |key, action| removes(key, action, cx), adds, check)
    })
}

type Check<'a> = &'a dyn Fn(&Config) -> Result<(), String>;

/// The error is for whoever asked, as the file and the settings in use stay as they are. The check
/// finds mistakes that only the app knows of.
fn change(
    cx: &mut App,
    change: impl FnOnce(&Path, &App, Check) -> Result<Config, String>,
) -> Result<(), String> {
    let settings = cx.try_global::<Settings>();
    let dir = &settings.ok_or("The settings are not available")?.dir;
    let check = |config: &Config| {
        quick::parse_hotkey(&config.quick_terminal.hotkey)?;
        keymap::load(&config.keybindings, cx).map(|_| ())
    };
    let config = change(dir, cx, &check)?;
    update(Ok(config), cx);
    Ok(())
}

/// Returns whether it worked. If not, `problem` says why.
pub fn save_encoding(name: &str, cx: &mut App) -> bool {
    save(|dir| config::save_encoding(dir, name), cx)
}

/// Returns whether it worked. If not, `problem` says why.
pub fn save_font_size(size: f32, cx: &mut App) -> bool {
    save(|dir| config::save_font_size(dir, size), cx)
}

fn save(change: impl FnOnce(&Path) -> Result<Config, String>, cx: &mut App) -> bool {
    let Some(settings) = cx.try_global::<Settings>() else {
        return false;
    };
    let result = change(&settings.dir);
    let is_saved = result.is_ok();
    update(result, cx);
    is_saved
}

/// Puts the host in the place of the one named `replaced`, if the settings have that.
pub fn save_host(host: &Host, replaced: Option<&str>, cx: &mut App) -> Result<(), String> {
    change_hosts(|dir| config::save_host(dir, host, replaced), cx)
}

pub fn remove_host(name: &str, cx: &mut App) -> Result<(), String> {
    change_hosts(|dir| config::remove_host(dir, name), cx)
}

/// The error is for whoever asked, as the settings in use stay as they are.
fn change_hosts(
    change: impl FnOnce(&Path) -> Result<Config, String>,
    cx: &mut App,
) -> Result<(), String> {
    let Some(settings) = cx.try_global::<Settings>() else {
        return Err("The settings are not available".into());
    };
    let config = change(&settings.dir)?;
    update(Ok(config), cx);
    Ok(())
}

/// Whether the settings have the host, and not only `~/.ssh/config`.
pub fn has_host(name: &str, cx: &App) -> bool {
    cx.try_global::<Settings>()
        .is_some_and(|settings| settings.config.hosts.iter().any(|host| host.name == name))
}

/// Saves the theme that is `step` places after the one in use, passing over any with a mistake.
pub fn cycle_theme(step: isize, cx: &mut App) {
    let (names, current) = themes(cx);
    let mut index = names.iter().position(|name| *name == current).unwrap_or(0);
    for _ in 1..names.len() {
        let next = index.checked_add_signed(step);
        index = next.unwrap_or(names.len() - 1) % names.len();
        if save_theme(&names[index], cx) {
            return;
        }
    }
}

/// Opens the file in the user's editor. Creates it if there is none.
pub fn open(cx: &mut App) {
    let Some(settings) = cx.try_global::<Settings>() else {
        return;
    };
    let path = settings.dir.join(config::FILE);
    match fs::File::create_new(&path) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            let problem = format!("{}: {error}", config::FILE);
            cx.global_mut::<Settings>().problem = Some(problem.into());
        }
        _ => open_text(path, cx),
    }
}

/// Without an app for TOML files, macOS would not open one, so this asks for the text editor.
#[cfg(all(target_os = "macos", not(test)))]
pub fn open_text(path: PathBuf, cx: &App) {
    let opening = async move {
        let status = std::process::Command::new("open")
            .arg("-t")
            .arg(&path)
            .status();
        if !status.as_ref().is_ok_and(|status| status.success()) {
            eprintln!("cannot open {}: {status:?}", path.display());
        }
    };
    cx.background_executor().spawn(opening).detach();
}

#[cfg(any(not(target_os = "macos"), test))]
pub fn open_text(path: PathBuf, cx: &App) {
    cx.open_with_system(&path);
}

/// Call when the system switches between dark and light.
pub fn apply(cx: &mut App) {
    if !cx.has_global::<Settings>() {
        return;
    }
    let dark = is_dark(cx);
    let config = &cx.global_mut::<Settings>().config;
    let appearance = if dark { &config.dark } else { &config.light };
    terminal_view::set_appearance(appearance.clone(), cx);
    crate::file_view::apply_theme(cx);
}

fn is_dark(cx: &App) -> bool {
    matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// How a pane looks under the rules in the settings.
pub fn look(focused: bool, program: &Program, cx: &App) -> Appearance {
    let Some(settings) = cx.try_global::<Settings>() else {
        return Appearance::clone(&terminal_view::appearance(cx));
    };
    settings.config.looks.appearance(&Conditions {
        dark: is_dark(cx),
        focused: Some(focused),
        process: &program.name,
        cwd: program.cwd.as_deref(),
        host: program.host.as_deref(),
        host_tags: host_tags(program, cx),
    })
}

/// What the settings have about the host that a pane was opened for.
fn host<'a>(program: &Program, cx: &'a App) -> Option<&'a Host> {
    let name = program.host.as_ref()?;
    let hosts = &cx.try_global::<Settings>()?.config.hosts;
    hosts.iter().find(|host| host.name == *name)
}

pub fn host_tags<'a>(program: &Program, cx: &'a App) -> &'a [String] {
    host(program, cx).map_or(&[], |host| &host.tags)
}

pub fn is_dangerous(program: &Program, cx: &App) -> bool {
    host(program, cx).is_some_and(|host| host.danger)
}

pub fn acp_agents(cx: &App) -> &[config::AcpAgent] {
    cx.try_global::<Settings>()
        .map_or(&[], |settings| &settings.config.acp_agents)
}

pub fn snippets(cx: &App) -> &[config::Snippet] {
    cx.try_global::<Settings>()
        .map_or(&[], |settings| &settings.config.snippets)
}

/// The hosts to connect to, with those that `ssh` knows now. The ones used last come first.
pub fn hosts(cx: &App) -> Vec<Host> {
    let settings = cx.try_global::<Settings>();
    let hosts = settings.map(|settings| config::all_hosts(&settings.config.hosts));
    let mut hosts = hosts.unwrap_or_default();
    crate::recent::sort(&mut hosts, cx);
    hosts
}

pub fn notifications(cx: &App) -> config::Notifications {
    cx.try_global::<Settings>()
        .map(|settings| settings.config.notifications.clone())
        .unwrap_or_default()
}

/// Whether the sessions go on without the app.
pub fn keeps_sessions(cx: &App) -> bool {
    crate::remote::is_remote(cx)
        || cx
            .try_global::<Settings>()
            .is_some_and(|settings| settings.config.mux.keep_alive)
}

pub fn mcp(cx: &App) -> config::Mcp {
    cx.try_global::<Settings>()
        .map(|settings| settings.config.mcp)
        .unwrap_or_default()
}

pub fn quick_terminal(cx: &App) -> config::QuickTerminal {
    cx.try_global::<Settings>()
        .map(|settings| settings.config.quick_terminal.clone())
        .unwrap_or_default()
}

pub fn updates(cx: &App) -> config::Update {
    cx.try_global::<Settings>()
        .map(|settings| settings.config.update.clone())
        .unwrap_or_default()
}

pub fn teleport(cx: &App) -> config::Teleport {
    cx.try_global::<Settings>()
        .map(|settings| settings.config.teleport.clone())
        .unwrap_or_default()
}

/// What is wrong with the settings, until it is fixed.
pub fn problem(cx: &App) -> Option<SharedString> {
    cx.try_global::<Settings>()?.problem.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Keystroke, TestAppContext};
    use std::{cell::Cell, rc::Rc, thread, time::Instant};

    fn wait_until(cx: &mut TestAppContext, what: &str, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !cx.update(|cx| done(cx)) {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(10));
            cx.executor().advance_clock(SETTLE);
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn changes_apply_and_mistakes_keep_the_last_settings(cx: &mut TestAppContext) {
        // The watcher reports from another thread.
        cx.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("nt-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let scrollback = Rc::new(Cell::new(0));
        let configured = scrollback.clone();
        cx.update(|cx| {
            terminal_view::init(cx);
            keymap::init(cx);
            let configure =
                move |config: &config::Config| configured.set(config.terminal.scrollback);
            init(dir.clone(), configure, cx);
        });
        assert_eq!(scrollback.get(), 10_000);
        let size = |cx: &App| terminal_view::appearance(cx).font.size;
        let cursor = |cx: &App| terminal_view::appearance(cx).colors.cursor;
        assert_eq!(cx.update(|cx| size(cx)), 13.);

        let config = dir.join("config.toml");
        let sized =
            |size| format!("[appearance]\ntheme = \"mine\"\nprofiles.default.font.size = {size}\n");
        fs::create_dir(dir.join("themes")).unwrap();
        let theme = dir.join("themes/mine.toml");
        fs::write(&theme, "terminal.cursor = \"#000001\"").unwrap();
        fs::write(&config, sized("20")).unwrap();
        wait_until(cx, "the settings did not apply", |cx| {
            size(cx) == 20. && cursor(cx) == 1 && problem(cx).is_none()
        });
        fs::write(&config, sized("\"big\"")).unwrap();
        wait_until(cx, "the mistake was not reported", |cx| {
            problem(cx).is_some_and(|problem| problem.contains("line 3"))
        });
        assert_eq!(cx.update(|cx| size(cx)), 20.);
        fs::write(&config, sized("9")).unwrap();
        wait_until(cx, "the fix did not apply", |cx| {
            size(cx) == 9. && problem(cx).is_none()
        });
        fs::write(&theme, "terminal.cursor = \"#000002\"").unwrap();
        wait_until(cx, "the theme did not apply", |cx| cursor(cx) == 2);

        let f5 = |cx: &App| {
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let (found, _) = keymap.bindings_for_input(&[Keystroke::parse("f5").unwrap()], &[]);
            found.first().map(|binding| binding.action().name())
        };
        let bound = |action| format!("[[keybindings]]\nkey = \"f5\"\naction = \"{action}\"\n");
        fs::write(&config, bound("tab::new")).unwrap();
        wait_until(cx, "the key did not apply", |cx| {
            f5(cx) == Some("workspace::NewTab")
        });
        fs::write(&config, bound("tab::old")).unwrap();
        wait_until(cx, "the unknown action was not reported", |cx| {
            problem(cx).is_some_and(|problem| problem.contains("tab::old"))
        });
        assert_eq!(cx.update(|cx| f5(cx)), Some("workspace::NewTab"));
        fs::write(&config, "terminal.scrollback = 5").unwrap();
        wait_until(cx, "the scrollback did not apply", |_| {
            scrollback.get() == 5
        });
        fs::write(&config, "terminal.scrollback = -5").unwrap();
        wait_until(cx, "the bad scrollback was not reported", |cx| {
            problem(cx).is_some()
        });
        assert_eq!(scrollback.get(), 5);
        fs::write(&config, "").unwrap();
        wait_until(cx, "the key is still bound", |cx| {
            f5(cx).is_none() && problem(cx).is_none()
        });
        fs::remove_dir_all(&dir).unwrap();
    }
}
