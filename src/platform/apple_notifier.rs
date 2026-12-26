//! macOS notifications posted as Allele itself (DEV-1191).
//!
//! `osascript -e 'display notification'` is credited to Script Editor: its
//! icon, and its window on a click. `UNUserNotificationCenter` credits the
//! app bundle that calls it and hands clicks back to a delegate.
//!
//! It needs a bundle. Outside one (`cargo test`, a bare `target/debug/Allele`)
//! `currentNotificationCenter` raises an Objective-C exception, which would
//! take the process down, so every entry point goes through [`center`].

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_foundation::{ns_string, NSBundle, NSDictionary, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSettings,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use super::{Notification, NotificationClick, NotificationPermission};

/// The `userInfo` key holding [`Notification::target`].
const TARGET_KEY: &str = "allele.target";

struct Ivars {
    on_click: NotificationClick,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Delegate` does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "AlleleNotificationDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        /// Without this macOS shows nothing while Allele is in front, and the
        /// session that needs you may well be another one.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            done.call((
                UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,
            ));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            // SAFETY: a constant string exported by the framework.
            let clicked = unsafe { UNNotificationDefaultActionIdentifier };
            if &*response.actionIdentifier() == clicked {
                let info = response.notification().request().content().userInfo();
                let target = info
                    .objectForKey(&NSString::from_str(TARGET_KEY))
                    .and_then(|v| v.downcast::<NSString>().ok());
                match target {
                    Some(target) => (self.ivars().on_click)(target.to_string()),
                    None => tracing::warn!("notification clicked, but it names no target"),
                }
            }
            done.call(());
        }
    }
);

impl Delegate {
    fn new(on_click: NotificationClick) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { on_click });
        // SAFETY: NSObject's `init` has this signature.
        unsafe { msg_send![super(this), init] }
    }
}

/// The notification center, or `None` when this process is not running from
/// an app bundle.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    NSBundle::mainBundle().bundleIdentifier()?;
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

/// The one permission request that may be open, and what waits on it.
///
/// While macOS's prompt is on screen it refuses every further request with
/// "not allowed", which reads exactly like the user saying no. So there is
/// only ever one, and notifications raised meanwhile are held for its answer.
#[derive(Default)]
struct Asking(Mutex<Option<Vec<Notification>>>);

impl Asking {
    fn lock(&self) -> MutexGuard<'_, Option<Vec<Notification>>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Hold `n` for the answer. True if the caller is to ask, false if a
    /// request is already open.
    fn hold(&self, n: Option<Notification>) -> bool {
        let mut open = self.lock();
        let ask = open.is_none();
        let held = open.get_or_insert_with(Vec::new);
        if let Some(n) = n {
            // The prompt can sit unanswered for hours. Only a session's
            // latest news is still true by then.
            held.retain(|h| h.thread != n.thread);
            held.push(n);
        }
        ask
    }

    /// The request was answered: what was waiting on it.
    fn answered(&self) -> Vec<Notification> {
        self.lock().take().unwrap_or_default()
    }
}

pub(crate) struct AppleNotifier {
    /// A [`NotificationPermission`], written from the center's own threads.
    permission: Arc<AtomicU8>,
    asking: Arc<Asking>,
    /// Whether "not in a bundle" has been logged.
    warned: AtomicBool,
}

impl Default for AppleNotifier {
    fn default() -> Self {
        Self {
            permission: Arc::new(AtomicU8::new(NotificationPermission::Unknown as u8)),
            asking: Arc::default(),
            warned: AtomicBool::new(false),
        }
    }
}

impl AppleNotifier {
    fn center_or_warn(&self) -> Option<Retained<UNUserNotificationCenter>> {
        let center = center();
        if center.is_none() {
            self.permission
                .store(NotificationPermission::Unavailable as u8, Ordering::Relaxed);
            if !self.warned.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "notifications are off: Allele is not running from an app bundle \
                     (build one with script/bundle-mac.sh)"
                );
            }
        }
        center
    }

    /// Ask for permission, then post `n` if it is granted. macOS shows its
    /// prompt the first time only, and afterwards answers at once from what
    /// the user chose.
    fn authorize(&self, center: &UNUserNotificationCenter, n: Option<Notification>) {
        if !self.asking.hold(n) {
            return;
        }
        let asking = self.asking.clone();
        let permission = self.permission.clone();
        let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: null, or an NSError that lives for this call.
            if let Some(error) = unsafe { error.as_ref() } {
                tracing::warn!("notification permission: {}", error.localizedDescription());
            }
            let answer = if granted.as_bool() {
                NotificationPermission::Allowed
            } else {
                NotificationPermission::Denied
            };
            let before = permission.swap(answer as u8, Ordering::Relaxed);
            let held = asking.answered();
            if granted.as_bool() {
                held.iter().for_each(add);
            } else if before != answer as u8 {
                tracing::warn!("macOS is not allowing Allele's notifications");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &block,
        );
    }
}

impl super::Notifier for AppleNotifier {
    fn start(&self, on_click: NotificationClick) {
        let Some(center) = self.center_or_warn() else {
            return;
        };
        let delegate = Delegate::new(on_click);
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center holds its delegate weakly; this one lives as long as the
        // process. `start` runs once.
        let _ = Retained::into_raw(delegate);
    }

    fn request_permission(&self) {
        if let Some(center) = self.center_or_warn() {
            self.authorize(&center, None);
        }
    }

    fn refresh_permission(&self) {
        let Some(center) = self.center_or_warn() else {
            return;
        };
        let permission = self.permission.clone();
        let block = RcBlock::new(move |settings: std::ptr::NonNull<UNNotificationSettings>| {
            // SAFETY: the center passes a live settings object.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            let now = match status {
                UNAuthorizationStatus::NotDetermined => NotificationPermission::Unknown,
                UNAuthorizationStatus::Denied => NotificationPermission::Denied,
                _ => NotificationPermission::Allowed,
            };
            permission.store(now as u8, Ordering::Relaxed);
        });
        center.getNotificationSettingsWithCompletionHandler(&block);
    }

    fn permission(&self) -> NotificationPermission {
        NotificationPermission::from_u8(self.permission.load(Ordering::Relaxed))
    }

    fn post(&self, n: Notification) {
        let Some(center) = self.center_or_warn() else {
            return;
        };
        self.authorize(&center, Some(n));
    }
}

/// Hand one notification to macOS. Runs on whichever thread the center
/// answered the permission request on; the center is thread-safe.
fn add(n: &Notification) {
    let Some(center) = center() else { return };
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&n.title));
    content.setSubtitle(&NSString::from_str(&n.subtitle));
    content.setBody(&NSString::from_str(&n.body));
    // One stack per session in Notification Center.
    content.setThreadIdentifier(&NSString::from_str(&n.thread));
    let info = NSDictionary::<NSString, NSString>::from_slices(
        &[ns_string!("allele.target")],
        &[&*NSString::from_str(&n.target)],
    );
    // SAFETY: a dictionary of strings to strings is a property list, which is
    // all `userInfo` asks for.
    unsafe { content.setUserInfo(info.cast_unchecked()) };

    // A fresh identifier each time: reusing one replaces the delivered
    // notification, which can lose the banner for the newer event.
    let id = NSString::from_str(&uuid::Uuid::new_v4().to_string());
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    let failed = RcBlock::new(|error: *mut NSError| {
        // SAFETY: null, or an NSError that lives for this call.
        if let Some(error) = unsafe { error.as_ref() } {
            tracing::warn!(
                "macOS refused a notification: {}",
                error.localizedDescription()
            );
        }
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&failed));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Notifier;

    fn note(thread: &str, body: &str) -> Notification {
        Notification {
            title: "t".into(),
            subtitle: "s".into(),
            body: body.into(),
            thread: thread.into(),
            target: "{}".into(),
        }
    }

    #[test]
    fn while_the_prompt_is_open_notifications_wait_and_nobody_asks_again() {
        let asking = Asking::default();
        assert!(asking.hold(None), "the first caller asks");
        assert!(!asking.hold(Some(note("a", "needs permission"))));
        assert!(!asking.hold(Some(note("b", "reply ready"))));
        assert!(!asking.hold(Some(note("a", "reply ready"))));

        // Each session's latest, in the order it happened.
        assert_eq!(
            asking.answered(),
            [note("b", "reply ready"), note("a", "reply ready")]
        );
        assert!(asking.hold(Some(note("a", "later"))), "answered: ask anew");
        assert_eq!(asking.answered(), [note("a", "later")]);
    }

    /// `cargo test` runs outside any bundle, where asking for the center
    /// raises an exception that would end the process.
    #[test]
    fn outside_an_app_bundle_nothing_is_posted_and_nothing_crashes() {
        let notifier = AppleNotifier::default();
        notifier.start(Box::new(|_| {}));
        notifier.request_permission();
        notifier.refresh_permission();
        notifier.post(note("x", "b"));
        assert_eq!(notifier.permission(), NotificationPermission::Unavailable);
    }
}
