//! Computer-use wire types: the action vocabulary an agent can ask for, and
//! the screenshot it gets back.
//!
//! Parsing lives here rather than in the tool layer because the errors are
//! read by a model that will retry: every rejection names the field and the
//! shape that would have worked.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A batch is capped so one call cannot occupy the desktop indefinitely, and
/// so the screenshot that follows still describes something recognisable.
pub const MAX_ACTIONS: usize = 20;
pub const MAX_TEXT_LEN: usize = 4_000;
pub const MAX_WAIT_MS: u64 = 10_000;
pub const MAX_KEY_REPEAT: u8 = 20;

/// Smallest region worth cropping to, in screenshot pixels. Below this a crop
/// is almost certainly a coordinate mistake rather than an intent to read
/// something.
pub const MIN_REGION_EDGE: f64 = 16.0;

/// A rectangle of a screenshot, in that screenshot's own pixels.
///
/// Cropping is how small text is read: the full screen is delivered small
/// enough that nothing downstream resizes it, so detail comes from looking at
/// less of the screen rather than from a bigger picture.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ComputerRegion {
    /// # Errors
    ///
    /// Returns a message naming the offending field and what would have worked.
    pub fn validate(&self) -> Result<(), String> {
        let values = [self.x, self.y, self.width, self.height];
        if values.into_iter().any(|value| !value.is_finite()) {
            return Err("region x, y, width and height must all be numbers".to_owned());
        }
        if self.width < MIN_REGION_EDGE || self.height < MIN_REGION_EDGE {
            return Err(format!(
                "region is {:.0}x{:.0}; both edges must be at least {MIN_REGION_EDGE:.0} pixels",
                self.width, self.height
            ));
        }
        if self.x < 0.0 || self.y < 0.0 {
            return Err("region x and y must be inside the screenshot, so not negative".to_owned());
        }
        Ok(())
    }
}

