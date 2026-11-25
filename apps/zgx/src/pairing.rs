//! Settings → Devices → "Pair a phone", on a self-hosted edge with no
//! sign-in (`AUTH_MODE=none`, docs/SELFHOST.md): the code the Zeron iPhone
//! app's "Self-hosted server" scans to join the edge this app's engine
//! syncs through. The engine builds what it carries from a fresh `/health`
//! of the edge (`SelfhostPairingInfo`, crates/engine auth/pairing.rs:
//! `zeron://pair?v=1&origin=…`, the address a phone should dial); here it
//! is drawn as a QR code, an SVG the script shows (`ui.svg`).
//!
//! `account.pairing` gives
//!   { url, origin, loopback, user_id, org_id, qr? }
//! `qr` the code's SVG, none while `origin` is this Mac's own (`loopback`:
//! no phone can dial it, and the card says to set `PUBLIC_ORIGIN`). It
//! rejects `unavailable` on an edge that doesn't pair this way (Zeron's
//! own, with its sign-in: the card isn't shown), else `offline` (no engine,
//! or the edge can't be reached) or `failed`.
//!
//! On such an edge its address is the whole credential, so a template
//! shown as a preview can't ask (`account.` is out of its reach).

use qrcode::{QrCode, render::svg};
use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Value};

use crate::engine;

/// The engine's word for an edge that doesn't pair by its address
/// (crates/engine auth/pairing.rs `PAIRING_UNAVAILABLE`).
const PAIRING_UNAVAILABLE: &str = "pairing_unavailable";
/// The least the code is drawn at, in the SVG's own units (the card shows
/// it at this many points).
const QR_SIZE: u32 = 176;

pub fn install(host: &ScriptHost) {
    host.async_action("account.pairing", |_| async move {
        crate::plugins::preview::refuse("account.pairing")?;
        let answer = engine::get().call("SelfhostPairingInfo", json!({})).await;
        pairing(answer).map_err(String::from)
    });
}

/// The engine's answer as the card takes it.
fn pairing(answer: Result<Json, String>) -> Result<Value, &'static str> {
    let info = answer.map_err(|error| {
        let word = refusal(&error);
        if word != "unavailable" {
            eprintln!("zeron-zgx: pairing: the engine couldn't say how to pair: {error}");
        }
        word
    })?;
    let text = |key: &str| info[key].as_str().map(str::to_owned);
    let (Some(url), Some(origin)) = (text("url"), text("origin")) else {
        return Err("failed");
    };
    let loopback = info["loopback"].as_bool() == Some(true);
    // (A loopback origin gets no code: nothing a phone scans could use it.)
    let qr = if loopback {
        Value::Nil
    } else {
        match qr_svg(&url) {
            Some(svg) => Value::from(svg.as_str()),
            None => return Err("failed"),
        }
    };
    let field = |key: &str| text(key).map_or(Value::Nil, |v| Value::from(v.as_str()));
    Ok(Value::record([
        ("url", Value::from(url.as_str())),
        ("origin", Value::from(origin.as_str())),
        ("loopback", Value::Bool(loopback)),
        ("user_id", field("userId")),
        ("org_id", field("orgId")),
        ("qr", qr),
    ]))
}

/// Why the engine didn't answer, as the card's word: an edge that doesn't
/// pair this way, or an engine from before it could say, is `unavailable`
/// (no card); anything else is worth a line.
fn refusal(error: &str) -> &'static str {
    if error.contains(PAIRING_UNAVAILABLE) || error.to_ascii_lowercase().contains("unknown method") {
        "unavailable"
    } else {
        engine::outcome(error)
    }
}

