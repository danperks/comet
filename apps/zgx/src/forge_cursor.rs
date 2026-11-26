//! Forge (`cursor-source`, `cursor-cli-login`): a device's Cursor, for
//! Settings → Providers → Cursor's settings (ui/account/forge_cursor.luau,
//! ui/screens/settings/forge_cursor.luau): which source its new Cursor
//! chats start on (the pinned Cursor SDK, or its `cursor-agent` CLI), and
//! that CLI's own sign-in. The GPUI app's
//! crates/ui/src/settings/{cursor_source,cursor_cli_login}.rs.
//!
//! Both are the device's engine's (crates/engine/src/cursor_source.rs,
//! cursor_cli_login.rs), each call forwarded to the device the page shows
//! (`targetDeviceId`; none for this one):
//!
//!   forge.cursor_source({ device? })              { source = "sdk" | "cli",
//!                                                 overridden = bool }
//!   forge.cursor_source_set({ device?, source })  the same, as saved
//!   forge.cursor_cli({ device? })                 { installed, signed_in,
//!                                                 email?, pending }
//!   forge.cursor_cli_sign_in({ device? })         true: `cursor-agent
//!                                                 login` runs there, and
//!                                                 its page is open here
//!
//! `overridden`: that device's `ZERON_CURSOR_SOURCE` holds it to `source`,
//! so a choice saved there changes nothing until it's unset. `pending`: a
//! login started there is still waiting for its page to be finished.
//!
//! Each rejects with an outcome word, never the engine's own text (a CLI's
//! output is in it): `outdated` (a device whose engine has neither: no
//! rows), `offline`, `not_installed`, `no_link`, `invalid` or `failed`.
//!
//! The sign-in's page is Cursor's, with the login's challenge in its
//! address: it goes to this Mac's browser and nowhere else (not to the
//! scripts, a state or a log), and only if it is a page on cursor.com.
//! Saving a source and starting a sign-in act for the person, so a template
//! that's only a preview is refused both.

use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Value};

use crate::agents::addressed_to;
use crate::auth::text;
use crate::engine;

pub(crate) fn install(host: &ScriptHost) {
    host.async_action("forge.cursor_source", |args| {
        let device = device(&args);
        async move { source_answer(call("GetCursorSource", &device, json!({})).await?) }
    });
    host.async_action("forge.cursor_source_set", |args| {
        let device = device(&args);
        let source = args.field("source").map(text).unwrap_or_default();
        async move {
            crate::plugins::preview::refuse("forge.cursor_source_set")?;
            if !SOURCES.contains(&source.as_str()) {
                return Err("invalid".into());
            }
            source_answer(call("SetCursorSource", &device, json!({ "source": source })).await?)
        }
    });
    host.async_action("forge.cursor_cli", |args| {
        let device = device(&args);
        async move { Ok(cli_answer(&call("GetCursorCliLogin", &device, json!({})).await?)) }
    });
    host.async_action("forge.cursor_cli_sign_in", |args| {
        let device = device(&args);
        async move {
            crate::plugins::preview::refuse("forge.cursor_cli_sign_in")?;
            let started = call("StartCursorCliLogin", &device, json!({})).await?;
            let page = started["url"].as_str().filter(|url| cursor_page(url)).ok_or("no_link")?;
            crate::auth::open_sign_in(page).map_err(|_| "failed")?;
            Ok(Value::Bool(true))
        }
    });
}

/// The sources there are, as the engine names them (`CursorSource`).
const SOURCES: [&str; 2] = ["sdk", "cli"];

/// The device asked about: none for this one.
fn device(args: &Value) -> Option<String> {
    args.field("device").map(text).filter(|device| !device.is_empty())
}

async fn call(method: &str, device: &Option<String>, params: Json) -> Result<Json, String> {
    engine::get().call(method, addressed_to(device.as_deref(), params)).await.map_err(|error| problem(&error).to_owned())
}

/// The engine's answer about the source, for the scripts; a failure if it
/// names none this build knows.
fn source_answer(reply: Json) -> Result<Value, String> {
    let source = reply["source"].as_str().filter(|source| SOURCES.contains(source)).ok_or("failed")?;
    Ok(Value::record([
        ("source", Value::from(source)),
        ("overridden", Value::Bool(reply["overridden"].as_bool() == Some(true))),
    ]))
}

/// The engine's answer about the CLI's login (`CliLoginStatus`).
fn cli_answer(reply: &Json) -> Value {
    let flag = |key: &str| Value::Bool(reply[key].as_bool() == Some(true));
    let email = reply["email"].as_str().filter(|email| !email.is_empty()).map_or(Value::Nil, Value::from);
    Value::record([("installed", flag("installed")), ("signed_in", flag("signedIn")), ("email", email), ("pending", flag("pending"))])
}