/// One step of a computer-use batch. Coordinates are pixels in the most recent
/// screenshot of the same display, with the origin at its top-left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ComputerAction {
    /// Take a picture and do nothing else. With a region, crop to it and show
    /// that part at a larger scale, which is how small text becomes legible.
    Screenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<ComputerRegion>,
    },
    /// Move the pointer, e.g. to reveal a hover state.
    Move { x: f64, y: f64 },
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: String,
        #[serde(default)]
        count: u8,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Drag {
        x: f64,
        y: f64,
        /// The tool schema spells it `toX`; both are accepted.
        #[serde(alias = "toX")]
        to_x: f64,
        #[serde(alias = "toY")]
        to_y: f64,
        #[serde(default)]
        button: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Scroll {
        x: f64,
        y: f64,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    /// Type literal text into whatever holds focus.
    Type { text: String },
    /// Press a chord such as `cmd+s` or `return`.
    Key {
        key: String,
        #[serde(default)]
        count: u8,
    },
    /// Let the screen settle, e.g. while a page loads.
    Wait { ms: u64 },
    /// Launch or focus an application by name or bundle identifier.
    Launch { app: String },
    /// Open a URL in its default handler — a web page lands in the default
    /// browser without touching the address bar.
    Open { url: String },
}

impl ComputerAction {
    /// A short description of what this step will do, used to narrate the
    /// batch back to the caller.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Screenshot { region: None } => "screenshot".to_owned(),
            Self::Screenshot {
                region: Some(region),
            } => format!(
                "screenshot of {:.0},{:.0} {:.0}x{:.0}",
                region.x, region.y, region.width, region.height
            ),
            Self::Move { x, y } => format!("move to {x:.0},{y:.0}"),
            Self::Click {
                x,
                y,
                button,
                count,
                modifiers,
            } => {
                let button = if button.is_empty() { "left" } else { button };
                let count = if *count == 0 { 1 } else { *count };
                let held = if modifiers.is_empty() {
                    String::new()
                } else {
                    format!(" holding {}", modifiers.join("+"))
                };
                format!("{button} click x{count} at {x:.0},{y:.0}{held}")
            }
            Self::Drag {
                x, y, to_x, to_y, ..
            } => {
                format!("drag {x:.0},{y:.0} to {to_x:.0},{to_y:.0}")
            }
            Self::Scroll { x, y, dx, dy } => format!("scroll {dx},{dy} at {x:.0},{y:.0}"),
            Self::Type { text } => format!("type {} characters", text.chars().count()),
            Self::Key { key, count } => {
                let count = if *count == 0 { 1 } else { *count };
                if count == 1 {
                    format!("press {key}")
                } else {
                    format!("press {key} x{count}")
                }
            }
            Self::Wait { ms } => format!("wait {ms}ms"),
            Self::Launch { app } => format!("launch {app}"),
            Self::Open { url } => format!("open {url}"),
        }
    }

    /// Whether this step changes the machine's state, as opposed to merely
    /// looking at it or waiting.
    #[must_use]
    pub const fn is_mutating(&self) -> bool {
        !matches!(
            self,
            Self::Screenshot { .. } | Self::Wait { .. } | Self::Move { .. }
        )
    }

    /// Where this step aimed the pointer, when it aimed it anywhere. Used to
    /// check afterwards that the pointer arrived.
    #[must_use]
    pub const fn pointer_target(&self) -> Option<(f64, f64)> {
        match self {
            Self::Move { x, y } | Self::Click { x, y, .. } => Some((*x, *y)),
            Self::Drag { to_x, to_y, .. } => Some((*to_x, *to_y)),
            _ => None,
        }
    }

    /// Checks ranges that the platform layer would otherwise discover late.
    ///
    /// # Errors
    ///
    /// Returns a message naming the offending field and its accepted range.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Screenshot {
                region: Some(region),
            } => region.validate(),
            Self::Click { count, .. } if *count > 3 => Err(format!(
                "click count {count} is out of range; expected 1 to 3"
            )),
            Self::Key { key, count } => {
                if key.trim().is_empty() {
                    Err("key is required, e.g. \"cmd+s\" or \"return\"".to_owned())
                } else if *count > MAX_KEY_REPEAT {
                    Err(format!(
                        "key count {count} is out of range; expected 1 to {MAX_KEY_REPEAT}"
                    ))
                } else {
                    Ok(())
                }
            }
            Self::Type { text } => {
                if text.is_empty() {
                    Err("text is required and cannot be empty".to_owned())
                } else if text.len() > MAX_TEXT_LEN {
                    Err(format!(
                        "text is {} bytes; the limit is {MAX_TEXT_LEN}. Type it in several steps",
                        text.len()
                    ))
                } else {
                    Ok(())
                }
            }
            Self::Wait { ms } if *ms > MAX_WAIT_MS => Err(format!(
                "wait {ms}ms is longer than the {MAX_WAIT_MS}ms limit; take a screenshot and wait again"
            )),
            Self::Launch { app } if app.trim().is_empty() => {
                Err("app is required, e.g. \"Safari\"".to_owned())
            }
            Self::Open { url } => {
                let url = url.trim();
                if url.is_empty() {
                    Err("url is required, e.g. \"https://example.com\"".to_owned())
                } else if !url.starts_with("http://") && !url.starts_with("https://") {
                    Err(format!(
                        "url must start with http:// or https://; got {url:?}"
                    ))
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }
}

/// A batch of actions, run in order against one display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerActionRequest {
    pub actions: Vec<ComputerAction>,
    /// `None` uses the display the last screenshot came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<u32>,
    /// Milliseconds to let the screen settle before the closing screenshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_ms: Option<u64>,
}

