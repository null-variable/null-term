use super::send;
use crate::notifications::{APP_ID, reveal};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Global};
use ipc::Client;
use mux_protocol::PaneId;
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::{IPropertyValue, TypedEventHandler},
    UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager},
    core::{HSTRING, IInspectable, Interface, Ref, Result, h},
};

const REPLY: &str = "reply";
const TEXT: &str = "text";

struct Toast {
    tag: String,
    title: String,
    body: String,
}

/// The tag of the notification, and the text unless the user clicked on the notification itself.
type Response = (String, Option<String>);

struct Toasts(mpsc::UnboundedSender<Toast>);

impl Global for Toasts {}

pub fn init(client: Arc<Client>, cx: &mut App) {
    // Tests look at what GPUI shows.
    if cfg!(test) {
        return;
    }
    let (toasts, mut wanted) = mpsc::unbounded::<Toast>();
    let (sender, mut responses) = mpsc::unbounded::<Response>();
    cx.set_global(Toasts(toasts));
    // Not on the main thread, where waiting for Windows runs the window procedure.
    let posting = async move {
        // Windows reports no response for a toast that was dropped.
        let mut shown = HashMap::new();
        while let Some(toast) = wanted.next().await {
            match post(&toast, sender.clone()) {
                Ok(posted) => {
                    shown.insert(toast.tag, posted);
                }
                Err(error) => eprintln!("could not show a notification: {error}"),
            }
        }
    };
    cx.background_executor().spawn(posting).detach();
    cx.spawn(async move |cx| {
        while let Some((tag, text)) = responses.next().await {
            match text {
                Some(text) => send(&client, tag, text, cx).await,
                None => {
                    if let Ok(pane) = tag.parse::<PaneId>() {
                        cx.update(|cx| reveal(pane, cx));
                    }
                }
            }
        }
    })
    .detach();
}

/// Returns false if replies cannot arrive, so that GPUI has to show the notification.
pub fn show(tag: &str, title: &str, body: &str, cx: &App) -> bool {
    let Some(Toasts(toasts)) = cx.try_global() else {
        return false;
    };
    let [tag, title, body] = [tag, title, body].map(str::to_owned);
    toasts.unbounded_send(Toast { tag, title, body }).is_ok()
}

fn post(toast: &Toast, responses: mpsc::UnboundedSender<Response>) -> Result<ToastNotification> {
    // GPUI does the same, but only once it shows a notification itself.
    let named = windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))
        .and_then(|key| key.set_string("DisplayName", "null-term"));
    if let Err(error) = named {
        eprintln!("could not register the app for notifications: {error}");
    }

    let posted = ToastNotification::CreateToastNotification(&document(&toast.title, &toast.body)?)?;
    posted.SetTag(&system_tag(&toast.tag))?;
    let tag = toast.tag.clone();
    posted.Activated(&TypedEventHandler::new(
        move |_, response: Ref<IInspectable>| {
            let text = response.as_ref().and_then(|response| typed(response).ok());
            let _ = responses.unbounded_send((tag.clone(), text));
            Ok(())
        },
    ))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&posted)?;
    Ok(posted)
}

/// What the user typed. An error if they did not press the button.
fn typed(response: &IInspectable) -> Result<String> {
    let response: ToastActivatedEventArgs = response.cast()?;
    if response.Arguments()? != REPLY {
        return Err(windows::core::Error::empty());
    }
    let text = response.UserInput()?.Lookup(&HSTRING::from(TEXT))?;
    Ok(text.cast::<IPropertyValue>()?.GetString()?.to_string())
}

/// As GPUI makes it, so that its notifications and these replace each other.
fn system_tag(tag: &str) -> HSTRING {
    let mut hasher = DefaultHasher::new();
    tag.hash(&mut hasher);
    format!("{:016x}", hasher.finish()).into()
}

fn document(title: &str, body: &str) -> Result<XmlDocument> {
    let document = XmlDocument::new()?;
    let element = |name: &str, attributes: &[(&str, &str)]| {
        let element = document.CreateElement(&name.into())?;
        for (name, value) in attributes {
            element.SetAttribute(&(*name).into(), &(*value).into())?;
        }
        Result::Ok(element)
    };
    let toast = element("toast", &[])?;
    document.AppendChild(&toast)?;

    let visual = element("visual", &[])?;
    toast.AppendChild(&visual)?;
    let binding = element("binding", &[("template", "ToastGeneric")])?;
    visual.AppendChild(&binding)?;
    for line in [title, body] {
        let text = element("text", &[])?;
        text.SetInnerText(&line.into())?;
        binding.AppendChild(&text)?;
    }

    let actions = element("actions", &[])?;
    toast.AppendChild(&actions)?;
    actions.AppendChild(&element(
        "input",
        &[
            ("id", TEXT),
            ("type", "text"),
            ("placeHolderContent", "Message to the agent"),
        ],
    )?)?;
    actions.AppendChild(&element(
        "action",
        &[
            ("content", "Reply"),
            ("arguments", REPLY),
            // Puts the button next to the field, where Enter presses it.
            ("hint-inputId", TEXT),
        ],
    )?)?;

    let audio = element("audio", &[])?;
    audio.SetAttribute(h!("silent"), h!("true"))?;
    toast.AppendChild(&audio)?;
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toast_has_a_field_for_the_reply() {
        let xml = document("Agent <1>", "Done & waiting").unwrap();
        let xml = xml.GetXml().unwrap().to_string();
        assert!(xml.contains("Agent &lt;1&gt;"), "{xml}");
        assert!(xml.contains("Done &amp; waiting"), "{xml}");
        assert!(xml.contains(r#"<input id="text" type="text""#), "{xml}");
        assert!(xml.contains(r#"hint-inputId="text""#), "{xml}");
    }

    #[test]
    fn a_toast_replaces_that_of_gpui() {
        let mut hasher = DefaultHasher::new();
        gpui::SharedString::from("7").hash(&mut hasher);
        assert_eq!(system_tag("7"), format!("{:016x}", hasher.finish()));
    }
}
