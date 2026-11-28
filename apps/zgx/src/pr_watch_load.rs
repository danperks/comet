//! Which chats' pull requests are watched, and by which address (the
//! fork's `pr-watch-load`).
//!
//! The Forge engine's watch of a checkout (`WatchCheckoutChangeRequest`)
//! never asks GitHub which pull request a branch has: that was a
//! `gh pr view` per chat every 45 s, and on a busy host they starved the
//! rest. It asks only about a pull request it's given the address of
//! (`prUrl`): once, then every few minutes while it's open, never again once
//! merged or closed. So the window finds the address:
//!
//! - in the chat's transcript as it's heard ([`note_frame`]): the latest
//!   pull request an agent's words or a tool's output named (a
//!   `gh pr create`'s), in the chat's project's repository when that's
//!   known; a link you pasted counts only when the agent named none;
//! - or, first, the one the engine stamped on a Forge chat
//!   (`crate::forge_prs`).
//!
//! And only the chats worth it are watched ([`wanted`]): those open in a
//! window, and those active in the last [`RECENT`]. Watching every chat ran
//! each one's git inspection on its host for as long as the app ran.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use serde_json::Value as Json;

use crate::plugins::github;

/// Chats active within this long keep their pull request watch; older ones
/// are watched only while open. A new message brings one back.
pub const RECENT: i64 = 48 * 60 * 60;

/// How many repositories' pull requests are kept for one chat (the latest
/// named stay).
const MOST_REPOS: usize = 32;
/// How many chats' are kept (those opened this run).
const MOST_CHATS: usize = 512;

/// The pull request addresses in `text`, in order, each as its forge writes
/// it (`zeron_proto::pr::PrRef::url`): whatever followed the number (a
/// `/files`, a `#discussion`), and the punctuation and markdown around it,
/// dropped.
pub fn pr_urls_in(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut index = 0;
    // (`http` once: a long tool output is searched a single time.)
    while let Some(rel) = text[index..].find("http") {
        let start = index + rel;
        let after = &text[start..];
        if !after.starts_with("https://") && !after.starts_with("http://") {
            index = start + 4;
            continue;
        }
        let end = after
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | ')' | ']' | '}'))
            .map_or(text.len(), |len| start + len);
        let mut candidate = text[start..end].trim_end_matches(['.', ',', ';', ':']);
        // A markdown closer left on it (`**`, a backtick): dropped a
        // character at a time.
        while zeron_proto::pr::parse_pr_url(candidate).is_none() && candidate.len() > "https://github.com/a/b/pull/1".len() {
            let mut chars = candidate.chars();
            chars.next_back();
            candidate = chars.as_str();
        }
        if let Some(pr) = zeron_proto::pr::parse_pr_url(candidate) {
            urls.push(pr.url());
        }
        index = end.max(start + 1);
    }
    urls
}

/// A repository's pull requests named in a chat: the latest by its agent
/// (its words, its thinking, a tool's output), and the latest by you.
#[derive(Debug, Default)]
struct Named {
    /// `owner/name`, lowercase.
    repository: String,
    agent: Option<(u64, String)>,
    user: Option<(u64, String)>,
}

impl Named {
    fn latest(&self) -> u64 {
        self.agent.iter().chain(&self.user).map(|(at, _)| *at).max().unwrap_or(0)
    }
}

/// The pull requests one chat's transcript named, by repository: which is
/// the chat's is decided as it's asked ([`Scan::url`]), since the project's
/// repository may be known only later.
#[derive(Debug, Default)]
pub struct Scan {
    seen: u64,
    named: Vec<Named>,
}

impl Scan {
    /// `text` (an agent's, or yours: `user`) read. Whether it named one.
    pub fn note(&mut self, user: bool, text: &str) -> bool {
        let mut any = false;
        for url in pr_urls_in(text) {
            let Some(pr) = zeron_proto::pr::parse_pr_url(&url) else { continue };
            let repository = format!("{}/{}", pr.owner, pr.repo).to_ascii_lowercase();
            self.seen += 1;
            let at = self.seen;
            let named = match self.named.iter().position(|n| n.repository == repository) {
                Some(i) => &mut self.named[i],
                None => {
                    if self.named.len() >= MOST_REPOS
                        && let Some(oldest) = (0..self.named.len()).min_by_key(|i| self.named[*i].latest())
                    {
                        self.named.swap_remove(oldest);
                    }
                    self.named.push(Named { repository, ..Named::default() });
                    self.named.last_mut().expect("just pushed")
                }
            };
            let slot = if user { &mut named.user } else { &mut named.agent };
            any |= slot.as_ref().is_none_or(|(_, was)| *was != url);
            *slot = Some((at, url));
        }
        any
    }

