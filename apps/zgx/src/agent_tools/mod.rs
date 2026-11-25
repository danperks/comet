//! The desktop half of the fork's agent tools: what an agent's call needs
//! from the person at this Mac, or does to it. The engine's half is
//! crates/engine/src/agent_rpc.rs; the GPUI app's was crates/ui's
//! `secure_input`, `agent_sleep`, `computer_use`, `agent_open_url` and
//! `agent_notify` (docs/forge-desktop-port.md, port group 2).
//!
//!   secure_input   a secret asked for, typed here, sent straight to the
//!                  chat's host and never shown to the model
//!   sleep          a chat asleep until its wake-up time: when it wakes,
//!                  and Wake now
//!   computer_use   an agent asking to control this Mac: approved in a
//!                  window of its own, denied or revoked from the chat
//!   open_url       a page an agent asks to show: opened once, in the
//!                  chat's browser tab or the system browser
//!   notify_user    an agent's ping: a banner that opens its chat, from
//!                  this device's agents and relayed from the others'
//!
//! Each tool is a module here with its header as its contract, a wrapper in
//! ui/account/agent_tools.luau, and its part of a chat's tray
//! (ui/screens/chat/tools). Their shared states and actions are named
//! `fork.…`.
//!
//!   action `fork.agent_tools.follow`    ({ device ids }) the other devices
//!                  whose engines hold something for this window: the open
//!                  chat's host, and hosts running a turn ([`follow`])
//!   function `fork.agent_tools.fresh`   (key) → whether this is the first
//!                  time `key` (a request's id) is asked about, in any
//!                  window, a reload included: a request is announced once
//!   action `fork.agent_tools.announce`  ({ title, body, chat? }) a banner
//!                  for a request that waits on the person, unless Settings →
//!                  Notifications has banners off

pub mod computer_use;
pub mod follow;
pub mod notify_user;
pub mod open_url;
pub mod secure_input;
pub mod sleep;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;

use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Shared, Value};

use crate::auth::text;

thread_local! {
    /// How many windows have installed: each one's own number.
    static WINDOWS: Cell<u64> = const { Cell::new(0) };
    /// The requests already announced, by id.
    static ANNOUNCED: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    let window = WINDOWS.with(|next| next.replace(next.get() + 1));
    host.action("fork.agent_tools.follow", move |hosts| {
        follow::set_hosts(window, hosts.list().iter().map(text).filter(|id| !id.is_empty()).collect());
    });
    host.function("fork.agent_tools.fresh", |key| {
        let key = text(&key);
        Value::Bool(!key.is_empty() && ANNOUNCED.with(|announced| announced.borrow_mut().insert(key)))
    });
    // The agent is held up until the person answers, so it's said even while
    // Zeron is in front (as the GPUI app's `announce` did): only the banners'
    // own switch mutes it.
    host.action("fork.agent_tools.announce", |args| {
        let Some(title) = field(&args, "title") else { return };
        let body = field(&args, "body").unwrap_or_default();
        banner(&title, &body, field(&args, "chat").as_deref());
    });
    secure_input::install(host);
    sleep::install(host);
    computer_use::install(cx, host);
    open_url::install(host);
    notify_user::install(host);
}

/// A desktop banner, a click on it opening `chat` (src/links.rs takes the
/// click), unless Settings → Notifications has banners off.
pub(crate) fn banner(title: &str, body: &str, chat: Option<&str>) {
    if crate::settings::desktop_banners() {
        zeron_notify::post(title, body, chat);
    }
}

/// One value, shown to every window's scripts under a shared name.
pub(crate) struct Published {
    name: &'static str,
    windows: RefCell<Vec<Shared>>,
    last: RefCell<Value>,
}

impl Published {
    pub(crate) fn new(name: &'static str, initial: Value) -> Self {
        Self { name, windows: RefCell::default(), last: RefCell::new(initial) }
    }

    /// `host`'s window shows it too. True for the first window: where what
    /// feeds it starts.
    pub(crate) fn install(&self, host: &ScriptHost) -> bool {
        let shared = host.shared(self.name, self.last.borrow().clone());
        let mut windows = self.windows.borrow_mut();
        windows.push(shared);
        windows.len() == 1
    }

    pub(crate) fn set(&self, value: Value) {
        *self.last.borrow_mut() = value.clone();
        for shared in self.windows.borrow().iter() {
            shared.set(value.clone());
        }
    }

    #[cfg(test)]
    pub(crate) fn last(&self) -> Value {
        self.last.borrow().clone()
    }
}

/// A list for the scripts.
pub(crate) fn list(items: impl IntoIterator<Item = Value>) -> Value {
    Value::List(items.into_iter().collect::<Vec<_>>().into())
}

/// `host` as a call's `targetDeviceId` (none: this device's own engine).
pub(crate) fn addressed(mut params: serde_json::Map<String, serde_json::Value>, host: Option<&str>) -> serde_json::Value {
    if let Some(host) = host.filter(|host| !host.is_empty()) {
        params.insert("targetDeviceId".into(), host.into());
    }
    serde_json::Value::Object(params)
}

/// A text field of an action's argument; none when it's missing or empty.
pub(crate) fn field(args: &Value, key: &str) -> Option<String> {
    args.field(key).map(text).filter(|value| !value.is_empty())
}
