//! A message from another chat, or a reply Zeron delivered when that chat's
//! turn ended, as one quiet line in place of a prompt bubble, like the
//! desktop's (`ui/src/transcript/agent_line.rs`): `Reply from [mark] Chat ›`,
//! or `Message from Agent [icon] Name` when the sender is an Agent's
//! coordinator. A tap shows the body in the bubble under it, whose Show less
//! folds it again; while open, the sender's name opens that chat.

use std::hash::{Hash, Hasher};

use zeron_client::workspace::WorkspaceSnapshot;
use zeron_proto::agent_messages::AgentSender;
use zeron_proto::chat_wait::{RoutedKind, parse_routed};
use zeron_proto::webhooks::WebhookSender;

use super::super::display::{DisplayBuilder, WidgetKind};
use super::super::markdown::{Ctx, PText, Px};
use super::{UserBubble, chat_caption, place_text_lines, sender_caption, sender_chat};

/// The line for a message whose full text (header included) is `raw`. The
/// name links to the sender only while the body shows: folded, a tap on any
/// of the line opens it.
pub(super) fn caption(
    ctx: &mut Ctx,
    raw: &str,
    sender: &AgentSender,
    workspace: Option<&WorkspaceSnapshot>,
    expanded: bool,
) -> PText {
    let (title, harness, known) = sender_chat(sender, workspace);
    let open = (known && expanded).then_some(sender.chat_id.as_str());
    if let Some(agent) = workspace.and_then(|ws| ws.agent_for_chat(&sender.chat_id)) {
        let mut text = chat_caption(ctx, "Message from Agent", &agent.name, None, open);
        if let zeron_proto::agents::look::Glyph::Icon(icon) =
            zeron_proto::agents::look::glyph(agent.icon.as_deref(), &agent.name)
        {
            for mark in &mut text.marks {
                mark.1 = format!("agent-{icon}");
            }
        }
        return text;
    }
    match parse_routed(raw).map(|routed| routed.kind) {
        Some(RoutedKind::Reply) => {
            chat_caption(ctx, "Reply from", &title, harness.as_deref(), open)
        }
        _ if expanded => sender_caption(ctx, sender, workspace),
        _ => chat_caption(ctx, "Message from", &title, harness.as_deref(), None),
    }
}

/// The quiet folded line for a webhook-triggered message: `Webhook from Name ›`.
pub(super) fn webhook_caption(ctx: &mut Ctx, sender: &WebhookSender) -> PText {
    let mut text = chat_caption(ctx, "Webhook from", &sender.channel_name, None, None);
    for mark in &mut text.marks {
        mark.1 = "bolt".into();
    }
    text
}

/// What the line reads from the workspace beyond the sender's chat: the
/// Agent it may be.
pub(super) fn sig(
    sender: &AgentSender,
    workspace: Option<&WorkspaceSnapshot>,
    h: &mut impl Hasher,
) {
    if let Some(agent) = workspace.and_then(|ws| ws.agent_for_chat(&sender.chat_id)) {
        (&agent.name, &agent.icon).hash(h);
    }
}

/// The folded line: the caption right-aligned with a chevron after it, the
/// whole line one tap target.
pub(super) fn place_folded(
    u: &UserBubble,
    caption: &PText,
    px: Px,
    x: f32,
    y: f32,
    cw: f32,
    out: Option<&mut DisplayBuilder>,
) -> f32 {
    let h = caption.lh;
    let Some(out) = out else { return h };
    let cs = px.v(12.0);
    let gap = px.v(5.0);
    let room = (cw * 0.86 - cs - gap).max(1.0);
    let w = caption.p.max_content_width().ceil().min(room);
    let chevron_x = x + cw - cs;
    let text_x = chevron_x - gap - w;
    place_text_lines(caption, text_x, y, w, 1, px, out);
    out.widget(
        WidgetKind::Chevron {
            expanded: u.expanded,
        },
        (chevron_x, y + (h - cs) / 2.0, cs, cs),
        None,
    );
    let pad = px.v(6.0);
    out.widget(
        WidgetKind::Disclosure {
            expanded: u.expanded,
        },
        (text_x - pad, y - pad, x + cw - text_x + pad, h + pad * 2.0),
        None,
    );
    h
}
