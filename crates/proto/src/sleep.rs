//! Agent `sleep` tool: hand a wake-up time to Zeron and end the turn.
//!
//! The shell version of waiting costs a live agent process — several hundred
//! megabytes held open doing nothing, a turn that cannot be interrupted, and a
//! wait that dies with the machine. This is the same wait expressed as a
//! promise: the agent says when it wants to be back, ends its turn, and the
//! engine sends it a prompt at that time. Nothing is held between the two,
//! which is what makes hours (or days) a reasonable thing to ask for.
//!
//! The engine owns the timer and the durability; this module owns the shapes,
//! the duration grammar, and the wording of the prompt that arrives on waking —
//! an agent that comes back with no idea why it went to sleep is worse than one
//! that never slept.

use serde::{Deserialize, Serialize};

use crate::chat_wait::{ChatWait, FinishedChat, reply_prompt};

/// Shortest wait worth parking a turn for. Below this the round trip through a
/// new turn costs more than the wait saves, so blocking inline is honest.
pub const MIN_SLEEP_MS: i64 = 1_000;
/// Longest wait accepted. A month-long timer is nearly always a typo in the
/// unit, and the failure mode (a chat that resurrects itself in February) is
/// unpleasant enough to refuse.
pub const MAX_SLEEP_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// Reasons are read by a human scanning why a chat is asleep, and by the agent
/// on waking. Both want a line, not a paragraph.
pub const MAX_REASON_CHARS: usize = 200;
/// The agent's own note to itself, delivered verbatim on waking.
pub const MAX_WAKE_PROMPT_CHARS: usize = 2_000;
/// A wake this far behind schedule is reported to the agent, because the world
/// moved on without it (laptop shut, engine restarted) and any plan it made
/// before sleeping may no longer hold.
pub const OVERSLEPT_REPORT_MS: i64 = 60_000;

/// MCP / RPC request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepRequest {
    pub chat_id: String,
    /// Absolute wake time, already resolved from `duration` or `until`.
    pub wake_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_prompt: Option<String>,
}

/// A scheduled wake, as persisted and as reported back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepRecord {
    pub id: String,
    pub chat_id: String,
    /// Epoch ms the wake prompt should be delivered. With `until_chats`, the
    /// backstop: the latest the chat is woken if none of them finishes.
    pub wake_at_ms: i64,
    /// Epoch ms the sleep was requested — the "how long was I out" numerator.
    pub slept_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_prompt: Option<String>,
    /// Wake as soon as any of these chats ends a turn (see
    /// [`crate::chat_wait`]). Empty for a plain timer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub until_chats: Vec<ChatWait>,
}

impl SleepRecord {
    pub fn duration_ms(&self) -> i64 {
        (self.wake_at_ms - self.slept_at_ms).max(0)
    }

    /// "Beta (chat-bet)", "Beta (chat-bet) or Gamma (chat-gam)".
    fn chat_labels(&self) -> String {
        let labels: Vec<String> = self.until_chats.iter().map(ChatWait::label).collect();
        labels.join(" or ")
    }
}

/// Tool result: what the agent is told the moment it asks to sleep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<SleepRecord>,
    /// A pending sleep on the same chat that this call replaced or cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<SleepRecord>,
    /// True when the call was a cancellation rather than a new sleep.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
}

