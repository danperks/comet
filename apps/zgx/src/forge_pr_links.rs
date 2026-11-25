//! What a pull request named by a link is doing, for the glyph before it in
//! a reply (ui/screens/chat/link_chips.luau, ds/markdown): green open, muted
//! draft, violet merged, red closed. The Forge patch `markdown-chips`,
//! ported from the GPUI app (crates/ui `pr_ref.rs` and `markdown/chips.rs`
//! at `bc422ebff`).
//!
//! What counts as a pull request's link is `zeron_proto::pr::parse_pr_url`'s
//! to say: GitHub's `github.com/{owner}/{repo}/pull/{n}` and Cursor Origin's
//! `cursor.com/codebase/{org}/{repo}/pull/{n}`.
//!
//! What scripts see, in every window:
//!   `forge.pr.states`   { [address] = "open" | "draft" | "merged" | "closed" }
//!                       for each address asked about whose state is known
//!   `forge.pr.tick`     a count that moves when what shows is worth asking
//!                       about again (an open one's answer has aged, or the
//!                       engine wasn't there to ask)
//! Calls:
//!   forge.pr.want(url)  asks about the pull request at `url` unless an
//!                       answer fresh enough is held; its state, or nil.
//!                       Refused to a template in preview: the engine asks
//!                       with your `gh` (or `origin`), as you.
//!
//! Who is asked: first what the app already hears of its chats' own pull
//! requests (their checkouts' watches and the ones Forge hosts stamped,
//! `plugins::pr_state_heard`), which costs nothing; else this window's
//! engine, `PullRequestState` (one `gh pr view` on that host) or
//! `OriginPullRequestState` (`origin pr view`). With no CLI, or no access to
//! the repository, the answer is a miss and the link stays plain.
//!
//! Why the cost doesn't grow ([`Book`]): a pull request is asked about only
//! once a link to it is drawn, and each costs one request per refresh
//! window, not one per frame.
//! - Merged and closed are terminal: kept for as long as the app runs.
//! - Open and draft are asked again at most every [`OPEN_TTL`], and only
//!   while drawn (the tick has scripts ask again for what shows).
//! - A miss backs off for [`MISS_TTL`].
//! - A host that says GitHub rate-limited it parks every lookup for the
//!   wait it names, [`RATE_LIMIT_MAX_BACKOFF`] at most.
//! An answer that changes nothing publishes nothing.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    time::{Duration, Instant},
};

use zeron_proto::pr::{PrRef, PrState, PrStateReply, methods, parse_pr_url};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Shared, Value};

use crate::engine;

/// How long an open or draft answer is trusted: the only states that can
/// change, so the only ones asked about again.
const OPEN_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a miss is trusted: usually structural (a private repository, no
/// `gh`), so asking as often as it's drawn would learn the same nothing.
const MISS_TTL: Duration = Duration::from_secs(15 * 60);
/// A lookup that never landed stops holding its pull request after this.
const PENDING_TTL: Duration = Duration::from_secs(60);
/// The longest a rate limit parks lookups, however long the host says.
const RATE_LIMIT_MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// How often what shows gets a chance to catch up.
const REFRESH_TICK: Duration = Duration::from_secs(60);
/// How many addresses are kept (those drawn this run).
const MOST_URLS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Known(PrState),
    /// Not found, not allowed, or no CLI to ask with: no glyph.
    Miss,
}

/// What's held of one pull request: the last answer and when it came, and
/// when a lookup in flight was started.
#[derive(Clone, Copy, Debug)]
struct Entry {
    verdict: Option<(Verdict, Instant)>,
    asking: Option<Instant>,
}

/// The answers held, by pull request (`PrRef::key`), and when lookups may
/// go again after a rate limit.
#[derive(Default)]
struct Book {
    entries: HashMap<String, Entry>,
    parked_until: Option<Instant>,
}

impl Book {
    /// The state known of `key`, if any. A lookup in flight leaves the last
    /// answer standing.
    fn state(&self, key: &str) -> Option<PrState> {
        match self.entries.get(key)?.verdict {
            Some((Verdict::Known(state), _)) => Some(state),
            _ => None,
        }
    }

    /// Whether an open or draft answer is old enough to be asked again.
    fn any_open_due(&self, now: Instant) -> bool {
        self.entries.values().any(|entry| {
            matches!(entry.verdict, Some((Verdict::Known(state), at)) if !state.is_terminal() && now.saturating_duration_since(at) >= OPEN_TTL)
        })
    }

