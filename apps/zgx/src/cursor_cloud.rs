//! Cursor Cloud for the scripts: the person's Cursor accounts (API keys the
//! edge keeps, never sent back here), what they hold, and the projects,
//! agents and Grok Bots made on them. Every call is the engine's, which
//! speaks to the edge's `/cursor-cloud/{org}/…` with the signed-in bearer
//! (crates/engine/src/cursor_cloud.rs), so no token reaches here, and the
//! one key that does (`add_account`) is on its way out: it is neither kept,
//! logged nor echoed.
//!
//! Each is a promise. A failure rejects with an outcome word (`offline`,
//! `signed_out`, `outdated`) or, for what the edge or Cursor refused, its
//! own sentence (a key Cursor doesn't know, a name left empty).
//!
//!   cursor_cloud.accounts        { max_accounts, accounts = { { slot, name,
//!                                  email?, label?, api_key_name?,
//!                                  last_sync_at?, last_error?, projects,
//!                                  agents, bots } } } (times in Unix seconds)
//!   cursor_cloud.add_account({ api_key, label? })
//!                                { account, duplicate, sync? }: the new
//!                                account (as above) and, for a key seen
//!                                before, `duplicate`
//!   cursor_cloud.remove_account({ slot })        { removed }
//!   cursor_cloud.sync({ slot?, force? })         { results = { { slot,
//!                                  projects, agents, bots, upserted, deleted,
//!                                  error? } } }
//!   cursor_cloud.models({ slot?, refresh? })     { slots = { { slot, name,
//!                                  stale, error?, models = { { id, name,
//!                                  description? } } } } }
//!   cursor_cloud.environments({ slot?, refresh? })
//!                                the same, `environments = { { id, name } }`
//!   cursor_cloud.create_project({ slot?, name?, prompt?, fields? })
//!                                { slot, project, space, chat?, url? }
//!                                (`fields`: Cursor's own, passed through)
//!   cursor_cloud.create_agent({ slot?, name?, prompt?, model?, fields? })
//!                                { slot, agent, chat, space, url? }
//!   cursor_cloud.bots            the bots, each as `sessions` publishes them
//!   cursor_cloud.create_bot({ slot?, name, description? })   { bot, created }
//!   cursor_cloud.delete_bot({ slot, bot, remote? })          { removed }
//!
//! A chat or bot is opened by its id like any other (`chat.open`,
//! src/chat/cursor_cloud.rs).

use serde_json::{Value as Json, json};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Value};

use crate::auth::text;
use crate::engine;