impl SleepResult {
    /// The text block the agent reads back. Its first job is to stop the model
    /// from "waiting" after scheduling a wait: a turn that stays open holds the
    /// process this tool exists to release, so the instruction to stop is
    /// repeated here where the model is actually looking.
    ///
    /// Its second is to say that a user reply disarms the timer
    /// (the engine's user-send hook). Nothing in the act of sleeping hints
    /// at that, and a model which assumes otherwise keeps promising to come
    /// back at a time it will never be woken at — so the caveat has to travel
    /// with the confirmation rather than only in the tool's schema.
    pub fn to_tool_text(&self, now_ms: i64) -> String {
        if self.cancelled {
            return match &self.replaced {
                Some(record) => format!(
                    "Cancelled the sleep that would have woken you {} ({}). You are awake and this turn continues normally.",
                    format_clock(record.wake_at_ms),
                    describe_gap(record.wake_at_ms - now_ms)
                ),
                None => "No sleep was scheduled for this chat, so there was nothing to cancel."
                    .to_owned(),
            };
        }
        let Some(record) = &self.scheduled else {
            return "Sleep was not scheduled.".to_owned();
        };
        let mut text = if record.until_chats.is_empty() {
            String::new()
        } else {
            format!(
                "Sleeping until {} ends its turn, or until {} ({} from now) at the latest. \
                 Zeron watches the chat and holds the wait, not you: when its turn ends you \
                 get a new prompt with its last message.\n\n\
                 END YOUR TURN NOW — say what you are waiting for and stop. Do not poll it \
                 with get_chat or wait_for_turn, do not run a shell sleep, do not keep this \
                 turn open.\n\n\
                 If the user replies before then, this sleep is cancelled and the wake will \
                 never arrive — their message supersedes it. Call sleep again if you still \
                 want it.",
                record.chat_labels(),
                format_clock(record.wake_at_ms),
                describe_gap(record.duration_ms())
            )
        };
        if text.is_empty() {
            text = format!(
                "Sleeping until {} ({} from now). Zeron holds the timer, not you.\n\n\
             END YOUR TURN NOW — say what you are waiting for and stop. Do not poll, \
             do not run a shell sleep, do not keep this turn open: nothing you do here \
             makes the wake arrive sooner, and a turn left running keeps the agent \
             process alive for the whole wait. Zeron sends you a new prompt at that time, \
             with the context below, and you pick up from there.\n\n\
             If the user replies before then, this sleep is cancelled and the wake will \
             never arrive — their message supersedes it. Do not assume the timer is still \
             armed after a reply: call sleep again if you still want it.",
                format_clock(record.wake_at_ms),
                describe_gap(record.duration_ms())
            );
        }
        if let Some(reason) = &record.reason {
            text.push_str(&format!("\n\nWaiting for: {reason}"));
        }
        if let Some(prompt) = &record.wake_prompt {
            text.push_str(&format!("\n\nYou will be handed back: {prompt}"));
        }
        if let Some(replaced) = &self.replaced {
            text.push_str(&format!(
                "\n\nThis replaced an earlier sleep set for {} — one chat has one timer.",
                format_clock(replaced.wake_at_ms)
            ));
        }
        text
    }
}

/// First words of every [`wake_prompt`]. The UI matches on this to draw the
/// wake as a chip instead of quoting boilerplate nobody typed back at the user
/// ([`wake_message`]), so the two must move together.
pub const WAKE_OPENER: &str = "Waking up.";

/// The prompt delivered into the chat when the timer fires (or when the user
/// presses Wake now and the wake is brought forward).
///
/// Written as an instruction to the agent rather than as a notification,
/// because it arrives on the prompt channel and is the only thing the model has
/// to reconstruct why it is running: the turn it slept in is over, and on a
/// cold host the process that slept is long gone.
///
/// "Asleep for" is measured against the clock, not the plan: a wake that fires
/// hours late or seconds early both report what actually elapsed, because the
/// agent's next move depends on the real gap rather than the one it asked for.
///
/// `finished` names the waited-on chats whose turns ended (empty for a timer
/// wake, and for the backstop of a sleep on chats); their last messages follow
/// the wake as delivered replies.
pub fn wake_prompt(record: &SleepRecord, now_ms: i64, finished: &[FinishedChat]) -> String {
    let slept_for = describe_gap((now_ms - record.slept_at_ms).max(0));
    let early = record.wake_at_ms - now_ms;
    let mut text = if !finished.is_empty() {
        let labels: Vec<String> = finished.iter().map(|f| f.wait.label()).collect();
        format!(
            "{WAKE_OPENER} {} ended its turn — you asked Zeron to wake you when it did. \
             You were asleep for {} and it is now {}. Its last message is below.",
            labels.join(" and "),
            slept_for,
            format_clock(now_ms)
        )
    } else if !record.until_chats.is_empty() && early < MIN_SLEEP_MS {
        format!(
            "{WAKE_OPENER} You asked Zeron to wake you when {} ended its turn, or at {} at \
             the latest. It has not finished yet: this is that backstop, and you were \
             asleep for {}. It may still be working — check it with get_chat, or sleep on \
             it again.",
            record.chat_labels(),
            format_clock(record.wake_at_ms),
            slept_for
        )
    } else if early >= MIN_SLEEP_MS {
        format!(
            "{WAKE_OPENER} You were woken early — someone pressed Wake now rather than \
             waiting out the {} you asked for, so you have been asleep for {} and it \
             is now {}. The thing you were waiting for may not have happened yet: \
             check before assuming it has.",
            describe_gap(record.duration_ms()),
            slept_for,
            format_clock(now_ms)
        )
    } else {
        format!(
            "{WAKE_OPENER} You asked Zeron to wake you at {} and it is now {} — you were asleep for {}.",
            format_clock(record.wake_at_ms),
            format_clock(now_ms),
            slept_for
        )
    };
    let late = now_ms - record.wake_at_ms;
    if finished.is_empty() && late >= OVERSLEPT_REPORT_MS {
        text.push_str(&format!(
            " This wake is {} late (the machine was asleep, or Zeron was not running), \
             so re-check anything time-sensitive rather than assuming it just fired.",
            describe_gap(late)
        ));
    }
    if let Some(reason) = &record.reason {
        text.push_str(&format!("\n\nYou said you were waiting for: {reason}"));
    }
    match &record.wake_prompt {
        Some(prompt) => text.push_str(&format!("\n\nYour note to yourself:\n{prompt}")),
        None => text.push_str(
            "\n\nCarry on with whatever you were waiting to do. If the thing you were \
             waiting for still has not happened, sleep again rather than polling.",
        ),
    }
    for chat in finished {
        text.push_str("\n\n");
        text.push_str(&reply_prompt(chat));
    }
    text
}