    fn is_rate_limited(&self, now: Instant) -> bool {
        self.parked_until.is_some_and(|until| until > now)
    }

    /// Lookups parked until `at`. Never shortens a park.
    fn park_until(&mut self, at: Instant) {
        self.parked_until = Some(self.parked_until.map_or(at, |was| was.max(at)));
    }

    /// Claims the right to ask about `key`: on first sight, or once the
    /// answer held is old enough to ask again. A merged or closed one never
    /// is.
    fn begin_probe(&mut self, key: &str, now: Instant) -> bool {
        if self.is_rate_limited(now) {
            return false;
        }
        let age = |at: Instant| now.saturating_duration_since(at);
        let entry = self.entries.get(key).copied().unwrap_or(Entry { verdict: None, asking: None });
        if entry.asking.is_some_and(|at| age(at) < PENDING_TTL) {
            return false;
        }
        match entry.verdict {
            None => {}
            Some((Verdict::Known(state), _)) if state.is_terminal() => return false,
            Some((Verdict::Known(_), at)) if age(at) < OPEN_TTL => return false,
            Some((Verdict::Miss, at)) if age(at) < MISS_TTL => return false,
            Some(_) => {}
        }
        self.entries.insert(key.to_string(), Entry { asking: Some(now), ..entry });
        true
    }

    /// An answer kept. Whether it changed what a glyph shows: one that
    /// confirms what was held (still open) doesn't.
    fn store(&mut self, key: &str, verdict: Verdict, now: Instant) -> bool {
        let before = self.state(key);
        self.entries.insert(key.to_string(), Entry { verdict: Some((verdict, now)), asking: None });
        self.state(key) != before
    }

    /// A host's reply kept: a state, a miss, or a rate limit, which parks
    /// every lookup and is no verdict on this one (it's asked again once the
    /// park is over). Whether it changed what a glyph shows.
    fn settle(&mut self, key: &str, reply: Option<PrStateReply>, now: Instant) -> bool {
        match reply {
            Some(PrStateReply { state: Some(state), .. }) => self.store(key, Verdict::Known(state), now),
            Some(PrStateReply { retry_after_secs: Some(secs), .. }) => {
                self.park_until(now + Duration::from_secs(secs).min(RATE_LIMIT_MAX_BACKOFF));
                self.forget_asking(key);
                false
            }
            _ => self.store(key, Verdict::Miss, now),
        }
    }

    /// A lookup that came to nothing (the engine wasn't there): what was
    /// held stands, and it may be asked again at once.
    fn forget_asking(&mut self, key: &str) {
        match self.entries.get_mut(key) {
            Some(entry) if entry.verdict.is_some() => entry.asking = None,
            Some(_) => {
                self.entries.remove(key);
            }
            None => {}
        }
    }
}

fn word(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Draft => "draft",
        PrState::Merged => "merged",
        PrState::Closed => "closed",
    }
}

/// Every address asked about and the pull request it names, in the order
/// first asked.
#[derive(Default)]
struct Asked(Vec<(String, String)>);

impl Asked {
    fn note(&mut self, url: &str, key: &str) {
        if self.0.iter().any(|(known, _)| known == url) {
            return;
        }
        if self.0.len() >= MOST_URLS {
            self.0.clear();
        }
        self.0.push((url.to_string(), key.to_string()));
    }

    /// `forge.pr.states`: each address whose pull request's state is known.
    fn states(&self, book: &Book) -> Value {
        Value::record(self.0.iter().filter_map(|(url, key)| Some((url.as_str(), Value::from(word(book.state(key)?))))))
    }
}

thread_local! {
    static BOOK: RefCell<Book> = RefCell::default();
    static ASKED: RefCell<Asked> = RefCell::default();
    /// Each window's `forge.pr.states` and `forge.pr.tick`.
    static WINDOWS: RefCell<Vec<(Shared, Shared)>> = RefCell::default();
    static TICK: Cell<f64> = const { Cell::new(0.) };
    /// A lookup found no engine since the last tick: asked again at the next.
    static RETRY: Cell<bool> = const { Cell::new(false) };
}