pub fn install(_cx: &mut WindowContext, host: &ScriptHost) {
    host.async_action("cursor_cloud.accounts", |_| async {
        let listed = call("CursorCloudAccounts", json!({})).await?;
        Ok(accounts_value(&listed))
    });
    host.async_action("cursor_cloud.add_account", |args| {
        let key = args.field("api_key").map(text).map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
        let label = args.field("label").map(text).map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.add_account"); async move {
            allowed?;
            let key = key.ok_or("Paste a Cursor API key first.")?;
            let mut params = json!({ "apiKey": key });
            if let Some(label) = label {
                params["label"] = Json::from(label);
            }
            let added = call("CursorCloudAddAccount", params).await?;
            Ok(added_value(&added))
        } }
    });
    host.async_action("cursor_cloud.remove_account", |args| {
        let slot = args.field("slot").map(text).filter(|s| !s.is_empty());
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.remove_account"); async move {
            allowed?;
            let removed = call("CursorCloudRemoveAccount", json!({ "slotId": slot.ok_or("invalid")? })).await?;
            Ok(Value::record([("removed", Value::Bool(removed["removed"].as_bool() == Some(true)))]))
        } }
    });
    host.async_action("cursor_cloud.sync", |args| {
        let mut params = json!({});
        if let Some(slot) = args.field("slot").map(text).filter(|s| !s.is_empty()) {
            params["slotId"] = Json::from(slot);
        }
        if args.field("force").is_some_and(Value::truthy) {
            params["force"] = Json::Bool(true);
        }
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.sync"); async move {
            allowed?;
            let synced = call("CursorCloudSync", params).await?;
            Ok(synced_value(&synced))
        } }
    });
    host.async_action("cursor_cloud.models", |args| {
        let params = catalog_params(&args);
        async move { Ok(catalog_value(&call("CursorCloudModels", params).await?, "models")) }
    });
    host.async_action("cursor_cloud.environments", |args| {
        let params = catalog_params(&args);
        async move { Ok(catalog_value(&call("CursorCloudEnvironments", params).await?, "environments")) }
    });
    host.async_action("cursor_cloud.create_project", |args| {
        let params = created_params(&args, false);
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.create_project"); async move {
            allowed?;
            let made = call("CursorCloudCreateProject", params).await?;
            Ok(Value::record([
                ("slot", str_or_nil(&made["slotId"])),
                ("project", str_or_nil(&made["project"]["id"])),
                ("space", str_or_nil(&made["spaceId"])),
                ("chat", str_or_nil(&made["coordinatorChatId"])),
                ("url", str_or_nil(&made["project"]["url"])),
            ]))
        } }
    });
    host.async_action("cursor_cloud.create_agent", |args| {
        let params = created_params(&args, true);
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.create_agent"); async move {
            allowed?;
            let made = call("CursorCloudCreateAgent", params).await?;
            Ok(Value::record([
                ("slot", str_or_nil(&made["slotId"])),
                ("agent", str_or_nil(&made["agent"]["id"])),
                ("chat", str_or_nil(&made["chatId"])),
                ("space", str_or_nil(&made["spaceId"])),
                ("url", str_or_nil(&made["agent"]["url"])),
            ]))
        } }
    });
    host.async_action("cursor_cloud.bots", |_| async {
        let listed = call("CursorCloudBots", json!({})).await?;
        Ok(Value::List(listed["bots"].as_array().into_iter().flatten().map(bot_view_value).collect::<Vec<_>>().into()))
    });
    host.async_action("cursor_cloud.create_bot", |args| {
        let name = args.field("name").map(text).map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        let slot = args.field("slot").map(text).filter(|s| !s.is_empty());
        let description = args.field("description").map(text).map(|d| d.trim().to_owned()).filter(|d| !d.is_empty());
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.create_bot"); async move {
            allowed?;
            let mut params = json!({ "name": name.ok_or("Give the bot a name.")? });
            if let Some(slot) = slot {
                params["slotId"] = Json::from(slot);
            }
            if let Some(description) = description {
                params["description"] = Json::from(description);
            }
            let made = call("CursorCloudCreateBot", params).await?;
            Ok(Value::record([
                ("bot", bot_view_value(&made["bot"])),
                ("created", Value::Bool(made["created"].as_bool() == Some(true))),
            ]))
        } }
    });
    host.async_action("cursor_cloud.delete_bot", |args| {
        let slot = args.field("slot").map(text).filter(|s| !s.is_empty());
        let bot = args.field("bot").map(text).filter(|b| !b.is_empty());
        let remote = args.field("remote").is_some_and(Value::truthy);
        { let allowed = crate::plugins::preview::refuse("cursor_cloud.delete_bot"); async move {
            allowed?;
            let params = json!({ "slotId": slot.ok_or("invalid")?, "botId": bot.ok_or("invalid")?, "remote": remote });
            let removed = call("CursorCloudDeleteBot", params).await?;
            Ok(Value::record([("removed", Value::Bool(removed["removed"].as_bool() == Some(true)))]))
        } }
    });
}

/// An engine call, its failure said as the screen shows it.
async fn call(method: &str, params: Json) -> Result<Json, String> {
    engine::get().call(method, params).await.map_err(|error| failure(method, &error))
}

/// Why a call failed: a word for what has one, else the sentence the edge or
/// Cursor gave (never the request, which may hold a key).
pub fn failure(method: &str, error: &str) -> String {
    eprintln!("zeron-zgx: cursor cloud: {method} failed: {}", error.lines().next().unwrap_or_default());
    outcome_of(error)
}

