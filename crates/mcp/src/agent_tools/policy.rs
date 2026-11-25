//! Tool groups the device's agent tool policy switches, and what an injected
//! agent is told when a group is off.

use zeron_proto::agent_tools::AgentToolPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    ChatHistory,
    ChatControl,
    ComputerUse,
}

/// The policy group `tool` belongs to, if any. Tools outside every group
/// (`whoami`, `list_devices`, `open_url`, …) are always on.
pub fn group_of(tool: &str) -> Option<Group> {
    match tool {
        "list_chats" | "get_chat" | "read_chat" | "search_chats" => Some(Group::ChatHistory),
        "create_chat" | "create_chats" | "send_message" | "send_messages" | "wait_for_turn"
        | "interrupt_chat" | "respond_to_input" | "archive_chat" | "start_worker" => {
            Some(Group::ChatControl)
        }
        "unlock_computer_use"
        | "computer_screenshot"
        | "computer_act"
        | "computer_apps"
        | "computer_wait" => Some(Group::ComputerUse),
        _ => None,
    }
}

pub fn enabled(policy: &AgentToolPolicy, group: Group) -> bool {
    match group {
        Group::ChatHistory => policy.chat_history,
        Group::ChatControl => policy.chat_control,
        Group::ComputerUse => policy.computer_use,
    }
}

/// Names the switch, so the agent can tell the user where it is rather than
/// retrying.
pub fn disabled_message(group: Group) -> &'static str {
    match group {
        Group::ChatHistory => {
            "Chat history tools are turned off for agents on this device (Zeron agent tool policy: chatHistory)."
        }
        Group::ChatControl => {
            "Chat control tools (create_chat(s), send_message(s), wait_for_turn, interrupt_chat, respond_to_input, archive_chat) are turned off for agents on this device (Zeron agent tool policy: chatControl)."
        }
        Group::ComputerUse => {
            "Computer use is turned off for agents on this device (Zeron agent tool policy: computerUse)."
        }
    }
}

/// `initialize` instructions for an injected server without chat control:
/// upstream's text is about driving other chats.
pub const WITHOUT_CHAT_CONTROL: &str = "\
Zeron runs coding agents in chats, each hosted on a device inside a project \
(a folder on that device). You are running in one of them: `whoami` tells you \
which chat and device. Chats are referenced by full id, a unique id prefix, or \
an exact title.";

/// Appended for an injected server with chat history on.
pub const CHAT_HISTORY_HINT: &str = "\n\n\
The user's chat history is available to you across their devices: list_chats \
shows recent chats, search_chats finds chats by title or transcript text, and \
read_chat reads one. Use them whenever the user refers to earlier work, another \
conversation, or 'last time' instead of guessing at context you can look up.";

/// How to hand the user a chat. Appended to every server's `initialize`
/// text: the id comes from whichever tool returned it, and the locator a
/// sidebar "Zeron conversation link" carries is not something an agent can build.
pub const CHAT_LINK_HINT: &str = "\n\n\
To give the user a clickable link to a Zeron chat, write a markdown link \
`[title](zeron-chat:<chat id>)` in your reply, using that chat's id and a \
short title. Zeron renders it as a link and opens the chat when they click \
it. Do not build a `zeron://open/chat/…?workspace=` URL: you cannot know the \
workspace locator, and the `zeron-chat:` link does not need one.";

/// One sentence on tools that return a chat id, so the format is next to the
/// id the agent is about to quote. The descriptions spell it out; this pins them.
#[cfg(test)]
pub const CHAT_LINK_TOOL: &str = " To give the user a clickable link to a chat, write `[title](zeron-chat:<id>)` in your reply. Zeron opens that chat when they click it. Do not invent a zeron:// URL.";