impl ComputerActionRequest {
    /// Reads a batch from the arguments an MCP client sent.
    ///
    /// Accepts a single action object as shorthand for a one-step batch, since
    /// that is what a model reaches for when it only wants to click once.
    ///
    /// # Errors
    ///
    /// Returns a message describing the first problem found.
    pub fn from_arguments(arguments: &Value) -> Result<Self, String> {
        let object = arguments
            .as_object()
            .ok_or_else(|| "arguments must be an object".to_owned())?;

        let actions = match object.get("actions") {
            Some(Value::Array(items)) => items.clone(),
            Some(Value::Object(_)) => vec![object["actions"].clone()],
            Some(other) => {
                return Err(format!(
                    "actions must be an array of steps, got {}",
                    kind_of(other)
                ));
            }
            // Shorthand: the arguments object is itself a single action.
            None if object.contains_key("action") => vec![arguments.clone()],
            None => {
                return Err(
                    "actions is required, e.g. {\"actions\":[{\"action\":\"click\",\"x\":100,\"y\":200}]}"
                        .to_owned(),
                );
            }
        };

        if actions.is_empty() {
            return Err("actions cannot be empty".to_owned());
        }
        if actions.len() > MAX_ACTIONS {
            return Err(format!(
                "a batch may hold at most {MAX_ACTIONS} actions; got {}. Split it and look at the \
                 screen in between",
                actions.len()
            ));
        }

        let parsed = actions
            .iter()
            .enumerate()
            .map(|(index, value)| {
                parse_action(value).map_err(|error| format!("action {index}: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            actions: parsed,
            display_id: object
                .get("displayId")
                .and_then(Value::as_u64)
                .and_then(|id| u32::try_from(id).ok()),
            settle_ms: object
                .get("settleMs")
                .and_then(Value::as_u64)
                .map(|ms| ms.min(MAX_WAIT_MS)),
        })
    }
}

fn parse_action(value: &Value) -> Result<ComputerAction, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("must be an object, got {}", kind_of(value)))?;
    let name = object
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            "is missing \"action\"; expected one of screenshot, move, click, drag, scroll, type, \
             key, wait, launch, open"
                .to_owned()
        })?;

    let action: ComputerAction = serde_json::from_value(value.clone()).map_err(|error| {
        format!("could not read a {name:?} step: {error}. Check the field names and types")
    })?;
    action.validate()?;
    Ok(action)
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// A screenshot, and everything needed to address it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerShot {
    pub display_id: u32,
    /// Absolute path to the PNG on the machine running the desktop.
    pub path: String,
    /// Image size in pixels: the coordinate space for every action.
    pub width: u32,
    pub height: u32,
    /// The part of the display this shows, in the pixels of the full-screen
    /// shot it was cropped from. Absent for a full-screen shot.
    ///
    /// Present means the picture is a crop, and the coordinates addressing it
    /// belong to the crop, not to the screen it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<ComputerRegion>,
    /// Cursor position in image pixels, absent when it is on another display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_x: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_y: Option<u32>,
    /// The application holding focus when this was taken, as
    /// `App — Window title`. Keystrokes go to this app, so a caller should
    /// check it before typing rather than trusting what it remembers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_app: Option<String>,
    /// The PNG itself, for transports that can carry a picture rather than a
    /// path — an agent on the far side of an RPC socket cannot open the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
}

/// What a batch did, and what the screen looked like afterwards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerActionOutcome {
    /// One line per completed step, in order.
    pub performed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot: Option<ComputerShot>,
    /// Set when the batch appeared to work but the closing screenshot
    /// disagrees — most usefully when the pointer did not end up where it was
    /// sent, which means coordinates are being read against the wrong picture
    /// and every later click in the session will miss the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// A running application and the windows it has on screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerApp {
    pub name: String,
    pub pid: i32,
    pub windows: Vec<ComputerWindow>,
}

/// A window's frame, in the pixel space of a screenshot of its display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerWindow {
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Who is driving the desktop right now, as reported to everyone else.
///
/// The pointer and keyboard focus are one shared resource: two agents
/// interleaving clicks produce a session neither of them can reason about.
/// The holder is named so a refusal can say who to wait for, and aged so a
/// caller can judge whether the hold is live work or a leftover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerHolder {
    /// Opaque id of the MCP server process acting — one per agent.
    pub holder_id: String,
    /// The chat the holder belongs to, when it said so. Subagents share
    /// their parent chat's id, so two holders can name the same chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// How long the holder has had the desktop, in milliseconds.
    pub held_for_ms: i64,
    /// Milliseconds since the holder last acted. The lease lapses on its own
    /// once this passes the idle limit, so a large number here means the
    /// desktop is about to be free.
    pub idle_for_ms: i64,
}

