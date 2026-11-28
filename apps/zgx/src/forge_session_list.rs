//! Forge (session-list-sync): the sidebar's view choices (Organize, Sort,
//! the Show switches, Compact, Status dot) follow the account. A change
//! here is written to the synced registry (`SetSessionListDisplay`), and one
//! made on another device, the phone included, applies here
//! (`WatchSessionListDisplay`). The scripts keep the choices themselves
//! (`ui.persist`, so the sidebar draws the last known ones before the engine
//! is up); this is what they hear the account through and write it through
//! (ui/account/forge_session_list.luau, ui/screens/shell/forge_session_list.luau).
//!
//! What the account says, each frame, is the shared state
//! `forge.session_list`:
//!
//!   { frames, seed, display = { organization?, sort?, showProjectLabel?,
//!     showMachineLabel?, titleFirst?, statusDot?, compact?,
//!     showProjectIcon?, showHarness?, showBranch?, showPullRequest?,
//!     showActivity?, showRemoteIcon?, showSideChats? } }
//!
//! `frames` counts the frames heard (0: none yet, the account's choices
//! unknown). `display` holds only what the account has written
//! (`zeron_proto::session_list::SessionListDisplay`, its field names): a
//! choice it lacks is left as this device has it. `seed`: the account holds
//! none at all and its replica has heard from the server, so this device's
//! choices are what it starts with (the scripts answer with `set`).
//!
//!   forge.session_list.set display   this device's choices, whole: those
//!                                    the account lacks or holds otherwise
//!                                    are written (`SetSessionListDisplay`),
//!                                    and returned. Nothing before the first
//!                                    frame: until then the account's own
//!                                    are unknown, and the seed covers an
//!                                    empty account.
//!
//! A value this build can't read (a newer organization) costs only its
//! field. A template that's a preview writes nothing (plugins/preview).

use serde_json::{Value as Json, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use zeron_proto::session_list::{SessionListDisplay, methods};
use zgx_script::{ScriptHost, Shared, Value};

use crate::engine::{
    self,
    rpc::{Rpc, Watch},
};

#[derive(Default)]
struct List {
    /// Each window's copy of `forge.session_list`.
    shared: RefCell<Vec<Shared>>,
    /// What the account holds, as last heard (frames) or written (`set`);
    /// none until the first frame.
    account: RefCell<Option<SessionListDisplay>>,
    /// The last frame, as the scripts are told it.
    told: RefCell<Told>,
    watch: RefCell<Option<Watch>>,
    listening: Cell<bool>,
}

/// A frame as the scripts hear it.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Told {
    frames: u64,
    seed: bool,
    display: SessionListDisplay,
}

thread_local! {
    static LIST: Rc<List> = Rc::new(List::default());
}

pub fn install(host: &ScriptHost) {
    let l = LIST.with(Rc::clone);
    l.shared.borrow_mut().push(host.shared("forge.session_list", told_value(&l.told.borrow())));
    if !l.listening.replace(true) {
        let weak = Rc::downgrade(&l);
        engine::get().on_connect(move |rpc| {
            let Some(l) = weak.upgrade() else { return };
            l.connected(rpc);
        });
    }
    let me = l.clone();
    host.async_action("forge.session_list.set", move |arg| {
        // (A preview's saves are held: nor does it write the account's.)
        let refused = crate::plugins::preview::refuse("forge.session_list.set");
        let patch = match &refused {
            Ok(()) => display_of(&serde_json::from_str(&arg.to_json()).unwrap_or(Json::Null)).map(|local| me.write(&local)),
            Err(_) => None,
        };
        async move {
            refused?;
            let patch = patch.unwrap_or_default();
            if !patch.is_empty() {
                engine::get().call_soon(methods::SET_SESSION_LIST_DISPLAY, Json::Object(patch.to_fields())).await?;
            }
            Ok(json_value(Json::Object(patch.to_fields())))
        }
    });
}

impl List {
    fn connected(self: &Rc<Self>, rpc: &Rpc) {
        let weak = Rc::downgrade(self);
        let watch = rpc.watch(methods::WATCH_SESSION_LIST_DISPLAY, json!({}), move |item| {
            if let Some(l) = weak.upgrade() {
                l.heard(&item);
            }
        });
        *self.watch.borrow_mut() = Some(watch);
    }

    fn heard(&self, frame: &Json) {
        let told = heard(&mut self.account.borrow_mut(), frame, self.told.borrow().frames);
        *self.told.borrow_mut() = told;
        let now = told_value(&told);
        for shared in self.shared.borrow().iter() {
            shared.set(now.clone());
        }
    }

    /// This device's choices, set: what of them the account is to be told,
    /// kept as the account's from now.
    fn write(&self, local: &SessionListDisplay) -> SessionListDisplay {
        let mut account = self.account.borrow_mut();
        let patch = unpublished(local, account.as_ref());
        if let Some(account) = account.as_mut() {
            account.merge(patch);
        }
        patch
    }
}

/// A record of choices (a frame's `display`, the scripts' own), read a field
/// at a time: one this build can't parse costs only itself.
fn display_of(fields: &Json) -> Option<SessionListDisplay> {
    fields.as_object().map(SessionListDisplay::from_fields)
}