/// `payload` as a QR code: an SVG, black on white with its quiet zone, as
/// a phone's camera reads it whatever the app's theme. None if it can't be
/// encoded (too long for a code).
fn qr_svg(payload: &str) -> Option<String> {
    let code = QrCode::new(payload.as_bytes()).ok()?;
    Some(
        code.render::<svg::Color>()
            .min_dimensions(QR_SIZE, QR_SIZE)
            .dark_color(svg::Color("#000000"))
            .light_color(svg::Color("#ffffff"))
            .quiet_zone(true)
            .build(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &Value, key: &str) -> Option<String> {
        match value.field(key) {
            Some(Value::Str(s)) => Some(s.to_string()),
            _ => None,
        }
    }

    fn info(origin: &str, loopback: bool) -> Json {
        json!({
            "url": format!("zeron://pair?v=1&origin={origin}"),
            "origin": origin,
            "loopback": loopback,
            "userId": "local",
            "orgId": "local",
        })
    }

    /// The code is the engine's payload, drawn: an SVG of dark modules on
    /// white, and a longer payload makes another code.
    #[test]
    fn qr_encodes_the_payload() {
        let svg = qr_svg("zeron://pair?v=1&origin=https%3A%2F%2Fzeron.example.dev").unwrap();
        assert!(svg.starts_with("<?xml") || svg.starts_with("<svg"), "{}", &svg[..40.min(svg.len())]);
        assert!(svg.contains("#000000") && svg.contains("#ffffff"));
        let other = qr_svg("zeron://pair?v=1&origin=https%3A%2F%2Fanother.example.dev%3A8443").unwrap();
        assert_ne!(svg, other);
        // The same payload is the same code.
        assert_eq!(svg, qr_svg("zeron://pair?v=1&origin=https%3A%2F%2Fzeron.example.dev").unwrap());
    }

    /// What the card is given for an edge a phone can reach.
    #[test]
    fn a_reachable_origin_gets_its_code_and_address() {
        let card = pairing(Ok(info("https://zeron.example.dev", false))).unwrap();
        assert_eq!(text(&card, "origin").as_deref(), Some("https://zeron.example.dev"));
        assert_eq!(text(&card, "url").as_deref(), Some("zeron://pair?v=1&origin=https://zeron.example.dev"));
        assert_eq!(text(&card, "user_id").as_deref(), Some("local"));
        assert_eq!(text(&card, "org_id").as_deref(), Some("local"));
        assert!(matches!(card.field("loopback"), Some(Value::Bool(false))));
        assert!(text(&card, "qr").is_some_and(|svg| svg.contains("<svg")));
    }

    /// An edge reached on this Mac alone: no code, the card says how to
    /// give it an address a phone can dial.
    #[test]
    fn a_loopback_origin_gets_no_code() {
        let card = pairing(Ok(info("http://127.0.0.1:8787", true))).unwrap();
        assert!(matches!(card.field("loopback"), Some(Value::Bool(true))));
        assert!(matches!(card.field("qr"), None | Some(Value::Nil)));
        assert_eq!(text(&card, "origin").as_deref(), Some("http://127.0.0.1:8787"));
    }

    /// Zeron's own edge (and an engine too old to be asked) shows no card;
    /// an edge that can't be reached, or an answer that isn't one, a line.
    #[test]
    fn edges_that_do_not_pair_hide_the_card() {
        assert_eq!(pairing(Err("pairing_unavailable".into())).unwrap_err(), "unavailable");
        assert_eq!(pairing(Err("failed: pairing_unavailable".into())).unwrap_err(), "unavailable");
        assert_eq!(pairing(Err("unknown method SelfhostPairingInfo".into())).unwrap_err(), "unavailable");
        assert_eq!(pairing(Err("edge unreachable: connection refused".into())).unwrap_err(), "offline");
        assert_eq!(pairing(Err("offline".into())).unwrap_err(), "offline");
        assert_eq!(pairing(Err("edge /health: expected value".into())).unwrap_err(), "failed");
        assert_eq!(pairing(Ok(json!({ "loopback": false }))).unwrap_err(), "failed");
    }

    /// A template shown as a preview can't read it: on an open edge the
    /// address is the credential.
    #[test]
    fn a_preview_cannot_ask_how_to_pair() {
        assert!(crate::plugins::preview::blocked("account.pairing"));
    }
}