    /// A transcript entry read: its text and thinking, and its tools'
    /// output, in order.
    pub fn note_entry(&mut self, entry: &Json) -> bool {
        let user = entry["role"].as_str() == Some("user");
        let mut any = false;
        for part in entry["parts"].as_array().into_iter().flatten() {
            any |= self.note_part(user, part);
        }
        any
    }

    /// One part of an entry read.
    pub fn note_part(&mut self, user: bool, part: &Json) -> bool {
        let text = match part["kind"].as_str() {
            Some("text" | "reasoning") => part["text"].as_str(),
            Some("tool") => part["output"].as_str(),
            _ => None,
        };
        text.is_some_and(|text| self.note(user, text))
    }

    /// The chat's pull request: the latest its agent named in `repository`
    /// (`owner/name`, any case), else the latest you did there. With no
    /// repository known, the latest named at all. A link to another
    /// repository's never counts when the chat's is known.
    pub fn url(&self, repository: Option<&str>) -> Option<String> {
        let pick = |named: &Named| named.agent.as_ref().or(named.user.as_ref()).map(|(_, url)| url.clone());
        match repository.map(str::trim).filter(|r| !r.is_empty()) {
            Some(repository) => {
                let repository = repository.to_ascii_lowercase();
                self.named.iter().find(|n| repository.contains('/') && n.repository == repository).and_then(pick)
            }
            None => {
                let latest = |of: fn(&Named) -> &Option<(u64, String)>| self.named.iter().filter_map(|n| of(n).as_ref()).max_by_key(|(at, _)| *at).map(|(_, url)| url.clone());
                latest(|n| &n.agent).or_else(|| latest(|n| &n.user))
            }
        }
    }
}

thread_local! {
    static SCANS: RefCell<HashMap<String, Scan>> = RefCell::default();
    static LISTENER: RefCell<Option<Rc<dyn Fn()>>> = RefCell::default();
}

/// A frame of chat `chat`'s transcript (`WatchDocMessages`), before it's
/// applied: what it brings whole is read (`reset`'s entries, each upserted
/// entry, each patched part; `role_of` says whose an entry already held
/// is). Words still being written (`append`) aren't: half an address isn't
/// one, and a finished reply comes whole. Whether a pull request not named
/// before was: [`moved`] then, once nothing of the chat is borrowed.
pub fn note_frame(chat: &str, frame: &Json, role_of: impl Fn(&str) -> Option<String>) -> bool {
    let list = |key: &str| frame[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let (reset, upsert, parts) = (list("reset"), list("upsert"), list("parts"));
    // (Most frames are a reply's next words: nothing to read, nothing touched.)
    if reset.is_empty() && upsert.is_empty() && parts.is_empty() {
        return false;
    }
    SCANS.with(|scans| {
        let mut scans = scans.borrow_mut();
        if scans.len() >= MOST_CHATS && !scans.contains_key(chat) {
            scans.clear();
        }
        // (Nothing kept for a chat that names none: most.)
        let mut scan = scans.remove(chat).unwrap_or_default();
        let mut any = false;
        for entry in reset.iter().chain(upsert.iter().map(|up| &up["entry"])) {
            any |= scan.note_entry(entry);
        }
        for patch in parts {
            let user = patch["entry"].as_str().and_then(&role_of).as_deref() == Some("user");
            any |= scan.note_part(user, &patch["part"]);
        }
        if !scan.named.is_empty() {
            scans.insert(chat.to_string(), scan);
        }
        any
    })
}

/// The pull request chat `chat`'s transcript named, for a chat in
/// `repository` ([`Scan::url`]).
pub fn detected(chat: &str, repository: Option<&str>) -> Option<String> {
    SCANS.with(|scans| scans.borrow().get(chat).and_then(|scan| scan.url(repository)))
}

/// `listener` (the window's plugins) runs each time which chats are watched,
/// or by which address, may have moved ([`moved`]). The last set stands.
pub fn on_change(listener: impl Fn() + 'static) {
    LISTENER.with(|l| *l.borrow_mut() = Some(Rc::new(listener)));
}

/// A chat named a pull request it hadn't ([`note_frame`] said so), or one
/// was opened in a window.
pub fn moved() {
    let listener = LISTENER.with(|l| l.borrow().clone());
    if let Some(listener) = listener {
        listener();
    }
}

/// Whether `chat` (as `sessions` lists it) is worth a watch: open in a
/// window, or active within [`RECENT`] of `now` (Unix seconds) and not an
/// Agent's coordinator chat (`coordinator`: always active, and its work is
/// its workers').
pub fn recent(chat: &Json, open: &[String], now: i64, coordinator: bool) -> bool {
    let id = chat["id"].as_str().unwrap_or_default();
    if open.iter().any(|o| o == id) {
        return true;
    }
    if coordinator {
        return false;
    }
    let active = chat["updated"].as_f64().or_else(|| chat["created"].as_f64()).unwrap_or(0.) as i64;
    now - active < RECENT
}

/// The repository of `chat`'s project, as `sessions` has it (`owner/name`).
fn repository<'a>(sessions: &'a Json, chat: &Json) -> Option<&'a str> {
    let project = chat["project"].as_str()?;
    sessions["projects"].as_array()?.iter().find(|p| p["id"] == project)?["github"].as_str().filter(|r| !r.is_empty())
}