/// A delivered [`wake_prompt`], read back out of a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeMessage {
    /// How long the agent was actually out, as the prompt phrased it.
    pub slept_for: Option<String>,
    /// The wake came early because someone pressed Wake now.
    pub skipped: bool,
}

/// Reads a user message back as a wake, or `None` for a prompt a human wrote.
///
/// The wake prompt is a page of instructions to the model — the clock, the
/// reason, the note-to-self — and none of it was typed by the person reading
/// the transcript, so the UI draws the wake itself rather than quoting it
/// (a message badge in the desktop app). Recognition keys off
/// [`WAKE_OPENER`], which only [`wake_prompt`] writes.
pub fn wake_message(text: &str) -> Option<WakeMessage> {
    let text = text.trim_start();
    if !text.starts_with(WAKE_OPENER) {
        return None;
    }
    // The gap runs to the end of its clause, which is a full stop in one
    // phrasing ("asleep for 2 hours.") and a conjunction in the other ("asleep
    // for 2 minutes and it is now …"), so cut at whichever comes first.
    let slept_for = text
        .split_once("asleep for ")
        .and_then(|(_, rest)| {
            let end = rest
                .find(['.', ',', '\n'])
                .into_iter()
                .chain(rest.find(" and "))
                .min()
                .unwrap_or(rest.len());
            rest.get(..end)
        })
        .map(str::trim)
        .filter(|gap| !gap.is_empty())
        .map(str::to_owned);
    Some(WakeMessage {
        slept_for,
        skipped: text.contains("woken early"),
    })
}

/// Resolve and validate a sleep request into an absolute wake time.
///
/// Exactly one of `duration` / `until` is needed; both is accepted when they
/// agree on nothing (duration wins) rather than refused, since a model that
/// sends both has still said what it wants clearly enough.
pub fn resolve_wake_at(
    duration: Option<&str>,
    until: Option<&str>,
    now_ms: i64,
) -> Result<i64, String> {
    let duration_ms = duration.map(parse_duration_ms).transpose()?;
    let until_ms = until.map(parse_until_ms).transpose()?;
    resolve_wake_at_ms(duration_ms, until_ms, now_ms)
}

/// The same resolution against already-parsed millisecond inputs.
///
/// This is the form the engine uses. The grammar is checked in the harness
/// process that received the tool call, but the clock is not: `now` there is
/// whatever it was before the RPC, and a `duration` must be measured from the
/// moment the record is actually written or every sleep is quietly short.
pub fn resolve_wake_at_ms(
    duration_ms: Option<i64>,
    until_ms: Option<i64>,
    now_ms: i64,
) -> Result<i64, String> {
    let wake_at = match (duration_ms, until_ms) {
        (Some(ms), _) => now_ms.saturating_add(ms),
        (None, Some(at)) => at,
        (None, None) => return Err("duration or until is required".into()),
    };
    let gap = wake_at - now_ms;
    if gap < MIN_SLEEP_MS {
        return Err(format!(
            "that wake time is {} away — too soon to be worth parking the turn. \
             Wait inline for anything under a second, or ask for a longer sleep.",
            describe_gap(gap)
        ));
    }
    if gap > MAX_SLEEP_MS {
        return Err(format!(
            "{} is longer than the {} maximum. Check the unit, or sleep in stages.",
            describe_gap(gap),
            describe_gap(MAX_SLEEP_MS)
        ));
    }
    Ok(wake_at)
}

