//! Runs the WhatsApp connector once against this Mac's WhatsApp for Mac data,
//! into a store in memory, and prints counts only: no names, numbers or text.
//!
//!     cargo run -p birdsong-local --example whatsapp_probe

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use birdsong_core::{Account, AccountKind, Context, Store};
use birdsong_local::whatsapp;

#[tokio::main]
async fn main() {
    let dir = whatsapp::container();
    if let Some(problem) = whatsapp::access_error(&dir) {
        println!("no access: {problem}");
        return;
    }
    let account = Account { id: "whatsapp".into(), kind: AccountKind::Matrix, label: "WhatsApp".into(), self_handle: "me".into(), color_hex: "#25D366".into() };
    let store = Arc::new(Store::in_memory().unwrap());
    store.upsert_account(&account).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = Context::new(store.clone(), &account, tx);

    let db = whatsapp::open(&dir.join("ChatStorage.sqlite")).unwrap();
    let contacts = whatsapp::open(&dir.join("ContactsV2.sqlite")).ok();
    let people = whatsapp::people(contacts.as_ref(), &db);
    let chats = whatsapp::chats(&db, &people, 80).unwrap();

    let started = std::time::Instant::now();
    let connector = whatsapp::WhatsAppConnector::new(account);
    let delivered = connector.probe(&ctx).await.unwrap();
    println!("first pass: {delivered} messages in {:?}", started.elapsed());
    println!("chats: {} ({} direct, {} groups)", chats.len(),
        chats.iter().filter(|c| c.kind == whatsapp::ChatKind::Direct).count(),
        chats.iter().filter(|c| c.kind == whatsapp::ChatKind::Group).count());
    let generic = chats.iter().filter(|c| c.title == "WhatsApp" || c.title == "WhatsApp group").count();
    let numeric = chats.iter().filter(|c| c.title.starts_with('+')).count();
    println!("titles: {} named, {} only a phone number, {} with no name", chats.len() - generic - numeric, numeric, generic);
    let sendable = chats.iter().filter(|c| c.kind == whatsapp::ChatKind::Direct && people.phone(&c.jid).is_some()).count();
    let direct = chats.iter().filter(|c| c.kind == whatsapp::ChatKind::Direct).count();
    println!("direct chats that open with the text typed in: {sendable} of {direct} (the rest use the clipboard)");
    println!("unread: WhatsApp says {}, Birdsong has {}", chats.iter().map(|c| c.unread).sum::<i64>(),
        chats.iter().filter_map(|c| store.conversation_by_external("whatsapp", &c.jid).ok().flatten()).map(|c| c.unread_count).sum::<i64>());

    let mut stored = 0;
    let mut someone = 0;
    let mut empty = 0;
    for c in &chats {
        let Some(conv) = store.conversation_by_external("whatsapp", &c.jid).unwrap() else { continue };
        let (_, msgs) = store.conversation_tail(&conv.id, 500).unwrap().unwrap();
        stored += msgs.len();
        someone += msgs.iter().filter(|m| m.sender_name == "Someone").count();
        empty += msgs.iter().filter(|m| m.body.trim().is_empty()).count();
    }
    println!("stored messages: {stored}; unknown sender: {someone}; empty body: {empty}");
    let again = connector.probe(&ctx).await.unwrap();
    println!("second pass with no change: {again} new");
}