/// What a plugin's list of sessions comes to.
#[derive(Debug, Default, PartialEq)]
pub struct Wanted {
    /// Those to watch, each with its watch's params (its pull request's
    /// address in them when one is known).
    pub watch: Vec<(String, Json)>,
    /// Those asked about but not worth a watch now: what was last heard of
    /// each is let go, so an old answer doesn't stand in for a new one.
    pub idle: Vec<String>,
}

/// Of the sessions a plugin shows (`asked`, ids), those to watch: the ones
/// open (`open`) or recently active and no Agent's coordinator
/// (`coordinator`), each by the address the engine stamped (`stamped`) or,
/// without one, the one its transcript named.
pub fn wanted(asked: &Json, sessions: &Json, open: &[String], now: i64, most: usize, coordinator: impl Fn(&str) -> bool, stamped: impl Fn(&str) -> Option<String>) -> Wanted {
    let mut out = Wanted::default();
    for id in asked.as_array().into_iter().flatten().filter_map(Json::as_str).take(most) {
        let Some(chat) = sessions["chats"].as_array().and_then(|chats| chats.iter().find(|c| c["id"] == id)) else { continue };
        let Some(params) = github::watch_params(chat) else { continue };
        if !recent(chat, open, now, coordinator(id)) {
            out.idle.push(id.to_string());
            continue;
        }
        let url = stamped(id).or_else(|| detected(id, repository(sessions, chat)));
        out.watch.push((id.to_string(), github::with_pr_url(params, url.as_deref())));
    }
    out
}

