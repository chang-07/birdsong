use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock};

use birdsong_core::{Conversation, Message, Store, now_millis, text};
use gpui_kit::*;
use parking_lot::Mutex;

use crate::model::Model;

const RECENT_MS: i64 = 300_000;

static NOTIFIED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static BADGE: AtomicI64 = AtomicI64::new(-1);

pub struct Banner {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub thread: String,
}

pub fn install(model: &Entity<Model>, cx: &mut App) {
    if enabled() {
        platform::request_permission();
    }
    cx.observe(model, |m, cx| set_badge(m.read(cx).unread_total)).detach();
}

pub(crate) fn enabled() -> bool {
    std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_none() && platform::bundled()
}

pub fn set_badge(unread: i64) {
    if BADGE.swap(unread, Ordering::Relaxed) != unread {
        platform::badge((unread > 0).then(|| unread.to_string()).as_deref());
    }
}

pub fn app_active() -> bool {
    platform::app_active()
}

pub fn post_text(id: &str, title: &str, subtitle: &str, body: &str) {
    if !enabled() {
        return;
    }
    let body: String = body.chars().take(180).collect();
    platform::post(&Banner { id: id.into(), title: title.into(), subtitle: subtitle.into(), body, thread: "birdsong-drafts".into() });
}

pub fn banner_for(conv: &Conversation, last: &Message, now: i64) -> Option<Banner> {
    if last.outbound || last.read || conv.muted || now - last.sent_at > RECENT_MS {
        return None;
    }
    let body: String = text::plain(&last.body).chars().take(180).collect();
    Some(Banner {
        id: last.id.clone(),
        title: crate::format::sender_name(&last.sender_name),
        subtitle: conv.title.clone(),
        body,
        thread: conv.id.clone(),
    })
}

pub fn delivered(store: &Arc<Store>, ids: Vec<String>, cx: &mut App) {
    if ids.is_empty() || !enabled() {
        return;
    }
    let store = store.clone();
    let task = cx.background_executor().spawn(async move {
        let mut seen = HashSet::new();
        let now = now_millis();
        ids.into_iter()
            .filter(|id| seen.insert(id.clone()))
            .filter_map(|id| {
                let (conv, msgs) = store.conversation_tail(&id, 1).ok().flatten()?;
                banner_for(&conv, msgs.last()?, now)
            })
            .collect::<Vec<_>>()
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let banners = task.await;
        if banners.is_empty() {
            return;
        }
        cx.update(|_| {
            if platform::app_active() {
                return;
            }
            let mut notified = NOTIFIED.lock();
            // Banners are only posted for messages under RECENT_MS old, so old ids can
            // go; this keeps the set from growing for as long as the app runs.
            if notified.len() > 5_000 {
                notified.clear();
            }
            for b in banners {
                if notified.insert(b.id.clone()) {
                    platform::post(&b);
                }
            }
        });
    })
    .detach();
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::MainThreadMarker;
    use objc2::runtime::Bool;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest, UNUserNotificationCenter,
    };

    use super::Banner;

    pub fn bundled() -> bool {
        NSBundle::mainBundle().bundleIdentifier().is_some()
    }

    pub fn app_active() -> bool {
        MainThreadMarker::new().is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive())
    }

    pub fn badge(label: Option<&str>) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let tile = NSApplication::sharedApplication(mtm).dockTile();
        let label = label.map(NSString::from_str);
        tile.setBadgeLabel(label.as_deref());
    }

    pub fn request_permission() {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let done = block2::RcBlock::new(|_: Bool, _: *mut NSError| {});
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &done,
        );
    }

    pub fn post(b: &Banner) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&b.title));
        content.setSubtitle(&NSString::from_str(&b.subtitle));
        content.setBody(&NSString::from_str(&b.body));
        content.setThreadIdentifier(&NSString::from_str(&b.thread));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&b.id), &content, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::Banner;

    pub fn bundled() -> bool {
        false
    }

    pub fn app_active() -> bool {
        true
    }

    pub fn badge(_: Option<&str>) {}

    pub fn request_permission() {}

    pub fn post(_: &Banner) {}
}

#[cfg(test)]
mod tests {
    use super::{RECENT_MS, banner_for};
    use birdsong_core::{Conversation, Message};
    use birdsong_core::AccountKind;

    fn conv(muted: bool) -> Conversation {
        Conversation {
            id: "c1".into(),
            account_id: "a".into(),
            kind: AccountKind::Matrix,
            external_id: "!room".into(),
            title: "Design crit".into(),
            participants: vec![],
            last_activity: 0,
            unread_count: 1,
            archived: false,
            muted,
        }
    }

    fn msg(outbound: bool, read: bool, sent_at: i64) -> Message {
        Message {
            id: "m1".into(),
            conversation_id: "c1".into(),
            account_id: "a".into(),
            external_id: "e".into(),
            sender_name: "Mei".into(),
            sender_handle: "@mei".into(),
            sent_at,
            subject: None,
            body: "New mock is up".into(),
            outbound,
            read,
            attachments: vec![],
            html: None,
            reactions: vec![],
            receipt: Default::default(),
        }
    }

    #[test]
    fn only_fresh_unread_inbound_unmuted() {
        let now = 1_000_000_000;
        assert!(banner_for(&conv(false), &msg(false, false, now - 1_000), now).is_some());
        assert!(banner_for(&conv(true), &msg(false, false, now - 1_000), now).is_none());
        assert!(banner_for(&conv(false), &msg(true, false, now - 1_000), now).is_none());
        assert!(banner_for(&conv(false), &msg(false, true, now - 1_000), now).is_none());
        assert!(banner_for(&conv(false), &msg(false, false, now - RECENT_MS - 1), now).is_none());
        let b = banner_for(&conv(false), &msg(false, false, now), now);
        assert_eq!(b.map(|b| (b.title, b.subtitle)), Some(("Mei".into(), "Design crit".into())));
    }
}