/// Parse a duration like `90s`, `5m`, `2h`, `1d`, or `1h30m`.
///
/// A bare number is seconds — the unit every `sleep(1)` in the world uses, and
/// the one a model reaching for this tool has in mind.
pub fn parse_duration_ms(raw: &str) -> Result<i64, String> {
    let text = raw.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Err("duration is empty".into());
    }
    if let Ok(seconds) = text.parse::<f64>() {
        return seconds_to_ms(seconds, raw);
    }

    let mut total: f64 = 0.0;
    let mut number = String::new();
    let mut unit = String::new();
    let mut parts = 0usize;
    for ch in text.chars().chain(std::iter::once('\0')) {
        if ch.is_ascii_digit() || ch == '.' {
            if !unit.is_empty() {
                total += apply_unit(&number, &unit, raw)?;
                parts += 1;
                number.clear();
                unit.clear();
            }
            number.push(ch);
            continue;
        }
        if ch == '\0' || ch.is_whitespace() {
            if !number.is_empty() && !unit.is_empty() {
                total += apply_unit(&number, &unit, raw)?;
                parts += 1;
                number.clear();
                unit.clear();
            }
            continue;
        }
        if !ch.is_ascii_alphabetic() {
            return Err(bad_duration(raw));
        }
        unit.push(ch);
    }
    if parts == 0 || !number.is_empty() {
        return Err(bad_duration(raw));
    }
    seconds_to_ms(total, raw)
}

/// Parse an absolute wake time: RFC 3339 (`2026-08-16T18:30:00Z`), a naive
/// local timestamp, or epoch milliseconds.
pub fn parse_until_ms(raw: &str) -> Result<i64, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("until is empty".into());
    }
    if let Ok(ms) = text.parse::<i64>() {
        // Seconds and milliseconds are impossible to tell apart in the
        // abstract, but not in this range: a 10-digit epoch is seconds.
        return Ok(if ms.abs() < 100_000_000_000 {
            ms * 1_000
        } else {
            ms
        });
    }
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(text) {
        return Ok(parsed.timestamp_millis());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S"))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M"))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M"))
    {
        return Ok(local_naive_to_ms(naive));
    }
    Err(format!(
        "could not read {raw:?} as a time. Use RFC 3339 (2026-08-16T18:30:00Z), \
         a local timestamp (2026-08-16 18:30), or epoch milliseconds — or pass \
         duration instead."
    ))
}

/// Trim a reason / note to something a banner and a prompt can both carry.
pub fn sanitize_note(raw: &str, field: &str, max: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} is empty"));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(format!("{field} contains invalid characters"));
    }
    let mut out: String = trimmed.chars().take(max).collect();
    if out.chars().count() == max && trimmed.chars().count() > max {
        out.push('…');
    }
    Ok(out)
}

/// "2 hours", "45 minutes", "3 days" — for prose, not for parsing back.
pub fn describe_gap(ms: i64) -> String {
    let seconds = ms.abs() / 1_000;
    let plural = |n: i64, unit: &str| {
        if n == 1 {
            format!("1 {unit}")
        } else {
            format!("{n} {unit}s")
        }
    };
    if seconds < 90 {
        return plural(seconds.max(0), "second");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return plural(minutes, "minute");
    }
    let hours = minutes / 60;
    if hours < 36 {
        let rest = minutes % 60;
        if rest == 0 {
            return plural(hours, "hour");
        }
        return format!("{} {}", plural(hours, "hour"), plural(rest, "minute"));
    }
    plural(hours / 24, "day")
}

/// Local wall-clock rendering — the agent's user reads these, and they think in
/// the timezone their laptop is in.
pub fn format_clock(ms: i64) -> String {
    let Some(utc) = chrono::DateTime::from_timestamp_millis(ms) else {
        return "an unrepresentable time".to_owned();
    };
    let local = utc.with_timezone(&chrono::Local);
    local.format("%H:%M on %a %-d %b (%Z)").to_string()
}