fn outcome_of(error: &str) -> String {
    if error.to_ascii_lowercase().contains("unknown method") {
        return "outdated".into();
    }
    match engine::outcome(error) {
        "failed" => error.trim().to_owned(),
        word => word.to_owned(),
    }
}

/// A failed call as a sentence, for a transcript to say (a chat that can't
/// be read, a message that wasn't sent): the edge's own where it gave one.
pub fn words(error: &str) -> String {
    match outcome_of(error).as_str() {
        "offline" => "Can't reach Zeron right now.".into(),
        "signed_out" => "Sign in to Zeron to use Cursor Cloud.".into(),
        "outdated" => "This Zeron engine is too old for Cursor Cloud. Update Zeron.".into(),
        sentence => sentence.to_owned(),
    }
}

fn catalog_params(args: &Value) -> Json {
    let mut params = json!({});
    if let Some(slot) = args.field("slot").map(text).filter(|s| !s.is_empty()) {
        params["slotId"] = Json::from(slot);
    }
    if args.field("refresh").is_some_and(Value::truthy) {
        params["refresh"] = Json::Bool(true);
    }
    params
}

/// `create_project` / `create_agent`'s request: the typed fields, and
/// whatever else Cursor takes (`fields`) beside them.
fn created_params(args: &Value, agent: bool) -> Json {
    let mut params = match args.field("fields").and_then(|f| serde_json::from_str::<Json>(&f.to_json()).ok()) {
        Some(Json::Object(fields)) => Json::Object(fields),
        _ => json!({}),
    };
    for (key, wire) in [("slot", "slotId"), ("name", "name"), ("prompt", "prompt")] {
        if let Some(value) = args.field(key).map(text).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            params[wire] = Json::from(value);
        }
    }
    if agent && let Some(model) = args.field("model").and_then(|m| serde_json::from_str::<Json>(&m.to_json()).ok()).filter(|m| !m.is_null()) {
        // (A model id alone is `{ id }`, as the edge takes it.)
        params["model"] = if model.is_string() { json!({ "id": model }) } else { model };
    }
    params
}

fn num(v: &Json) -> Value {
    v.as_f64().map_or(Value::Nil, Value::from)
}

/// Epoch milliseconds (the edge's) as the scripts' Unix seconds.
fn seconds(v: &Json) -> Value {
    v.as_f64().filter(|ms| *ms > 0.).map_or(Value::Nil, |ms| Value::Num((ms / 1000.).floor()))
}

fn str_or_nil(v: &Json) -> Value {
    v.as_str().filter(|s| !s.is_empty()).map_or(Value::Nil, Value::from)
}

fn count(v: &Json) -> Value {
    Value::Num(v.as_f64().unwrap_or(0.))
}