/// What the unlock learned from the engine: whether the user approved, and
/// whether someone else is already driving, so the instructions can say so up
/// front.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUnlockStatus {
    /// Whether the user approved this chat. False means the gate must stay
    /// closed and no computer-use tool other than the unlock may be called.
    #[serde(default)]
    pub granted: bool,
    /// Why approval was not granted (denied, timed out, turn ended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Another agent currently holding the desktop, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<ComputerHolder>,
}

/// Longest unlock reason the approval prompt shows.
pub const MAX_REASON_CHARS: usize = 600;

/// An unlock reason as the user will read it: whitespace collapsed, bounded.
///
/// # Errors
///
/// Returns a message when no reason was given.
pub fn normalize_reason(raw: Option<&str>) -> Result<String, String> {
    let flat = raw
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flat.is_empty() {
        return Err(
            "reason is required: explain the GUI-only need and the code-first alternatives tried"
                .to_owned(),
        );
    }
    Ok(flat.chars().take(MAX_REASON_CHARS).collect())
}

/// One agent's open request for computer-use approval, as the host's desktop
/// UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerApprovalRequest {
    pub request_id: String,
    pub chat_id: String,
    /// The agent's stated need, already normalized.
    pub reason: String,
    pub requested_at_ms: i64,
}

/// `WatchComputerUse` frames: open requests (oldest first) and the chats the
/// user has approved on this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseState {
    #[serde(default)]
    pub pending: Vec<ComputerApprovalRequest>,
    #[serde(default)]
    pub approved: Vec<String>,
}

/// The outcome of waiting for the desktop to be free.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerWaitResult {
    /// Whether the desktop is free for this caller now.
    pub free: bool,
    /// How long the wait actually took, in milliseconds.
    pub waited_ms: i64,
    /// Who still holds it, when the wait timed out instead of freeing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<ComputerHolder>,
}

/// The two grants computer use needs, reported separately because they are
/// granted in different panes and fail in different ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerPermissions {
    /// Screen recording: without it there is nothing to look at.
    pub screen_recording: bool,
    /// Accessibility: without it input is silently discarded.
    pub accessibility: bool,
}

impl ComputerPermissions {
    #[must_use]
    pub const fn is_ready(self) -> bool {
        self.screen_recording && self.accessibility
    }