fn local_naive_to_ms(naive: chrono::NaiveDateTime) -> i64 {
    use chrono::TimeZone;
    match chrono::Local.from_local_datetime(&naive) {
        // A clock-change gap or fold: either reading is a minute or two out at
        // worst, which no sleep of this length cares about.
        chrono::LocalResult::None => naive.and_utc().timestamp_millis(),
        chrono::LocalResult::Single(dt) => dt.timestamp_millis(),
        chrono::LocalResult::Ambiguous(dt, _) => dt.timestamp_millis(),
    }
}

fn apply_unit(number: &str, unit: &str, raw: &str) -> Result<f64, String> {
    let value: f64 = number.parse().map_err(|_| bad_duration(raw))?;
    let seconds = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600.0,
        "d" | "day" | "days" => 86_400.0,
        // Deliberately absent: `w`, `mo`, `y`. All exceed the maximum, so
        // accepting them would only produce a confusing second error.
        _ => return Err(bad_duration(raw)),
    };
    Ok(value * seconds)
}

fn seconds_to_ms(seconds: f64, raw: &str) -> Result<i64, String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(bad_duration(raw));
    }
    Ok((seconds * 1_000.0).round() as i64)
}

fn bad_duration(raw: &str) -> String {
    format!(
        "could not read {raw:?} as a duration. Use a number and a unit — \
         30s, 5m, 2h, 1d, or 1h30m. A bare number means seconds."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_in_the_units_models_reach_for() {
        assert_eq!(parse_duration_ms("30s").unwrap(), 30_000);
        assert_eq!(parse_duration_ms("5m").unwrap(), 300_000);
        assert_eq!(parse_duration_ms("2h").unwrap(), 7_200_000);
        assert_eq!(parse_duration_ms("1d").unwrap(), 86_400_000);
        assert_eq!(parse_duration_ms(" 45 MINUTES ").unwrap(), 2_700_000);
        assert_eq!(parse_duration_ms("1h30m").unwrap(), 5_400_000);
        assert_eq!(parse_duration_ms("1h 30m").unwrap(), 5_400_000);
        assert_eq!(parse_duration_ms("0.5h").unwrap(), 1_800_000);
        // A bare number is seconds, like every other sleep the model has met.
        assert_eq!(parse_duration_ms("90").unwrap(), 90_000);

        assert!(parse_duration_ms("").is_err());
        assert!(parse_duration_ms("soon").is_err());
        assert!(parse_duration_ms("5 fortnights").is_err());
        assert!(parse_duration_ms("-5m").is_err());
        assert!(parse_duration_ms("5m3").is_err());
    }

    #[test]
    fn until_reads_rfc3339_local_and_epochs() {
        let rfc = parse_until_ms("2026-08-16T18:30:00Z").unwrap();
        assert_eq!(rfc, 1_786_905_000_000);
        assert_eq!(parse_until_ms("1786905000000").unwrap(), rfc);
        assert_eq!(parse_until_ms("1786905000").unwrap(), rfc, "seconds widen");
        assert!(parse_until_ms("2026-08-16 18:30").is_ok());
        assert!(parse_until_ms("next tuesday").is_err());
    }

    #[test]
    fn resolve_enforces_both_ends_of_the_range() {
        let now = 1_786_905_000_000; // 2026-08-16T18:30:00Z
        assert_eq!(
            resolve_wake_at(Some("2h"), None, now).unwrap(),
            now + 7_200_000
        );
        assert_eq!(
            resolve_wake_at(None, Some("2026-08-16T20:30:00Z"), now).unwrap(),
            now + 7_200_000
        );
        // Duration wins when a confused caller sends both.
        assert_eq!(
            resolve_wake_at(Some("1m"), Some("2026-08-16T20:30:00Z"), now).unwrap(),
            now + 60_000
        );

        assert!(resolve_wake_at(None, None, now).is_err());
        assert!(
            resolve_wake_at(Some("100ms"), None, now).is_err(),
            "too soon"
        );
        assert!(resolve_wake_at(Some("30d"), None, now).is_err(), "too long");
        let past = resolve_wake_at(None, Some("2020-01-01T00:00:00Z"), now);
        assert!(past.is_err(), "a wake time in the past is a mistake");
    }

    #[test]
    fn gaps_read_as_prose() {
        assert_eq!(describe_gap(1_000), "1 second");
        assert_eq!(describe_gap(45_000), "45 seconds");
        assert_eq!(describe_gap(300_000), "5 minutes");
        assert_eq!(describe_gap(3_600_000), "1 hour");
        assert_eq!(describe_gap(5_400_000), "1 hour 30 minutes");
        assert_eq!(describe_gap(3 * 86_400_000), "3 days");
    }

    fn record(now: i64, gap: i64) -> SleepRecord {
        SleepRecord {
            id: "sleep-1".into(),
            chat_id: "chat-1".into(),
            wake_at_ms: now + gap,
            slept_at_ms: now,
            reason: Some("the deploy to finish".into()),
            wake_prompt: None,
            until_chats: Vec::new(),
        }
    }

    /// The tool's reply is the only place the model is looking when it decides
    /// what to do next, so the "stop now" instruction has to live there.
    #[test]
    fn tool_text_tells_the_agent_to_end_the_turn() {
        let now = 1_787_250_600_000;
        let result = SleepResult {
            scheduled: Some(record(now, 7_200_000)),
            replaced: None,
            cancelled: false,
        };
        let text = result.to_tool_text(now);
        assert!(text.contains("END YOUR TURN NOW"), "{text}");
        assert!(text.contains("2 hours"), "{text}");
        assert!(text.contains("the deploy to finish"), "{text}");
        assert!(text.contains("do not run a shell sleep"), "{text}");
    }

    /// The confirmation is also where the agent has to learn that answering the
    /// user disarms the timer, because it will not be looking at the schema
    /// again by the time the follow-up arrives.
    #[test]
    fn tool_text_warns_that_a_user_reply_cancels_the_wake() {
        let now = 1_787_250_600_000;
        let text = SleepResult {
            scheduled: Some(record(now, 7_200_000)),
            replaced: None,
            cancelled: false,
        }
        .to_tool_text(now);
        assert!(text.contains("If the user replies before then"), "{text}");
        assert!(text.contains("call sleep again"), "{text}");
    }

    #[test]
    fn cancelling_reports_what_it_undid() {
        let now = 1_787_250_600_000;
        let result = SleepResult {
            scheduled: None,
            replaced: Some(record(now - 60_000, 7_200_000)),
            cancelled: true,
        };
        let text = result.to_tool_text(now);
        assert!(text.contains("Cancelled"), "{text}");

        let nothing = SleepResult {
            scheduled: None,
            replaced: None,
            cancelled: true,
        };
        assert!(nothing.to_tool_text(now).contains("nothing to cancel"));
    }

    /// The waking agent has no memory of the turn that slept — on a cold host
    /// the process is gone entirely — so the prompt has to carry the why.
    #[test]
    fn wake_prompt_carries_the_reason_and_the_clock() {
        let now = 1_787_250_600_000;
        let mut r = record(now - 7_200_000, 7_200_000);
        let text = wake_prompt(&r, now, &[]);
        assert!(text.contains("Waking up"), "{text}");
        assert!(text.contains("2 hours"), "{text}");
        assert!(text.contains("the deploy to finish"), "{text}");
        assert!(text.contains("sleep again rather than polling"), "{text}");

        r.wake_prompt = Some("Re-run the smoke tests".into());
        let text = wake_prompt(&r, now, &[]);
        assert!(text.contains("Re-run the smoke tests"), "{text}");
    }

    /// A wake that fires hours late looks identical to one that fired on time
    /// unless it says so, and the agent's plan may depend on the difference.
    #[test]
    fn a_late_wake_says_how_late() {
        let now = 1_787_250_600_000;
        let r = record(now - 8_000_000, 3_600_000);
        let text = wake_prompt(&r, now, &[]);
        assert!(text.contains("late"), "{text}");
        assert!(text.contains("re-check anything time-sensitive"), "{text}");

        let on_time = record(now - 3_600_000, 3_600_000);
        assert!(!wake_prompt(&on_time, now, &[]).contains("late"));
    }

    /// Wake now brings the wake forward, and the prompt has to say so: an agent
    /// told it slept two hours when it slept two minutes will assume the thing
    /// it was waiting for is done.
    #[test]
    fn an_early_wake_says_it_was_skipped() {
        let now = 1_787_250_600_000;
        let r = record(now - 120_000, 7_200_000);
        let text = wake_prompt(&r, now, &[]);
        assert!(text.contains("woken early"), "{text}");
        assert!(text.contains("pressed Wake now"), "{text}");
        assert!(text.contains("asleep for 2 minutes"), "{text}");
        assert!(text.contains("2 hours"), "the plan is still named: {text}");
        assert!(!text.contains("late"), "{text}");
    }

    /// The transcript draws the wake as a chip, which only works while this
    /// recognizer and [`wake_prompt`] agree on the wording.
    #[test]
    fn a_delivered_wake_reads_back_as_a_wake() {
        let now = 1_787_250_600_000;
        let on_time = wake_message(&wake_prompt(&record(now - 7_200_000, 7_200_000), now, &[]))
            .expect("a timer wake is a wake");
        assert_eq!(on_time.slept_for.as_deref(), Some("2 hours"));
        assert!(!on_time.skipped);

        let early = wake_message(&wake_prompt(&record(now - 120_000, 7_200_000), now, &[]))
            .expect("a skipped wake is a wake");
        assert_eq!(early.slept_for.as_deref(), Some("2 minutes"));
        assert!(early.skipped);

        // A human talking about waking up is still a message.
        assert_eq!(wake_message("Waking up now, are you there?"), None);
        assert_eq!(wake_message("did the sleep fire?"), None);
    }

    fn waiting_on_worker(now: i64, gap: i64) -> SleepRecord {
        SleepRecord {
            until_chats: vec![ChatWait {
                chat_id: "chat-worker-1".into(),
                title: Some("t-1".into()),
                baseline: None,
                never_ran: false,
            }],
            ..record(now, gap)
        }
    }

    /// A chat wait names the chat in the confirmation, keeps the stop-now and
    /// reply-cancels rules, and warns off the polling tools it replaces.
    #[test]
    fn tool_text_for_a_chat_wait_names_the_chat_and_the_backstop() {
        let now = 1_787_250_600_000;
        let text = SleepResult {
            scheduled: Some(waiting_on_worker(now, 7_200_000)),
            replaced: None,
            cancelled: false,
        }
        .to_tool_text(now);
        assert!(
            text.contains("until t-1 (chat-wor) ends its turn"),
            "{text}"
        );
        assert!(text.contains("at the latest"), "{text}");
        assert!(text.contains("END YOUR TURN NOW"), "{text}");
        assert!(text.contains("wait_for_turn"), "{text}");
        assert!(text.contains("If the user replies before then"), "{text}");
    }

    /// The waking agent gets who finished and what they said, and the
    /// transcript still draws it as a wake.
    #[test]
    fn a_chat_wake_carries_the_finished_chats_last_message() {
        let now = 1_787_250_600_000;
        let r = waiting_on_worker(now - 300_000, 7_200_000);
        let finished = FinishedChat {
            wait: r.until_chats[0].clone(),
            end: crate::chat_wait::TurnEnd::Completed,
            reply: Some("## Report\nAll tests pass.".into()),
        };
        let text = wake_prompt(&r, now, std::slice::from_ref(&finished));
        assert!(text.contains("t-1 (chat-wor) ended its turn"), "{text}");
        assert!(text.contains("All tests pass."), "{text}");
        assert!(text.contains("[Reply from Zeron chat t-1"), "{text}");
        assert!(!text.contains("late"), "{text}");
        let wake = wake_message(&text).expect("still a wake");
        assert_eq!(wake.slept_for.as_deref(), Some("5 minutes"));
        assert!(!wake.skipped);
    }

    #[test]
    fn the_backstop_says_the_chat_has_not_finished() {
        let now = 1_787_250_600_000;
        let r = waiting_on_worker(now - 7_200_000, 7_200_000);
        let text = wake_prompt(&r, now, &[]);
        assert!(text.contains("It has not finished yet"), "{text}");
        assert!(text.contains("check it with get_chat"), "{text}");
        assert_eq!(
            wake_message(&text).and_then(|w| w.slept_for).as_deref(),
            Some("2 hours")
        );
    }

    #[test]
    fn notes_are_trimmed_and_bounded() {
        let long = "x".repeat(MAX_REASON_CHARS + 50);
        let out = sanitize_note(&long, "reason", MAX_REASON_CHARS).unwrap();
        assert!(out.ends_with('…'));
        assert!(sanitize_note("  ", "reason", MAX_REASON_CHARS).is_err());
        assert!(sanitize_note("a\0b", "reason", MAX_REASON_CHARS).is_err());
        // Notes to self are allowed to be multi-line.
        assert!(sanitize_note("one\ntwo", "wakePrompt", MAX_WAKE_PROMPT_CHARS).is_ok());
    }
}
