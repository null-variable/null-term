//! Lets the user answer an agent from its notification, which GPUI cannot offer.

use block2::{DynBlock, RcBlock};
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{App, Global, SystemNotification};
use ipc::Client;
use mux_protocol::{AgentState, Event, PaneId, Request};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNTextInputNotificationAction, UNTextInputNotificationResponse, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use std::{ptr::NonNull, sync::Arc};

const CATEGORY: &str = "agent-reply";

type Delegate = ProtocolObject<dyn UNUserNotificationCenterDelegate>;

/// Set once replies can arrive.
struct Ready;

impl Global for Ready {}

/// Call after GPUI started to listen for responses, as it gets all but the replies.
pub fn init(client: Arc<Client>, cx: &mut App) {
    // The notification center aborts outside of an app bundle.
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let Some(gpui) = center.delegate() else {
        return;
    };
    let (sender, mut replies) = mpsc::unbounded();
    let delegate = ReplyDelegate::new(gpui, sender);
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    cx.set_global(Ready);
    cx.spawn(async move |cx| {
        // The center does not keep it alive.
        let _delegate = delegate;
        while let Some((tag, text)) = replies.next().await {
            let Ok(pane) = tag.parse::<PaneId>() else {
                continue;
            };
            let (done, result) = oneshot::channel();
            client.request(Request::ReplyToAgent { pane, text }, move |result| {
                let _ = done.send(result);
            });
            let error = match result.await {
                Ok(Ok(_)) => continue,
                Ok(Err(error)) => error.to_string(),
                Err(_) => "the connection ended".into(),
            };
            cx.update(|cx| {
                cx.show_system_notification(SystemNotification {
                    tag: tag.into(),
                    title: "Your reply was not sent".into(),
                    body: error.into(),
                    actions: Vec::new(),
                });
            });
        }
    })
    .detach();
}

/// Whether the agent takes text now. An approval needs a look at the pane.
pub fn is_wanted(event: &Event) -> bool {
    let Event::AgentChanged {
        agent: Some(agent), ..
    } = event
    else {
        return false;
    };
    matches!(agent.state, AgentState::WaitingInput | AgentState::Done)
}

/// Returns false if replies cannot arrive, so that GPUI has to show the notification.
pub fn show(tag: &str, title: &str, body: &str, cx: &App) -> bool {
    if !cx.has_global::<Ready>() {
        return false;
    }
    let [tag, title, body] = [tag, title, body].map(str::to_owned);
    // The center may wait for its service.
    let posting = async move { post(tag, title, body) };
    cx.background_executor().spawn(posting).detach();
    true
}

fn post(tag: String, title: String, body: String) {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    // Only asks the user the first time.
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
        &RcBlock::new(|_, error| report(error)),
    );
    // Setting the categories replaces all of them, and GPUI has its own.
    let add = RcBlock::new(move |known: NonNull<NSSet<UNNotificationCategory>>| {
        // SAFETY: the set is valid during the call.
        let known = unsafe { known.as_ref() };
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let mut all = known.to_vec();
        if !all
            .iter()
            .any(|known| known.identifier().to_string() == CATEGORY)
        {
            all.push(category());
            center.setNotificationCategories(&NSSet::from_retained_slice(&all));
        }

        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&body));
        content.setCategoryIdentifier(&NSString::from_str(CATEGORY));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&tag),
            &content,
            None,
        );
        let done = RcBlock::new(report);
        center.addNotificationRequest_withCompletionHandler(&request, Some(&done));
    });
    center.getNotificationCategoriesWithCompletionHandler(&add);
}

fn category() -> Retained<UNNotificationCategory> {
    let text = NSString::from_str;
    let reply = UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
        &text("reply"),
        &text("Reply"),
        // Not for whoever finds the locked screen.
        UNNotificationActionOptions::AuthenticationRequired,
        &text("Send"),
        &text("Message to the agent"),
    );
    UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &text(CATEGORY),
        &NSArray::from_retained_slice(&[reply.into_super()]),
        &NSArray::new(),
        UNNotificationCategoryOptions::empty(),
    )
}

fn report(error: *mut NSError) {
    // SAFETY: an error that is there is valid during the call.
    if let Some(error) = unsafe { error.as_ref() } {
        let error = error.localizedDescription();
        eprintln!("could not show a notification: {error}");
    }
}

struct Ivars {
    gpui: Retained<Delegate>,
    /// The tag of the notification and the text.
    replies: mpsc::UnboundedSender<(String, String)>,
}

define_class!(
    // SAFETY: `NSObject` has no rules for subclasses, and `ReplyDelegate` does not implement
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    struct ReplyDelegate;

    unsafe impl NSObjectProtocol for ReplyDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for ReplyDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            let Some(reply) = response.downcast_ref::<UNTextInputNotificationResponse>() else {
                self.ivars()
                    .gpui
                    .userNotificationCenter_didReceiveNotificationResponse_withCompletionHandler(
                        center, response, done,
                    );
                return;
            };
            let tag = response.notification().request().identifier().to_string();
            let text = reply.userText().to_string();
            let _ = self.ivars().replies.unbounded_send((tag, text));
            done.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            center: &UNUserNotificationCenter,
            notification: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            self.ivars()
                .gpui
                .userNotificationCenter_willPresentNotification_withCompletionHandler(
                    center,
                    notification,
                    done,
                );
        }
    }
);

impl ReplyDelegate {
    fn new(
        gpui: Retained<Delegate>,
        replies: mpsc::UnboundedSender<(String, String)>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { gpui, replies });
        // SAFETY: this is how an `NSObject` is initialized.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_agents_that_take_text_get_replies() {
        let is_wanted = |state| {
            is_wanted(&Event::AgentChanged {
                pane: 1,
                agent: Some(mux_protocol::AgentStatus {
                    state,
                    app: None,
                    message: String::new(),
                }),
            })
        };
        assert!(is_wanted(AgentState::WaitingInput));
        assert!(is_wanted(AgentState::Done));
        assert!(!is_wanted(AgentState::WaitingApproval));
        assert!(!is_wanted(AgentState::Error));
        assert!(!super::is_wanted(&Event::Bell { pane: 1 }));
    }
}
