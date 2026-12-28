//! Asks for a private key with the file dialog of the system.
//!
//! The one of GPUI neither starts in `~/.ssh` nor shows hidden files, and that folder is hidden.

use gpui::AsyncApp;
use std::path::PathBuf;

/// `None` when the user cancels.
#[cfg(all(target_os = "macos", not(test)))]
pub async fn choose(_: &mut AsyncApp) -> Result<Option<PathBuf>, String> {
    use block2::RcBlock;
    use futures::channel::oneshot;
    use objc2::{class, msg_send, rc::Retained};
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSString, NSURL};
    use std::cell::Cell;

    let (sender, chosen) = oneshot::channel();
    {
        // SAFETY: this runs on the main thread. Unlike the binding says, the method can return null.
        let panel: Option<Retained<NSOpenPanel>> =
            unsafe { msg_send![class!(NSOpenPanel), openPanel] };
        let panel = panel.ok_or("macOS could not open the file dialog")?;
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setShowsHiddenFiles(true);
        panel.setPrompt(Some(&NSString::from_str("Choose")));
        let folder = folder().and_then(NSURL::from_directory_path);
        panel.setDirectoryURL(folder.as_deref());
        let sender = Cell::new(Some(sender));
        let shown = panel.clone();
        let done = RcBlock::new(move |response: NSModalResponse| {
            let is_chosen = response == NSModalResponseOK;
            let url = is_chosen.then(|| shown.URL()).flatten();
            if let Some(sender) = sender.take() {
                let _ = sender.send(url.and_then(|url| url.to_file_path()));
            }
        });
        panel.beginWithCompletionHandler(&done);
    }
    Ok(chosen.await.unwrap_or_default())
}

/// `None` when the user cancels.
#[cfg(not(any(target_os = "macos", windows, test)))]
pub async fn choose(_: &mut AsyncApp) -> Result<Option<PathBuf>, String> {
    use ashpd::desktop::{ResponseError, file_chooser::OpenFileRequest};
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let chosen = async {
        OpenFileRequest::default()
            .title("Private Key")
            .accept_label("Choose")
            .modal(true)
            .current_folder::<PathBuf>(folder())?
            .send()
            .await?
            .response()
    }
    .await;
    match chosen {
        Ok(chosen) => Ok(chosen.uris().first().and_then(|uri| {
            let path = uri.as_str().strip_prefix("file://")?;
            let path = percent_encoding::percent_decode_str(path).collect();
            Some(OsString::from_vec(path).into())
        })),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
        Err(error) => Err(format!("The desktop could not open a file dialog: {error}")),
    }
}

/// `None` when the user cancels. Windows hides no files for the dot in their name.
#[cfg(any(windows, test))]
pub async fn choose(cx: &mut AsyncApp) -> Result<Option<PathBuf>, String> {
    let chosen = cx.update(|cx| {
        cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        })
    });
    match chosen.await {
        Ok(Ok(files)) => Ok(files.and_then(|files| files.into_iter().next())),
        Ok(Err(error)) => Err(format!("Could not open the file dialog: {error}")),
        Err(_) => Ok(None),
    }
}

/// Where keys usually are.
#[cfg(not(any(windows, test)))]
fn folder() -> Option<PathBuf> {
    let home = std::env::home_dir()?;
    let keys = home.join(".ssh");
    Some(if keys.is_dir() { keys } else { home })
}