/// A frame heard: the account's choices from now, and what the scripts are
/// told. An account holding none, its replica having heard from the server,
/// is seeded with this device's (the scripts' `set`, against the empty
/// account kept here).
fn heard(account: &mut Option<SessionListDisplay>, frame: &Json, frames: u64) -> Told {
    let display = display_of(&frame["display"]).unwrap_or_default();
    let ready = frame["ready"].as_bool() == Some(true);
    *account = Some(display);
    Told { frames: frames + 1, seed: display.is_empty() && ready, display }
}

/// The choices in `local` the account doesn't hold yet. Nothing before the
/// first frame.
fn unpublished(local: &SessionListDisplay, account: Option<&SessionListDisplay>) -> SessionListDisplay {
    match account {
        Some(account) => local.changed_from(account),
        None => SessionListDisplay::default(),
    }
}

fn told_json(told: &Told) -> Json {
    json!({ "frames": told.frames, "seed": told.seed, "display": Json::Object(told.display.to_fields()) })
}

fn told_value(told: &Told) -> Value {
    json_value(told_json(told))
}

fn json_value(json: Json) -> Value {
    Value::from_json(&json.to_string()).unwrap_or(Value::Nil)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::session_list::{ResolvedSessionListDisplay, SessionListOrganization, SessionListSort};

    /// What a zgx sidebar owns of the choices, as its scripts send them.
    fn local(fields: Json) -> SessionListDisplay {
        display_of(&fields).unwrap()
    }

    #[test]
    fn nothing_is_published_before_the_first_frame() {
        let mine = local(json!({ "statusDot": true, "compact": false }));
        assert!(unpublished(&mine, None).is_empty());
    }

    #[test]
    fn only_choices_the_account_lacks_are_published() {
        let account = ResolvedSessionListDisplay::default().written();
        let mine = local(json!({ "organization": "inOneList", "sort": "lastUpdated", "statusDot": true, "compact": true }));
        assert_eq!(unpublished(&mine, Some(&account)), SessionListDisplay { status_dot: Some(true), ..Default::default() });
        let same = local(json!({ "organization": "inOneList", "statusDot": false }));
        assert!(unpublished(&same, Some(&account)).is_empty());
        // One the account never wrote is written, whatever its default.
        let partial = SessionListDisplay { sort: Some(SessionListSort::Created), ..Default::default() };
        assert_eq!(
            unpublished(&local(json!({ "sort": "created", "compact": true })), Some(&partial)),
            SessionListDisplay { compact: Some(true), ..Default::default() }
        );
    }

    #[test]
    fn an_empty_account_is_seeded_once_its_replica_has_heard() {
        let mut account = None;
        // Not yet heard from the server: nothing to seed, nothing to apply.
        let told = heard(&mut account, &json!({ "display": {}, "ready": false }), 0);
        assert_eq!(told, Told { frames: 1, seed: false, display: SessionListDisplay::default() });
        let told = heard(&mut account, &json!({ "display": {}, "ready": true }), told.frames);
        assert!(told.seed);
        assert_eq!(told.frames, 2);
        // The scripts answer with this device's choices: all of them written.
        let mine = local(json!({ "organization": "byStatus", "sort": "created", "showBranch": false }));
        let list = List { account: RefCell::new(account), ..Default::default() };
        assert_eq!(list.write(&mine), mine);
        // Kept as the account's: the same again writes nothing.
        assert!(list.write(&mine).is_empty());
        // One changed: it alone.
        let next = local(json!({ "organization": "byStatus", "sort": "lastUpdated", "showBranch": false }));
        assert_eq!(list.write(&next), SessionListDisplay { sort: Some(SessionListSort::LastUpdated), ..Default::default() });
    }

    #[test]
    fn a_frame_tells_only_what_the_account_wrote() {
        let mut account = None;
        let frame = json!({ "display": { "organization": "byLastUpdated", "titleFirst": true, "showActivity": false }, "ready": true });
        let told = heard(&mut account, &frame, 4);
        assert!(!told.seed);
        assert_eq!(account, Some(told.display));
        assert_eq!(
            told_json(&told),
            json!({ "frames": 5, "seed": false, "display": { "organization": "byLastUpdated", "titleFirst": true, "showActivity": false } })
        );
        let value = told_value(&told);
        assert_eq!(value.field("frames").map(|v| v.to_json()).as_deref(), Some("5"));
        let display = value.field("display").unwrap();
        assert_eq!(display.field("organization").map(|v| v.to_json()).as_deref(), Some("\"byLastUpdated\""));
        assert!(display.field("compact").is_none());
    }

    #[test]
    fn a_value_this_build_cannot_read_costs_only_its_field() {
        let mut account = None;
        let frame = json!({ "display": { "organization": "byMoonPhase", "compact": false, "someday": 3 }, "ready": true });
        let told = heard(&mut account, &frame, 0);
        assert_eq!(told.display, SessionListDisplay { compact: Some(false), ..Default::default() });
        assert!(!told.seed);
        // And from the scripts.
        assert_eq!(
            local(json!({ "organization": "byDevice", "sort": 7 })),
            SessionListDisplay { organization: Some(SessionListOrganization::ByDevice), ..Default::default() }
        );
        assert_eq!(display_of(&json!("nope")), None);
    }

    #[test]
    fn a_preview_is_refused_the_write() {
        assert!(crate::plugins::preview::blocked("forge.session_list.set"));
    }
}