/// A page of Cursor's own, the only kind a CLI's sign-in opens (the engine
/// that answers may be another device's).
pub(crate) fn cursor_page(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    crate::agents::openable(url)
        && !url.chars().any(char::is_whitespace)
        && !host.contains(['@', ':'])
        && (host == "cursor.com" || host.ends_with(".cursor.com"))
}

/// Why a call failed, as its outcome word (crates/harness
/// cursor_cli_login.rs words the CLI's failures).
fn problem(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    if lower.contains("unknown method") || lower.contains("unknownmethod") {
        "outdated"
    } else if lower.contains("is not installed") {
        "not_installed"
    } else if lower.contains("did not print a sign-in link") {
        "no_link"
    } else {
        match engine::outcome(error) {
            "offline" => "offline",
            _ => "failed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(value: &Value, name: &str) -> Value {
        value.field(name).cloned().unwrap_or(Value::Nil)
    }

    #[test]
    fn a_call_is_for_the_device_the_page_shows() {
        // This device, however the script says it.
        assert_eq!(device(&Value::Nil), None);
        assert_eq!(device(&Value::record([("device", Value::from(""))])), None);
        let other = device(&Value::record([("device", Value::from("d2"))]));
        assert_eq!(other, Some("d2".to_owned()));
        assert_eq!(addressed_to(None, json!({ "source": "cli" })), json!({ "source": "cli" }));
        assert_eq!(addressed_to(other.as_deref(), json!({ "source": "cli" })), json!({ "source": "cli", "targetDeviceId": "d2" }));
    }

    #[test]
    fn the_source_says_whether_the_environment_holds_it() {
        let saved = source_answer(json!({ "source": "cli" })).unwrap();
        assert_eq!(field(&saved, "source"), Value::from("cli"));
        assert_eq!(field(&saved, "overridden"), Value::Bool(false));
        let held = source_answer(json!({ "source": "sdk", "overridden": true })).unwrap();
        assert_eq!(field(&held, "source"), Value::from("sdk"));
        assert_eq!(field(&held, "overridden"), Value::Bool(true));
        // A source this build doesn't know isn't shown as one it does.
        assert_eq!(source_answer(json!({ "source": "cloud" })), Err("failed".to_owned()));
        assert_eq!(source_answer(json!({})), Err("failed".to_owned()));
    }

    #[test]
    fn the_cli_s_login_is_read_as_the_engine_says_it() {
        let out = cli_answer(&json!({ "installed": true, "signedIn": true, "email": "ada@example.com", "pending": false }));
        assert_eq!(field(&out, "installed"), Value::Bool(true));
        assert_eq!(field(&out, "signed_in"), Value::Bool(true));
        assert_eq!(field(&out, "email"), Value::from("ada@example.com"));
        assert_eq!(field(&out, "pending"), Value::Bool(false));
        // No CLI there: the engine's default, nothing set.
        let none = cli_answer(&json!({}));
        assert_eq!(field(&none, "installed"), Value::Bool(false));
        assert_eq!(field(&none, "signed_in"), Value::Bool(false));
        assert_eq!(field(&none, "email"), Value::Nil);
        let waiting = cli_answer(&json!({ "installed": true, "signedIn": false, "email": null, "pending": true }));
        assert_eq!(field(&waiting, "pending"), Value::Bool(true));
        assert_eq!(field(&waiting, "email"), Value::Nil);
    }

    /// The link `cursor-agent login` prints, and nothing a device could
    /// send in its place.
    #[test]
    fn only_cursor_s_own_page_is_opened() {
        assert!(cursor_page("https://cursor.com/loginDeepControl?challenge=abc&uuid=u&mode=login&redirectTarget=cli"));
        assert!(cursor_page("https://www.cursor.com/loginDeepControl?challenge=abc"));
        for url in [
            "",
            "http://cursor.com/loginDeepControl",
            "https://example.com/cursor.com/login",
            "https://cursor.com.example.com/login",
            "https://notcursor.com/login",
            "https://cursor.com@example.com/login",
            "https://cursor.com:8443/login",
            "https://cursor.com/login now",
            "https://cursor.com/login\nhttps://example.com",
            "file:///Applications/Calculator.app",
            "javascript:alert(1)",
        ] {
            assert!(!cursor_page(url), "{url}");
        }
    }

    /// A failure is said as a word: the engine's own text can hold what the
    /// CLI printed.
    #[test]
    fn a_failure_is_an_outcome_word() {
        assert_eq!(problem("unknown method: GetCursorSource"), "outdated");
        assert_eq!(problem("UnknownMethod(\"StartCursorCliLogin\")"), "outdated");
        assert_eq!(problem("cursor-agent is not installed on this device"), "not_installed");
        assert_eq!(problem("cursor-agent login did not print a sign-in link: token=sk-secret"), "no_link");
        assert_eq!(problem("offline"), "offline");
        assert_eq!(problem("Could not start cursor-agent login: permission denied"), "failed");
        // (Not the account's "signed out": this is the CLI's, not Zeron's.)
        assert_eq!(problem("sign in to continue"), "failed");
    }
}
