//! Webhook trigger channels (ui/screens/settings/agents.luau,
//! ui/account/webhooks.luau): create, update, rotate, test, and delete
//! per-account webhook channels on the edge (`/webhooks`).
//!
//!   webhooks.list                                      { channels = { Channel } }
//!   webhooks.create({ name, agent_id })                Channel
//!   webhooks.update({ id, name?, agent_id?, enabled? }) Channel
//!   webhooks.rotate({ id })                            Channel
//!   webhooks.delete({ id })                            true
//!   webhooks.test({ token, payload? })                 { delivery_id, delivered, queued }
//!
//! Each `Channel` record carries:
//!   { id, name, agent_id, token, url, enabled, created_at, updated_at,
//!     last_triggered_at?, trigger_count }
//!
//! Rejects with a short outcome word or server error code (`signed_out`,
//! `offline`, `invalid`, `not_found`, `limit_reached`, `agent_not_found`,
//! `channel_disabled`, `agent_paused`, `agent_unavailable`, `unavailable`,
//! `failed`).

use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Value};

use crate::auth::{edge, edge_bytes, encode_path, text};

pub fn install(host: &ScriptHost) {
    host.async_action("webhooks.list", |_| {
        let allowed = crate::plugins::preview::refuse("webhooks.list");
        async move {
            allowed?;
            match edge("GET", "/webhooks".into(), None).await? {
                (200, body) => {
                    let list: Vec<Value> = body["channels"]
                        .as_array()
                        .map(|rows| rows.iter().map(channel_value).collect())
                        .unwrap_or_default();
                    Ok(Value::record([("channels", Value::List(list.into()))]))
                }
                (404 | 405, _) => Err("unavailable".into()),
                (status, body) => Err(outcome(status, &body)),
            }
        }
    });

    host.async_action("webhooks.create", |args| {
        let name = args.field("name").map(text).unwrap_or_default();
        let agent_id = args.field("agent_id").map(text).unwrap_or_default();
        let allowed = crate::plugins::preview::refuse("webhooks.create");
        async move {
            allowed?;
            let body = json!({ "name": name, "agentId": agent_id });
            match edge("POST", "/webhooks".into(), Some(body)).await? {
                (200 | 201, res) => Ok(channel_value(&res["channel"])),
                (404 | 405, res) if res["error"].is_null() => Err("unavailable".into()),
                (status, res) => Err(outcome(status, &res)),
            }
        }
    });

    host.async_action("webhooks.update", |args| {
        let id = args.field("id").map(text).unwrap_or_default();
        let name = args.field("name").map(text);
        let agent_id = args.field("agent_id").map(text);
        let enabled = args.field("enabled").and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            _ => None,
        });
        let allowed = crate::plugins::preview::refuse("webhooks.update");
        async move {
            allowed?;
            if id.is_empty() {
                return Err("invalid".into());
            }
            let mut patch = serde_json::Map::new();
            if let Some(name) = name {
                patch.insert("name".into(), Json::String(name));
            }
            if let Some(agent_id) = agent_id {
                patch.insert("agentId".into(), Json::String(agent_id));
            }
            if let Some(enabled) = enabled {
                patch.insert("enabled".into(), Json::Bool(enabled));
            }
            let path = format!("/webhooks/{}", encode_path(&id));
            match edge("PATCH", path, Some(Json::Object(patch))).await? {
                (200, res) => Ok(channel_value(&res["channel"])),
                (status, res) => Err(outcome(status, &res)),
            }
        }
    });

    host.async_action("webhooks.rotate", |args| {
        let id = args.field("id").map(text).unwrap_or_default();
        let allowed = crate::plugins::preview::refuse("webhooks.rotate");
        async move {
            allowed?;
            if id.is_empty() {
                return Err("invalid".into());
            }
            let path = format!("/webhooks/{}/rotate", encode_path(&id));
            match edge("POST", path, None).await? {
                (200, res) => Ok(channel_value(&res["channel"])),
                (status, res) => Err(outcome(status, &res)),
            }
        }
    });

    host.async_action("webhooks.delete", |args| {
        let id = args.field("id").map(text).unwrap_or_default();
        let allowed = crate::plugins::preview::refuse("webhooks.delete");
        async move {
            allowed?;
            if id.is_empty() {
                return Err("invalid".into());
            }
            let path = format!("/webhooks/{}", encode_path(&id));
            match edge("DELETE", path, None).await? {
                (200 | 204, _) => Ok(Value::Bool(true)),
                (status, res) => Err(outcome(status, &res)),
            }
        }
    });

    host.async_action("webhooks.test", |args| {
        let token = args.field("token").map(text).unwrap_or_default();
        let payload = args
            .field("payload")
            .map(text)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| r#"{"event":"test","message":"Test trigger from Zeron Settings"}"#.into());
        let allowed = crate::plugins::preview::refuse("webhooks.test");
        async move {
            allowed?;
            if !token.starts_with(zeron_proto::webhooks::WEBHOOK_TOKEN_PREFIX) {
                return Err("invalid".into());
            }
            let path = format!("/webhooks/{}", encode_path(&token));
            match edge_bytes("POST", path, payload.into_bytes(), "application/json").await? {
                (200 | 202, res) => Ok(Value::record([
                    ("delivery_id", Value::from(res["deliveryId"].as_str().unwrap_or(""))),
                    ("delivered", Value::Bool(res["delivered"].as_bool().unwrap_or(false))),
                    ("queued", Value::Bool(res["queued"].as_bool().unwrap_or(false))),
                ])),
                (status, res) => Err(outcome(status, &res)),
            }
        }
    });
}

fn channel_value(v: &Json) -> Value {
    let str_field = |k: &str| Value::from(v[k].as_str().unwrap_or(""));
    let opt_num = |k: &str| v[k].as_f64().map_or(Value::Nil, Value::from);
    Value::record([
        ("id", str_field("id")),
        ("name", str_field("name")),
        ("agent_id", str_field("agentId")),
        ("token", str_field("token")),
        ("url", str_field("url")),
        ("enabled", Value::Bool(v["enabled"].as_bool().unwrap_or(true))),
        ("created_at", Value::from(v["createdAt"].as_f64().unwrap_or(0.0))),
        ("updated_at", Value::from(v["updatedAt"].as_f64().unwrap_or(0.0))),
        ("last_triggered_at", opt_num("lastTriggeredAt")),
        ("trigger_count", Value::from(v["triggerCount"].as_f64().unwrap_or(0.0))),
    ])
}

fn outcome(status: u16, body: &Json) -> String {
    if let Some(code) = body["error"].as_str()
        && !code.is_empty()
    {
        return code.to_owned();
    }
    match status {
        400 => "invalid".into(),
        401 => "signed_out".into(),
        403 => "refused".into(),
        404 => "not_found".into(),
        409 => "conflict".into(),
        413 => "too_large".into(),
        429 => "rate_limited".into(),
        _ => "failed".into(),
    }
}
