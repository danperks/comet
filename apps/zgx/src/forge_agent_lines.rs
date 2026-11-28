//! Forge (`agent-message-lines`): a message another chat sent, and a reply
//! Zeron delivered when that chat's turn ended, tell apart: the transcript's
//! line over one reads "Message from", over the other "Reply from"
//! (ui/ds/forge_agent_line.luau).
//!
//! The rule is the GPUI app's (`transcript.rs` `agent_message_sender`): a
//! reply is what `zeron_proto::chat_wait` routed as one. `chat::message`
//! puts it on the row's `sender` as `reply`.

/// Whether `text`, a prompt as the engine recorded it, is a reply Zeron
/// delivered from another chat's finished turn (and not a message an agent
/// sent with `send_message`, or anything a person typed).
pub(crate) fn is_reply(text: &str) -> bool {
    zeron_proto::chat_wait::parse_routed(text)
        .is_some_and(|routed| routed.kind == zeron_proto::chat_wait::RoutedKind::Reply)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zeron_proto::chat_wait::{
        ChatWait, FinishedChat, ReplyMode, TurnEnd, reply_prompt, routing_header,
    };
    use zgx_script::Value;

    use super::*;

    const ID: &str = "cd27c5c2-0000-4000-8000-000000000000";

    fn reply() -> String {
        reply_prompt(&FinishedChat {
            wait: ChatWait {
                chat_id: ID.into(),
                title: Some("t-3: Fix the flake".into()),
                baseline: None,
                never_ran: false,
            },
            end: TurnEnd::Completed,
            reply: Some("Done.".into()),
        })
    }

    fn message() -> String {
        routing_header("Lead (cd27c5c2)", ID, ReplyMode::Push, "Go.")
    }

    #[test]
    fn replies_and_messages_tell_apart() {
        assert!(is_reply(&reply()));
        assert!(!is_reply(&message()));
        // What a person typed is neither, however it starts.
        assert!(!is_reply("Done."));
        assert!(!is_reply("[Reply from me]\n\nDone."));
    }

    /// The row the transcript gets: its `sender`, and whether it's a reply.
    fn sender_of(text: &str) -> Option<(String, String, bool)> {
        let entry = json!({ "id": "m1", "role": "user", "parts": [{ "kind": "text", "text": text }] });
        let row = crate::chat::built_whole(|| crate::chat::message(&entry, None)).expect("a prompt's row");
        let sender = row.field("sender").filter(|s| !matches!(s, Value::Nil))?;
        let text = |name: &str| sender.field(name).map(crate::auth::text);
        Some((
            text("chat")?,
            text("title")?,
            matches!(sender.field("reply"), Some(Value::Bool(true))),
        ))
    }

    #[test]
    fn a_row_says_which_its_sender_sent() {
        assert_eq!(
            sender_of(&reply()),
            Some((ID.to_owned(), "t-3: Fix the flake".to_owned(), true))
        );
        assert_eq!(sender_of(&message()), Some((ID.to_owned(), "Lead".to_owned(), false)));
        // A person's own prompt has no sender at all.
        assert_eq!(sender_of("Go."), None);
    }
}