    /// What the user has to do, phrased so an agent can relay it verbatim.
    #[must_use]
    pub fn blocking_message(self) -> Option<String> {
        match (self.screen_recording, self.accessibility) {
            (true, true) => None,
            (false, true) => Some(
                "Screen Recording permission is missing. Grant it to Zeron in System Settings › \
                 Privacy & Security › Screen & System Audio Recording, then try again."
                    .to_owned(),
            ),
            (true, false) => Some(
                "Accessibility permission is missing. Grant it to Zeron in System Settings › \
                 Privacy & Security › Accessibility, then try again."
                    .to_owned(),
            ),
            (false, false) => Some(
                "Screen Recording and Accessibility permissions are both missing. Grant them to \
                 Zeron in System Settings › Privacy & Security, then try again."
                    .to_owned(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_a_batch_of_steps() {
        let request = ComputerActionRequest::from_arguments(&json!({
            "actions": [
                {"action": "click", "x": 100, "y": 200},
                {"action": "type", "text": "hello"},
                {"action": "key", "key": "return"},
            ],
            "displayId": 3,
            "settleMs": 500,
        }))
        .expect("batch");

        assert_eq!(request.display_id, Some(3));
        assert_eq!(request.settle_ms, Some(500));
        assert_eq!(request.actions.len(), 3);
        assert_eq!(
            request.actions[0],
            ComputerAction::Click {
                x: 100.0,
                y: 200.0,
                button: String::new(),
                count: 0,
                modifiers: Vec::new(),
            }
        );
    }

    #[test]
    fn accepts_a_bare_action_as_a_one_step_batch() {
        let request =
            ComputerActionRequest::from_arguments(&json!({"action": "screenshot"})).expect("shot");
        assert_eq!(
            request.actions,
            vec![ComputerAction::Screenshot { region: None }]
        );
    }

    #[test]
    fn reads_a_region_and_refuses_a_nonsensical_one() {
        let request = ComputerActionRequest::from_arguments(&json!({
            "actions": [{
                "action": "screenshot",
                "region": {"x": 40, "y": 60, "width": 300, "height": 200},
            }]
        }))
        .expect("region");
        assert_eq!(
            request.actions[0],
            ComputerAction::Screenshot {
                region: Some(ComputerRegion {
                    x: 40.0,
                    y: 60.0,
                    width: 300.0,
                    height: 200.0,
                })
            }
        );

        // A region smaller than a checkbox is a coordinate slip, not an intent.
        let error = ComputerActionRequest::from_arguments(&json!({
            "actions": [{
                "action": "screenshot",
                "region": {"x": 0, "y": 0, "width": 4, "height": 4},
            }]
        }))
        .expect_err("too small");
        assert!(error.contains("16"), "{error}");

        let error = ComputerActionRequest::from_arguments(&json!({
            "actions": [{
                "action": "screenshot",
                "region": {"x": -5, "y": 0, "width": 100, "height": 100},
            }]
        }))
        .expect_err("off the top-left");
        assert!(error.contains("negative"), "{error}");
    }

    #[test]
    fn reports_where_a_step_aimed_the_pointer() {
        assert_eq!(
            ComputerAction::Click {
                x: 12.0,
                y: 34.0,
                button: String::new(),
                count: 1,
                modifiers: Vec::new(),
            }
            .pointer_target(),
            Some((12.0, 34.0))
        );
        // A drag ends where it is dropped, which is where the pointer will be.
        assert_eq!(
            ComputerAction::Drag {
                x: 1.0,
                y: 2.0,
                to_x: 90.0,
                to_y: 80.0,
                button: String::new(),
                modifiers: Vec::new(),
            }
            .pointer_target(),
            Some((90.0, 80.0))
        );
        assert_eq!(
            ComputerAction::Type {
                text: "hi".to_owned()
            }
            .pointer_target(),
            None
        );
    }

    #[test]
    fn a_drag_reads_the_schema_spelling_too() {
        for arguments in [
            json!({"action": "drag", "x": 1, "y": 2, "toX": 30, "toY": 40}),
            json!({"action": "drag", "x": 1, "y": 2, "to_x": 30, "to_y": 40}),
        ] {
            let request = ComputerActionRequest::from_arguments(&arguments).expect("drag");
            assert_eq!(request.actions[0].pointer_target(), Some((30.0, 40.0)));
        }
    }

    #[test]
    fn opens_a_url_and_refuses_anything_that_is_not_one() {
        let request = ComputerActionRequest::from_arguments(&json!({
            "actions": [{"action": "open", "url": "https://example.com/file.dmg"}]
        }))
        .expect("open");
        assert_eq!(
            request.actions[0],
            ComputerAction::Open {
                url: "https://example.com/file.dmg".to_owned()
            }
        );
        assert!(request.actions[0].is_mutating());
        assert_eq!(
            request.actions[0].summary(),
            "open https://example.com/file.dmg"
        );

        // A scheme the OS would hand to who-knows-what is refused up front.
        let error = ComputerActionRequest::from_arguments(&json!({
            "actions": [{"action": "open", "url": "file:///etc/passwd"}]
        }))
        .expect_err("not a web url");
        assert!(error.contains("http"), "{error}");

        assert!(
            ComputerActionRequest::from_arguments(
                &json!({"actions": [{"action": "open", "url": "  "}]})
            )
            .is_err()
        );
    }

    #[test]
    fn names_the_step_that_failed() {
        let error = ComputerActionRequest::from_arguments(&json!({
            "actions": [
                {"action": "click", "x": 1, "y": 2},
                {"action": "type"},
            ]
        }))
        .expect_err("missing text");
        assert!(error.starts_with("action 1:"), "{error}");
    }

    #[test]
    fn rejects_unknown_actions_and_missing_names() {
        let error =
            ComputerActionRequest::from_arguments(&json!({"actions": [{"action": "teleport"}]}))
                .expect_err("unknown action");
        assert!(error.contains("teleport"), "{error}");

        let error = ComputerActionRequest::from_arguments(&json!({"actions": [{"x": 1}]}))
            .expect_err("no action name");
        assert!(error.contains("screenshot"), "{error}");
    }

    #[test]
    fn enforces_batch_and_field_limits() {
        let many: Vec<Value> = (0..MAX_ACTIONS + 1)
            .map(|_| json!({"action": "screenshot"}))
            .collect();
        let error = ComputerActionRequest::from_arguments(&json!({"actions": many}))
            .expect_err("too many actions");
        assert!(error.contains(&MAX_ACTIONS.to_string()), "{error}");

        assert!(ComputerActionRequest::from_arguments(&json!({"actions": []})).is_err());
        assert!(
            ComputerActionRequest::from_arguments(
                &json!({"actions": [{"action": "wait", "ms": MAX_WAIT_MS + 1}]})
            )
            .is_err()
        );
        assert!(
            ComputerActionRequest::from_arguments(
                &json!({"actions": [{"action": "click", "x": 1, "y": 2, "count": 9}]})
            )
            .is_err()
        );
        assert!(
            ComputerActionRequest::from_arguments(
                &json!({"actions": [{"action": "type", "text": "x".repeat(MAX_TEXT_LEN + 1)}]})
            )
            .is_err()
        );
    }

    #[test]
    fn separates_looking_from_changing() {
        assert!(!ComputerAction::Screenshot { region: None }.is_mutating());
        assert!(!ComputerAction::Wait { ms: 10 }.is_mutating());
        assert!(!ComputerAction::Move { x: 1.0, y: 1.0 }.is_mutating());
        assert!(
            ComputerAction::Key {
                key: "return".into(),
                count: 1
            }
            .is_mutating()
        );
    }

    #[test]
    fn summaries_read_like_a_log() {
        let request = ComputerActionRequest::from_arguments(&json!({
            "actions": [
                {"action": "click", "x": 10, "y": 20, "modifiers": ["cmd"]},
                {"action": "type", "text": "hi"},
                {"action": "wait", "ms": 250},
            ]
        }))
        .expect("batch");
        let summaries: Vec<String> = request
            .actions
            .iter()
            .map(ComputerAction::summary)
            .collect();
        assert_eq!(
            summaries,
            vec![
                "left click x1 at 10,20 holding cmd".to_owned(),
                "type 2 characters".to_owned(),
                "wait 250ms".to_owned(),
            ]
        );
    }

    #[test]
    fn a_reason_is_required_flattened_and_bounded() {
        assert!(normalize_reason(None).is_err());
        assert!(normalize_reason(Some("  \n ")).is_err());
        assert_eq!(
            normalize_reason(Some(" drag\n\tthe  window ")).unwrap(),
            "drag the window"
        );
        let long = "x".repeat(MAX_REASON_CHARS + 50);
        assert_eq!(
            normalize_reason(Some(&long)).unwrap().chars().count(),
            MAX_REASON_CHARS
        );
    }

    #[test]
    fn permission_messages_name_the_missing_grant() {
        let ready = ComputerPermissions {
            screen_recording: true,
            accessibility: true,
        };
        assert!(ready.is_ready());
        assert_eq!(ready.blocking_message(), None);

        let no_input = ComputerPermissions {
            screen_recording: true,
            accessibility: false,
        };
        assert!(!no_input.is_ready());
        assert!(
            no_input
                .blocking_message()
                .expect("message")
                .contains("Accessibility")
        );

        let neither = ComputerPermissions {
            screen_recording: false,
            accessibility: false,
        };
        let message = neither.blocking_message().expect("message");
        assert!(message.contains("Screen Recording"), "{message}");
        assert!(message.contains("Accessibility"), "{message}");
    }
}