/// What to call an account: its label, else its email, else its slot.
fn account_name(account: &Json) -> String {
    ["label", "email"]
        .iter()
        .filter_map(|key| account[*key].as_str())
        .find(|name| !name.trim().is_empty())
        .or(account["slotId"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn account_value(account: &Json) -> Value {
    Value::record([
        ("slot", Value::from(account["slotId"].as_str().unwrap_or_default())),
        ("name", Value::from(account_name(account).as_str())),
        ("email", str_or_nil(&account["email"])),
        ("label", str_or_nil(&account["label"])),
        ("api_key_name", str_or_nil(&account["apiKeyName"])),
        ("last_sync_at", seconds(&account["lastSyncAt"])),
        ("last_error", str_or_nil(&account["lastError"])),
        ("projects", count(&account["synced"]["projects"])),
        ("agents", count(&account["synced"]["agents"])),
        ("bots", count(&account["synced"]["bots"])),
    ])
}

fn accounts_value(listed: &Json) -> Value {
    let accounts: Vec<Value> = listed["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["slotId"].is_string())
        .map(account_value)
        .collect();
    Value::record([("max_accounts", num(&listed["maxAccounts"])), ("accounts", Value::List(accounts.into()))])
}

fn sync_result_value(result: &Json) -> Value {
    Value::record([
        ("slot", Value::from(result["slotId"].as_str().unwrap_or_default())),
        ("projects", count(&result["projects"])),
        ("agents", count(&result["agents"])),
        ("bots", count(&result["bots"])),
        ("upserted", count(&result["upserted"])),
        ("deleted", count(&result["deleted"])),
        ("error", str_or_nil(&result["error"]["message"])),
    ])
}

fn synced_value(synced: &Json) -> Value {
    Value::record([("results", Value::List(synced["results"].as_array().into_iter().flatten().map(sync_result_value).collect::<Vec<_>>().into()))])
}

fn added_value(added: &Json) -> Value {
    Value::record([
        ("account", account_value(&added["account"])),
        ("duplicate", Value::Bool(added["deduplicated"].as_bool() == Some(true))),
        ("sync", if added["sync"].is_object() { sync_result_value(&added["sync"]) } else { Value::Nil }),
    ])
}

/// A catalog (`models` or `environments`) by account: each item as
/// `{ id, name, description? }`, its name falling back to its id.
fn catalog_value(catalog: &Json, what: &str) -> Value {
    let slots: Vec<Value> = catalog["slots"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|slot| {
            let items: Vec<Value> = slot["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let id = item["id"].as_str()?;
                    let name = ["displayName", "name"].iter().find_map(|k| item[*k].as_str().filter(|n| !n.is_empty())).unwrap_or(id);
                    Some(Value::record([
                        ("id", Value::from(id)),
                        ("name", Value::from(name)),
                        ("description", str_or_nil(&item["description"])),
                    ]))
                })
                .collect();
            Value::record([
                ("slot", Value::from(slot["slotId"].as_str().unwrap_or_default())),
                ("name", Value::from(account_name(slot).as_str())),
                ("stale", Value::Bool(slot["stale"].as_bool() == Some(true))),
                ("error", str_or_nil(&slot["error"]["message"])),
                (what, Value::List(items.into())),
            ])
        })
        .collect();
    Value::record([("slots", Value::List(slots.into()))])
}

/// A bot as `CursorCloudBots` and `CursorCloudCreateBot` name it (the same
/// fields `sessions` publishes it with, from the registry's row).
fn bot_view_value(bot: &Json) -> Value {
    Value::record([
        ("id", Value::from(bot["id"].as_str().unwrap_or_default())),
        ("name", Value::from(bot["name"].as_str().unwrap_or_default())),
        ("description", str_or_nil(&bot["description"])),
        ("provider", Value::from(bot["provider"].as_str().unwrap_or("cursor-grokbot"))),
        ("slot", str_or_nil(&bot["slotId"])),
        ("bot", str_or_nil(&bot["botId"])),
        ("status", Value::from(bot["status"].as_str().unwrap_or_default())),
        ("account_email", str_or_nil(&bot["accountEmail"])),
        ("created", seconds(&bot["createdAt"])),
        ("updated", seconds(&bot["updatedAt"])),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_of(v: &Value) -> Json {
        serde_json::from_str(&v.to_json()).unwrap()
    }

    #[test]
    fn an_account_is_named_by_its_label_then_email_and_never_carries_a_key() {
        let listed = json!({
            "maxAccounts": 5,
            "accounts": [
                { "slotId": "s1", "label": "Work", "email": "a@b.co", "apiKeyName": "zeron", "lastSyncAt": 1_700_000_123_456i64,
                  "lastError": "bad key", "apiKey": "crsr_secret", "synced": { "projects": 2, "agents": 3, "bots": 1 } },
                { "slotId": "s2", "email": "c@d.co", "synced": {} },
                { "slotId": "s3" },
            ],
        });
        let out = json_of(&accounts_value(&listed));
        assert_eq!(out["max_accounts"], 5.0);
        let accounts = out["accounts"].as_array().unwrap();
        assert_eq!(accounts.iter().map(|a| a["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Work", "c@d.co", "s3"]);
        assert_eq!(accounts[0]["last_sync_at"], 1_700_000_123.0);
        assert_eq!(accounts[0]["last_error"], "bad key");
        assert_eq!((accounts[0]["projects"].as_f64(), accounts[0]["agents"].as_f64()), (Some(2.), Some(3.)));
        assert!(accounts[1]["last_sync_at"].is_null());
        // (Nothing of the key, whatever the reply held.)
        assert!(!out.to_string().contains("crsr_secret"));
    }

    #[test]
    fn a_failure_says_its_word_or_the_edges_sentence() {
        assert_eq!(failure("X", "offline"), "offline");
        assert_eq!(failure("X", "Cursor Cloud needs a signed-in Zeron account with sync on."), "signed_out");
        assert_eq!(failure("X", "unknown method CursorCloudSync"), "outdated");
        assert_eq!(failure("X", "Cursor rejected that API key."), "Cursor rejected that API key.");
    }

    #[test]
    fn a_failure_in_a_transcript_is_a_sentence() {
        assert_eq!(words("offline"), "Can't reach Zeron right now.");
        assert!(words("Cursor Cloud needs a signed-in Zeron account with sync on.").starts_with("Sign in"));
        assert!(words("unknown method CursorCloudSend").contains("too old"));
        assert_eq!(words("Cursor said no."), "Cursor said no.");
    }

    #[test]
    fn a_new_project_or_agent_takes_its_fields_beside_the_typed_ones() {
        let args = Value::from_json(r#"{ "slot": "s1", "name": " Docs ", "prompt": "hi", "model": "composer-2", "fields": { "repos": [{ "url": "u" }], "name": "ignored" } }"#).unwrap();
        let project = created_params(&args, false);
        assert_eq!(project["slotId"], "s1");
        assert_eq!(project["name"], "Docs");
        assert_eq!(project["repos"][0]["url"], "u");
        // (A project has no model of its own here.)
        assert!(project.get("model").is_none());
        let agent = created_params(&args, true);
        assert_eq!(agent["model"], json!({ "id": "composer-2" }));
        assert_eq!(created_params(&Value::Nil, true), json!({}));
    }

    #[test]
    fn a_catalog_names_each_item_and_keeps_an_accounts_error() {
        let catalog = json!({ "slots": [
            { "slotId": "s1", "email": "a@b.co", "stale": true, "items": [{ "id": "m1", "displayName": "Composer" }, { "id": "m2" }, { "nope": 1 }] },
            { "slotId": "s2", "label": "Other", "items": [], "error": { "code": "unauthorized", "message": "Key revoked" } },
        ] });
        let out = json_of(&catalog_value(&catalog, "models"));
        let slots = out["slots"].as_array().unwrap();
        assert_eq!(slots[0]["models"][0]["name"], "Composer");
        assert_eq!(slots[0]["models"][1]["name"], "m2");
        assert_eq!(slots[0]["models"].as_array().unwrap().len(), 2);
        assert_eq!(slots[0]["stale"], true);
        assert_eq!((slots[1]["name"].as_str(), slots[1]["error"].as_str()), (Some("Other"), Some("Key revoked")));
        assert!(json_of(&catalog_value(&catalog, "environments"))["slots"][0]["environments"].is_array());
    }

    #[test]
    fn a_bot_view_reads_the_edges_camel_case() {
        let bot = json!({ "id": "cursor-bot:s1:b1", "slotId": "s1", "botId": "b1", "name": "Triage", "status": "idle",
            "accountEmail": "a@b.co", "createdAt": 2000, "updatedAt": 3000 });
        let out = json_of(&bot_view_value(&bot));
        assert_eq!((out["slot"].as_str(), out["bot"].as_str(), out["created"].as_f64()), (Some("s1"), Some("b1"), Some(2.)));
        assert_eq!(out["provider"], "cursor-grokbot");
    }
}