#[cfg(test)]
pub fn forget_all() {
    SCANS.with(|scans| scans.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(id: &str, role: &str, parts: Vec<Json>) -> Json {
        json!({ "id": id, "role": role, "status": "done", "parts": parts })
    }
    fn text(text: &str) -> Json {
        json!({ "id": "t", "kind": "text", "text": text })
    }
    fn tool_out(output: &str) -> Json {
        json!({ "id": "c", "kind": "tool", "call": { "kind": "shell" }, "output": output })
    }
    fn scan(entries: &[Json]) -> Scan {
        let mut scan = Scan::default();
        for entry in entries {
            scan.note_entry(entry);
        }
        scan
    }

    // (The four below are the GPUI app's own, crates/ui change_requests.rs.)

    #[test]
    fn detects_gh_pr_create_output_and_ignores_other_repo() {
        let created = "https://github.com/acme/zeron/pull/90";
        let mut entries = vec![
            entry("u", "user", vec![text("look at https://github.com/other/repo/pull/1")]),
            entry("a", "assistant", vec![tool_out(&format!("Created pull request {created}\n"))]),
        ];
        assert_eq!(scan(&entries).url(Some("acme/zeron")).as_deref(), Some(created));
        // A link to another repository's, later: not this chat's.
        entries.push(entry("b", "assistant", vec![text("see https://github.com/other/repo/pull/9")]));
        let scan = scan(&entries);
        assert_eq!(scan.url(Some("acme/zeron")).as_deref(), Some(created));
        assert_eq!(scan.url(Some("Acme/Zeron")).as_deref(), Some(created), "a repository's name in any case");
        // No repository known: the latest the agent named, whose ever.
        assert_eq!(scan.url(None).as_deref(), Some("https://github.com/other/repo/pull/9"));
        assert_eq!(scan.url(Some("acme")), None, "not owner/name: none");
    }

    #[test]
    fn most_recent_matching_url_wins() {
        let entries = [entry("a", "assistant", vec![text("https://github.com/acme/zeron/pull/1 then https://github.com/acme/zeron/pull/2")])];
        assert_eq!(scan(&entries).url(Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/2"));
    }

    #[test]
    fn user_quote_is_only_a_fallback() {
        let mut entries = vec![entry("u", "user", vec![text("https://github.com/acme/zeron/pull/4")])];
        assert_eq!(scan(&entries).url(Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/4"));
        entries.push(entry("a", "assistant", vec![tool_out("https://github.com/acme/zeron/pull/5\n")]));
        // Quoted again after: still the agent's.
        entries.push(entry("u2", "user", vec![text("like https://github.com/acme/zeron/pull/4?")]));
        assert_eq!(scan(&entries).url(Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/5"));
    }

    #[test]
    fn no_url_detects_nothing() {
        let entries = [entry("a", "assistant", vec![text("no pull request here, see https://github.com/acme/zeron/issues/3 and https://example.com/acme/zeron/pull/3")])];
        assert_eq!(scan(&entries).url(Some("acme/zeron")), None);
        assert_eq!(scan(&entries).url(None), None);
    }

    #[test]
    fn an_address_is_read_out_of_what_s_around_it() {
        let pr = "https://github.com/acme/zeron/pull/12";
        for said in [
            format!("Opened {pr}."),
            format!("[#12]({pr})"),
            format!("**{pr}**"),
            format!("`{pr}`,"),
            format!("<{pr}>"),
            format!("see {pr}/files#diff-abc for the diff"),
            format!("\"{pr}\""),
            format!("http then https and {pr}"),
        ] {
            assert_eq!(pr_urls_in(&said), vec![pr.to_string()], "{said}");
        }
        // Origin's, as Origin writes it.
        assert_eq!(pr_urls_in("https://cursor.com/codebase/acme/zeron/pull/7)"), vec!["https://cursor.com/codebase/acme/zeron/pull/7".to_string()]);
        assert!(pr_urls_in("https://user:pw@github.com/acme/zeron/pull/1 http https:// h").is_empty());
    }

    #[test]
    fn a_transcript_is_read_as_its_frames_come() {
        forget_all();
        let role = |_: &str| -> Option<String> { None };
        // The opening tail: nothing named.
        assert!(!note_frame("c", &json!({ "reset": [entry("u", "user", vec![text("Open a PR")])] }), role));
        assert_eq!(detected("c", Some("acme/zeron")), None);
        // The reply being written: its words aren't read (half an address).
        let streaming = json!({ "id": "a", "role": "assistant", "status": "streaming", "parts": [{ "id": "t", "kind": "text", "text": "" }] });
        assert!(!note_frame("c", &json!({ "upsert": [{ "after": "u", "entry": streaming }] }), role));
        assert!(!note_frame("c", &json!({ "append": [{ "entry": "a", "part": "t", "text": "https://github.com/acme/zeron/pu" }] }), role));
        assert_eq!(detected("c", Some("acme/zeron")), None);
        // Its tool's output, as a part patch.
        let patch = json!({ "parts": [{ "entry": "a", "at": 1, "part": tool_out("https://github.com/acme/zeron/pull/31\n") }] });
        assert!(note_frame("c", &patch, |id| (id == "a").then(|| "assistant".to_string())));
        assert_eq!(detected("c", Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/31"));
        // The same again (the reply finished, sent whole): nothing new.
        let done = entry("a", "assistant", vec![text("Opened https://github.com/acme/zeron/pull/31."), tool_out("https://github.com/acme/zeron/pull/31\n")]);
        assert!(!note_frame("c", &json!({ "upsert": [{ "after": "u", "entry": done }] }), role));
        // A patch to one of your own entries is yours: only a fallback.
        let yours = json!({ "parts": [{ "entry": "u", "at": 0, "part": text("https://github.com/acme/zeron/pull/2") }] });
        note_frame("c", &yours, |_| Some("user".to_string()));
        assert_eq!(detected("c", Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/31"));
        // The chat opened again down to its newest few (a reset without the
        // entry that named it): what was found stays.
        assert!(!note_frame("c", &json!({ "reset": [entry("z", "assistant", vec![text("Done.")])] }), role));
        assert_eq!(detected("c", Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/31"));
        assert_eq!(detected("other", Some("acme/zeron")), None, "each chat its own");
        forget_all();
    }

    fn sessions() -> Json {
        let now = 1_800_000_000.0_f64;
        json!({
            "projects": [{ "id": "p", "github": "acme/zeron" }, { "id": "q" }],
            "chats": [
                { "id": "fresh", "project": "p", "cwd": "/w/a", "branch": "a", "device": "mac", "updated": now - 3600., "created": now - 9000. },
                { "id": "old", "project": "p", "cwd": "/w/b", "branch": "b", "device": "mac", "updated": now - 49. * 3600., "created": now - 90. * 3600. },
                { "id": "old-open", "project": "p", "cwd": "/w/c", "branch": "c", "device": "box", "updated": now - 30. * 86400., "created": now - 31. * 86400. },
                { "id": "edge", "project": "q", "cwd": "/w/d", "branch": "d", "device": "mac", "updated": now - 47. * 3600., "created": now - 90. * 3600. },
                { "id": "no-folder", "project": "p", "updated": now, "created": now },
            ],
        })
    }
    const NOW: i64 = 1_800_000_000;

    #[test]
    fn only_open_and_recently_active_chats_are_watched() {
        forget_all();
        let asked = json!(["fresh", "old", "old-open", "edge", "no-folder", "gone"]);
        let open = ["old-open".to_string()];
        let w = wanted(&asked, &sessions(), &open, NOW, 200, |_| false, |_| None);
        let ids: Vec<&str> = w.watch.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["fresh", "old-open", "edge"], "active within 48 h, or open");
        assert_eq!(w.idle, ["old"], "quiet for 49 h and not open: let go");
        // Closed again, it goes; a new message brings the old one back.
        let w = wanted(&asked, &sessions(), &[], NOW, 200, |_| false, |_| None);
        assert_eq!(w.idle, ["old", "old-open"]);
        let mut woken = sessions();
        woken["chats"][1]["updated"] = json!(NOW as f64 - 5.);
        assert!(wanted(&asked, &woken, &[], NOW, 200, |_| false, |_| None).watch.iter().any(|(id, _)| id == "old"));
        // An Agent's coordinator chat is watched only while it's open.
        let agent = |id: &str| id == "fresh" || id == "old-open";
        let w = wanted(&asked, &sessions(), &open, NOW, 200, agent, |_| None);
        let ids: Vec<&str> = w.watch.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["old-open", "edge"]);
        assert_eq!(w.idle, ["fresh", "old"]);
        // No more than `most` of what's asked.
        assert_eq!(wanted(&asked, &sessions(), &open, NOW, 1, |_| false, |_| None).watch.len(), 1);
    }

    #[test]
    fn a_watch_names_the_stamped_pull_request_then_the_transcript_s() {
        forget_all();
        let asked = json!(["fresh", "old-open", "edge"]);
        let open = ["old-open".to_string()];
        // None known: the watch as upstream asks it (the Forge engine then
        // reports none, asking GitHub nothing).
        let w = wanted(&asked, &sessions(), &open, NOW, 200, |_| false, |_| None);
        assert_eq!(w.watch[0].1, json!({ "cwd": "/w/a", "branch": "a", "targetDeviceId": "mac" }));
        // The transcript named one in the project's repository, and one in
        // another: only its own is asked about.
        note_frame("fresh", &json!({ "reset": [entry("a", "assistant", vec![tool_out("https://github.com/acme/zeron/pull/90\nhttps://github.com/other/repo/pull/1\n")])] }), |_| None);
        note_frame("edge", &json!({ "reset": [entry("a", "assistant", vec![text("https://github.com/other/repo/pull/1")])] }), |_| None);
        let w = wanted(&asked, &sessions(), &open, NOW, 200, |_| false, |_| None);
        assert_eq!(w.watch[0].1["prUrl"], "https://github.com/acme/zeron/pull/90");
        assert!(w.watch[1].1.get("prUrl").is_none());
        assert_eq!(w.watch[2].1["prUrl"], "https://github.com/other/repo/pull/1", "a project with no repository known: any");
        // The engine's stamp (a Forge chat) comes first.
        let stamp = |id: &str| (id == "fresh").then(|| "https://github.com/acme/zeron/pull/8".to_string());
        let w = wanted(&asked, &sessions(), &open, NOW, 200, |_| false, stamp);
        assert_eq!(w.watch[0].1["prUrl"], "https://github.com/acme/zeron/pull/8");
        assert_eq!(detected("fresh", Some("acme/zeron")).as_deref(), Some("https://github.com/acme/zeron/pull/90"), "the transcript's is still its own");
        // Another address is another watch.
        assert_ne!(github::watch_key(&w.watch[0].1), github::watch_key(&wanted(&asked, &sessions(), &open, NOW, 200, |_| false, |_| None).watch[0].1));
        forget_all();
    }
}