/// `forge.pr.states`, `forge.pr.tick` and `forge.pr.want` for a window, and
/// the tick that lets what it shows catch up.
pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    let states = host.shared("forge.pr.states", states_now());
    let tick = host.shared("forge.pr.tick", Value::from(TICK.get()));
    WINDOWS.with_borrow_mut(|windows| windows.push((states, tick)));
    host.async_action("forge.pr.want", |url| {
        let url = crate::auth::text(&url);
        async move {
            // (The engine asks with your `gh`, as you.)
            crate::plugins::preview::refuse("forge.pr.want")?;
            want(url).await
        }
    });
    cx.tasks.spawn(async {
        loop {
            zgx::timer::sleep(REFRESH_TICK).await;
            if due(Instant::now()) {
                tick_now();
            }
        }
    });
}

/// Whether scripts should ask again for what they show.
fn due(now: Instant) -> bool {
    RETRY.replace(false) | BOOK.with_borrow(|book| book.any_open_due(now))
}

fn tick_now() {
    let next = TICK.get() + 1.;
    TICK.set(next);
    let ticks: Vec<Shared> = WINDOWS.with_borrow(|windows| windows.iter().map(|(_, tick)| tick.clone()).collect());
    // (Set with nothing of this module's held: what follows it asks at once.)
    for tick in ticks {
        tick.set(Value::from(next));
    }
}

fn states_now() -> Value {
    BOOK.with_borrow(|book| ASKED.with_borrow(|asked| asked.states(book)))
}

fn publish() {
    let value = states_now();
    let all: Vec<Shared> = WINDOWS.with_borrow(|windows| windows.iter().map(|(states, _)| states.clone()).collect());
    for states in all {
        states.set(value.clone());
    }
}

/// The state of the pull request at `url`, asked for unless an answer fresh
/// enough is held: what the app already hears of its chats' own first, else
/// the engine.
async fn want(url: String) -> Result<Value, String> {
    let Some(pr) = parse_pr_url(&url) else { return Err("failed".into()) };
    let key = pr.key();
    let known = ASKED.with_borrow(|asked| asked.0.iter().any(|(known, _)| *known == url));
    ASKED.with_borrow_mut(|asked| asked.note(&url, &key));
    let said = |key: &str| BOOK.with_borrow(|book| book.state(key)).map_or(Value::Nil, |state| Value::from(word(state)));
    let now = Instant::now();
    // A chat's own pull request, as its badge has it: nothing more to ask.
    if let Some(state) = crate::plugins::pr_state_heard(&pr) {
        let changed = BOOK.with_borrow_mut(|book| book.store(&key, Verdict::Known(state), now));
        if changed || !known {
            publish();
        }
        return Ok(said(&key));
    }
    if !BOOK.with_borrow_mut(|book| book.begin_probe(&key, now)) {
        // (An address first seen for a pull request already known.)
        if !known && BOOK.with_borrow(|book| book.state(&key)).is_some() {
            publish();
        }
        return Ok(said(&key));
    }
    let changed = match engine::get().call_soon(methods::for_forge(pr.forge), params(&pr)).await {
        Ok(reply) => {
            let reply = serde_json::from_value::<PrStateReply>(reply).ok();
            BOOK.with_borrow_mut(|book| book.settle(&key, reply, Instant::now()))
        }
        Err(error) if engine::outcome(&error) == "offline" => {
            // No engine to ask: no verdict, asked again at the next tick.
            BOOK.with_borrow_mut(|book| book.forget_asking(&key));
            RETRY.set(true);
            false
        }
        // (An engine that can't say, one from before it could: a miss.)
        Err(_) => BOOK.with_borrow_mut(|book| book.settle(&key, None, Instant::now())),
    };
    if changed || (!known && BOOK.with_borrow(|book| book.state(&key)).is_some()) {
        publish();
    }
    Ok(said(&key))
}

/// What the engine is asked: the pull request, as `PrRef` goes on the wire
/// (GitHub's with no `forge`, as it always did).
fn params(pr: &PrRef) -> serde_json::Value {
    serde_json::to_value(pr).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ago(now: Instant, d: Duration) -> Instant {
        now.checked_sub(d).expect("clock past the TTL")
    }

    fn seed(book: &mut Book, key: &str, verdict: Verdict, at: Instant) {
        book.entries.insert(key.to_string(), Entry { verdict: Some((verdict, at)), asking: None });
    }

    // (The four below are the GPUI app's own, crates/ui pr_ref.rs; its fifth,
    // `merged_stays_violet_whatever_the_accent`, is `themes::tests`'.)

    /// The whole cost story: terminal answers are never asked again, open
    /// ones are on a timer, misses back off further.
    #[test]
    fn refresh_policy_only_re_asks_what_can_change() {
        let mut book = Book::default();
        let now = Instant::now();

        let merged = "policy/terminal#1";
        assert!(book.begin_probe(merged, now), "first sight asks");
        assert!(!book.begin_probe(merged, now), "a lookup in flight is not repeated");
        book.store(merged, Verdict::Known(PrState::Merged), now);
        assert!(!book.begin_probe(merged, now + OPEN_TTL * 100), "a merged PR is never re-asked");

        let open = "policy/open#2";
        book.store(open, Verdict::Known(PrState::Open), now);
        assert!(!book.begin_probe(open, now), "a fresh answer is trusted");
        assert!(!book.any_open_due(now));
        seed(&mut book, open, Verdict::Known(PrState::Open), ago(now, OPEN_TTL));
        assert!(book.any_open_due(now), "the tick has scripts ask again for a stale open PR");
        assert!(book.begin_probe(open, now), "a stale open PR is re-asked");
        assert_eq!(book.state(open), Some(PrState::Open), "its glyph stays while it's asked about");

        let missing = "policy/miss#3";
        book.store(missing, Verdict::Miss, now);
        assert!(!book.begin_probe(missing, now));
        seed(&mut book, missing, Verdict::Miss, ago(now, OPEN_TTL));
        assert!(!book.begin_probe(missing, now), "a miss backs off past OPEN_TTL");
        seed(&mut book, missing, Verdict::Miss, ago(now, MISS_TTL));
        assert!(book.begin_probe(missing, now), "an old miss looks again");

        // A lookup that never landed must not hold its key forever.
        let stuck = "policy/stuck#4";
        assert!(book.begin_probe(stuck, ago(now, PENDING_TTL)));
        assert!(book.begin_probe(stuck, now));
    }

    #[test]
    fn confirming_an_unchanged_state_publishes_nothing() {
        let mut book = Book::default();
        let now = Instant::now();
        let key = "revision/open#1";
        assert!(book.store(key, Verdict::Known(PrState::Open), now), "first known: its glyph shows");
        assert!(!book.store(key, Verdict::Known(PrState::Open), now), "a no-op refresh changes nothing");
        assert!(book.store(key, Verdict::Known(PrState::Merged), now), "a real change does");
        // (A miss of one never known shows nothing new either.)
        assert!(!book.store("revision/miss#2", Verdict::Miss, now));
    }

    #[test]
    fn host_replies_settle_into_state_miss_or_park() {
        let mut book = Book::default();
        let now = Instant::now();

        book.settle("reply/known#1", Some(PrStateReply { state: Some(PrState::Draft), retry_after_secs: None }), now);
        assert_eq!(book.state("reply/known#1"), Some(PrState::Draft));

        book.settle("reply/miss#2", Some(PrStateReply::default()), now);
        assert_eq!(book.state("reply/miss#2"), None);
        assert!(!book.begin_probe("reply/miss#2", now), "a miss is remembered");
        book.settle("reply/unanswered#3", None, now);
        assert!(!book.begin_probe("reply/unanswered#3", now), "an engine that can't say is a miss");

        assert!(book.begin_probe("reply/limited#4", now));
        assert!(!book.settle("reply/limited#4", Some(PrStateReply { state: None, retry_after_secs: Some(120) }), now));
        assert!(!book.begin_probe("reply/other#5", now), "a park stops everyone");
        assert!(book.begin_probe("reply/limited#4", now + Duration::from_secs(121)), "the rate-limited PR left no verdict behind");
        // A wait longer than the cap is cut to it.
        book.settle("reply/limited#4", Some(PrStateReply { state: None, retry_after_secs: Some(u64::MAX / 4) }), now);
        assert!(book.begin_probe("reply/other#5", now + RATE_LIMIT_MAX_BACKOFF + Duration::from_secs(1)));
    }

    #[test]
    fn rate_limiting_parks_every_lookup() {
        let mut book = Book::default();
        let now = Instant::now();
        let key = "ratelimit/repo#1";
        book.park_until(now + Duration::from_secs(120));
        assert!(!book.begin_probe(key, now), "parked");
        // Never shortens an existing park.
        book.park_until(now + Duration::from_secs(1));
        assert!(!book.begin_probe(key, now + Duration::from_secs(60)));
        assert!(book.begin_probe(key, now + Duration::from_secs(121)), "park expires");
    }

    /// A rate limit, or an engine that wasn't there, is no verdict: an open
    /// PR keeps its glyph, and is asked about again.
    #[test]
    fn a_lookup_that_came_to_nothing_leaves_the_last_answer() {
        let mut book = Book::default();
        let now = Instant::now();
        let key = "kept/open#1";
        seed(&mut book, key, Verdict::Known(PrState::Open), ago(now, OPEN_TTL));
        assert!(book.begin_probe(key, now));
        book.forget_asking(key);
        assert_eq!(book.state(key), Some(PrState::Open));
        assert!(book.begin_probe(key, now), "asked again at once");
        assert!(!book.settle(key, Some(PrStateReply { state: None, retry_after_secs: Some(60) }), now));
        assert_eq!(book.state(key), Some(PrState::Open));
        // One never known: nothing kept of it.
        assert!(book.begin_probe("kept/new#2", now + Duration::from_secs(61)));
        book.forget_asking("kept/new#2");
        assert!(!book.entries.contains_key("kept/new#2"));
    }

    /// Scripts read states by the address they drew: two addresses of one
    /// pull request share its answer, and only known ones are said.
    #[test]
    fn states_are_said_by_address() {
        let mut book = Book::default();
        let mut asked = Asked::default();
        let now = Instant::now();
        let page = "https://github.com/zeronsh/comet/pull/7";
        let files = "https://github.com/zeronsh/comet/pull/7/files";
        let origin = "https://cursor.com/codebase/acme/zeron/pull/5";
        let missing = "https://github.com/zeronsh/comet/pull/8";
        for url in [page, files, origin, missing, page] {
            asked.note(url, &parse_pr_url(url).unwrap().key());
        }
        assert_eq!(asked.0.len(), 4, "an address is kept once");
        let said = |book: &Book| -> serde_json::Value { serde_json::from_str(&asked.states(book).to_json()).unwrap() };
        assert_eq!(said(&book), json!({}));
        book.store("zeronsh/comet#7", Verdict::Known(PrState::Merged), now);
        book.store("origin:acme/zeron#5", Verdict::Known(PrState::Draft), now);
        book.store("zeronsh/comet#8", Verdict::Miss, now);
        assert_eq!(said(&book), json!({ page: "merged", files: "merged", origin: "draft" }));
    }

    /// What the engine is asked, and by which method: GitHub's keeps its
    /// first wire shape, Origin's names its forge and goes to its own
    /// method (the GPUI app's `origin_pull_requests_get_a_slot_too`).
    #[test]
    fn each_forge_is_asked_by_its_own_method() {
        let github = parse_pr_url("https://github.com/zeronsh/comet/pull/2335/files").unwrap();
        assert_eq!(methods::for_forge(github.forge), "PullRequestState");
        assert_eq!(params(&github), json!({ "owner": "zeronsh", "repo": "comet", "number": 2335 }));
        let origin = parse_pr_url("https://cursor.com/codebase/chips-test/origin/pull/5").unwrap();
        assert_eq!(methods::for_forge(origin.forge), "OriginPullRequestState");
        assert_eq!(params(&origin), json!({ "forge": "origin", "owner": "chips-test", "repo": "origin", "number": 5 }));
        assert_eq!(origin.key(), "origin:chips-test/origin#5");
    }

    /// The tick moves only when there's something to ask again.
    #[test]
    fn the_tick_waits_for_something_to_ask_again() {
        let now = Instant::now();
        assert!(!due(now));
        BOOK.with_borrow_mut(|book| seed(book, "tick/open#1", Verdict::Known(PrState::Open), ago(now, OPEN_TTL)));
        assert!(due(now));
        BOOK.with_borrow_mut(|book| book.entries.clear());
        RETRY.set(true);
        assert!(due(now), "a lookup that found no engine");
        assert!(!due(now), "once");
    }

    /// The engine asks with your `gh`: a template in preview may not.
    #[test]
    fn a_preview_may_not_ask() {
        assert!(crate::plugins::preview::blocked("forge.pr.want"));
    }
}
