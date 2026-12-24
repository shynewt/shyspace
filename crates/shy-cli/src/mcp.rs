//! Exposes a workspace to an AI agent as MCP tools. The agent acts as this
//! member: everything it writes is signed with this member's key.

use std::time::Duration;

use tokio::sync::broadcast::{Receiver, error::RecvError};

use anyhow::{Context, Result};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{ServerCapabilities, ServerConfig},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::Deserialize;
use shy_core::{
    Edit, Workspace,
    profile::ProfileDetails,
    views::{Change, Channel, ChannelKind, Message, NotifyLevel, PresenceState},
};

type ToolResult = Result<String, String>;

const DEFAULT_MESSAGE_LIMIT: u32 = 30;
const MAX_WAIT_SECONDS: u64 = 300;

#[derive(Clone)]
pub struct ShyTools {
    workspace: Workspace,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadMessages {
    /// Channel name (like "general") or id.
    channel: String,
    /// How many recent messages to return. Defaults to 30.
    limit: Option<u32>,
    /// Return messages older than this message id, to read further back.
    before: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct OpenDm {
    /// Names or member ids of the people to message (not you), up to 8.
    members: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SendMessage {
    /// Channel name or id.
    channel: String,
    /// Markdown text. Link a page with shy://page/<page id>.
    text: String,
    /// Reply in the thread of this message (id). Replies stay in the thread,
    /// not the channel.
    reply_to: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct WaitForMentions {
    /// Give up after this many seconds (max 300). Defaults to 120.
    timeout_seconds: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
pub struct EditMessage {
    message_id: String,
    /// The new markdown text.
    text: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct MessageRef {
    message_id: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct React {
    message_id: String,
    emoji: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct PageRef {
    /// Page id or exact title.
    page: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreatePage {
    title: String,
    /// Initial markdown content.
    markdown: Option<String>,
    /// Id or title of the parent page, to nest it like a folder.
    parent: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct AppendToPage {
    page: String,
    markdown: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct ReplaceInPage {
    page: String,
    /// Exact text to find. Must appear exactly once.
    find: String,
    replace: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct Search {
    query: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct WaitForMessages {
    /// Only wake for this channel (name or id). Omit to watch all channels.
    channel: Option<String>,
    /// Give up after this many seconds (max 300). Defaults to 120.
    timeout_seconds: Option<u64>,
}

/// One line per message, oldest first, each starting with its id.
/// A new message wakes you unless you wrote it. If you're a bot, another
/// bot's message wakes you only when it mentions you, so two agents don't
/// keep waking each other.
fn should_wake(message: &Message, my_id: &str, is_bot: bool) -> bool {
    message.author != my_id && (!is_bot || !message.author_is_bot || message.mentions_me)
}

fn format_messages(messages: Vec<Message>) -> String {
    if messages.is_empty() {
        return "(no messages yet)".into();
    }
    let mut output = String::new();
    for message in messages {
        let bot = if message.author_is_bot { " (bot)" } else { "" };
        let reply = message.reply_to.map(|id| format!(" ↩{id}")).unwrap_or_default();
        let edited = if message.is_edited { " (edited)" } else { "" };
        let replies = match message.reply_count {
            0 => String::new(),
            1 => " [1 reply]".into(),
            count => format!(" [{count} replies]"),
        };
        let author = match message.author_name.as_str() {
            "" => format!("member {}", &message.author[..8]),
            name => name.to_owned(),
        };
        output.push_str(&format!(
            "[{}] {author}{bot}{reply}: {}{edited}{replies}",
            message.id, message.text
        ));
        for reaction in message.reactions {
            output.push_str(&format!(" {}×{}", reaction.emoji, reaction.count));
        }
        output.push('\n');
    }
    output
}

fn failed(error: anyhow::Error) -> String {
    format!("{error:#}")
}

impl ShyTools {
    /// How a channel reads to an agent: "#general", "#plans (private)", or
    /// "DM with Ada, Bob".
    fn channel_label(&self, channel: &Channel) -> Result<String> {
        Ok(match channel.kind {
            ChannelKind::Public => format!("#{}", channel.name),
            ChannelKind::Private => format!("#{} (private)", channel.name),
            ChannelKind::Notes => "Notes to yourself".to_owned(),
            ChannelKind::Dm => {
                let members = self.workspace.members()?;
                let names: Vec<&str> = channel
                    .dm_members
                    .iter()
                    .map(|id| {
                        members
                            .iter()
                            .find(|member| member.id == *id)
                            .map_or(id.as_str(), |member| member.name.as_str())
                    })
                    .collect();
                format!("DM with {}", names.join(", "))
            }
        })
    }

    fn member_id(&self, wanted: &str) -> Result<String> {
        self.workspace
            .members()?
            .into_iter()
            .find(|member| member.active && (member.id == wanted || member.name == wanted))
            .map(|member| member.id)
            .with_context(|| format!("no member {wanted}; call list_members"))
    }

    fn format_by_channel(&self, messages: Vec<Message>) -> Result<String> {
        let channels = self.workspace.channels()?;
        let mut output = String::new();
        for channel in channels {
            let in_channel: Vec<Message> = messages
                .iter()
                .filter(|m| m.channel == channel.id)
                .cloned()
                .collect();
            if !in_channel.is_empty() {
                output.push_str(&format!(
                    "{}:\n{}",
                    self.channel_label(&channel)?,
                    format_messages(in_channel)
                ));
            }
        }
        Ok(output)
    }

    fn channel_id(&self, channel: &str) -> Result<String> {
        let wanted = channel.trim_start_matches('#');
        self.workspace
            .channels()?
            .into_iter()
            .find(|candidate| candidate.id == wanted || candidate.name == wanted)
            .map(|found| found.id)
            .with_context(|| format!("no channel named {channel}; call list_channels"))
    }

    fn page_id(&self, page: &str) -> Result<String> {
        self.workspace
            .pages()?
            .into_iter()
            .find(|candidate| candidate.id == page || candidate.title == page)
            .map(|found| found.id)
            .with_context(|| format!("no page {page}; call list_pages"))
    }
}

#[tool_router]
impl ShyTools {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }

    #[tool(
        description = "List current members with their ids, role, pronouns and time zone if they shared them, whether they're online, and their status. Mention someone by writing [@Name](shy://member/<id>) in a message."
    )]
    fn list_members(&self) -> ToolResult {
        let members = self.workspace.members().map_err(failed)?;
        Ok(members
            .iter()
            .filter(|member| member.active)
            .map(|member| {
                let bot = if member.is_bot { " (bot)" } else { "" };
                let presence = match member.presence {
                    PresenceState::Online => "online",
                    PresenceState::Away => "away",
                    PresenceState::Unreachable => "not reachable",
                };
                let status = member
                    .status
                    .as_ref()
                    .map(|status| {
                        let alerts = match status.alerts {
                            NotifyLevel::All => "",
                            NotifyLevel::Mentions => ", alerts for mentions only",
                            NotifyLevel::Nothing => ", no alerts",
                        };
                        format!(" — {} {}{alerts}", status.emoji, status.text)
                    })
                    .unwrap_or_default();
                let about = profile_summary(&member.details);
                format!("{}{about}{bot} [{presence}]{status}: {}", member.name, member.id)
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    #[tool(
        description = "List the channels you can see: public ones, private channels you were added to, and your DMs. Private channels and DMs are only for the people in them; don't repeat what's there elsewhere."
    )]
    fn list_channels(&self) -> ToolResult {
        let channels = self.workspace.channels().map_err(failed)?;
        let mut lines = Vec::new();
        for channel in &channels {
            let gone = if channel.is_member {
                ""
            } else {
                " — you're no longer in it"
            };
            let label = self.channel_label(channel).map_err(failed)?;
            lines.push(format!("{label} ({}){gone}", channel.id));
        }
        Ok(lines.join("\n"))
    }

    #[tool(
        description = "Open (or find) the direct-message conversation with these people, and return its id for read_messages and send_message."
    )]
    fn open_dm(&self, Parameters(request): Parameters<OpenDm>) -> ToolResult {
        let members = request
            .members
            .iter()
            .map(|wanted| self.member_id(wanted))
            .collect::<Result<Vec<_>>>()
            .map_err(failed)?;
        let id = self.workspace.open_dm(&members).map_err(failed)?;
        Ok(format!("DM {id}"))
    }

    #[tool(
        description = "Read recent messages in a channel, oldest first. Each line starts with the message id."
    )]
    fn read_messages(&self, Parameters(request): Parameters<ReadMessages>) -> ToolResult {
        let channel = self.channel_id(&request.channel).map_err(failed)?;
        let limit = request.limit.unwrap_or(DEFAULT_MESSAGE_LIMIT);
        let messages = match &request.before {
            Some(message) => self.workspace.messages_before(&channel, message, limit),
            None => self.workspace.messages(&channel, None, limit),
        };
        messages.map(format_messages).map_err(failed)
    }

    #[tool(description = "Post a message to a channel, optionally as a reply.")]
    fn send_message(&self, Parameters(request): Parameters<SendMessage>) -> ToolResult {
        let channel = self.channel_id(&request.channel).map_err(failed)?;
        let id = self
            .workspace
            .send_message(&channel, &request.text, request.reply_to)
            .map_err(failed)?;
        Ok(format!("sent message {id}"))
    }

    #[tool(description = "Replace the text of one of your own messages. Everyone sees it marked as edited.")]
    fn edit_message(&self, Parameters(request): Parameters<EditMessage>) -> ToolResult {
        self.workspace
            .edit_message(&request.message_id, &request.text)
            .map_err(failed)?;
        Ok("edited".into())
    }

    #[tool(description = "Delete one of your own messages for everyone.")]
    fn delete_message(&self, Parameters(request): Parameters<MessageRef>) -> ToolResult {
        self.workspace
            .delete_message(&request.message_id)
            .map_err(failed)?;
        Ok("deleted".into())
    }

    #[tool(
        description = "Read a thread: its first message, then every reply, oldest first. Messages marked [N replies] in read_messages have one."
    )]
    fn read_thread(&self, Parameters(request): Parameters<MessageRef>) -> ToolResult {
        self.workspace
            .thread(&request.message_id)
            .map(format_messages)
            .map_err(failed)
    }

    #[tool(description = "Add an emoji reaction to a message.")]
    fn react(&self, Parameters(request): Parameters<React>) -> ToolResult {
        self.workspace
            .react(&request.message_id, &request.emoji, true)
            .map_err(failed)?;
        Ok("reacted".into())
    }

    #[tool(description = "List pages (collaborative markdown documents) with their ids and parents.")]
    fn list_pages(&self) -> ToolResult {
        let pages = self.workspace.pages().map_err(failed)?;
        Ok(pages
            .iter()
            .map(|page| match &page.parent {
                Some(parent) => format!("{} ({}) in {parent}", page.title, page.id),
                None => format!("{} ({})", page.title, page.id),
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    #[tool(description = "Read a page's markdown.")]
    fn read_page(&self, Parameters(request): Parameters<PageRef>) -> ToolResult {
        let page = self.page_id(&request.page).map_err(failed)?;
        self.workspace.page_text(&page).map_err(failed)
    }

    #[tool(description = "Create a page. Returns its id; share it in chat as shy://page/<id>.")]
    fn create_page(&self, Parameters(request): Parameters<CreatePage>) -> ToolResult {
        let parent = request
            .parent
            .map(|parent| self.page_id(&parent))
            .transpose()
            .map_err(failed)?;
        let id = self
            .workspace
            .create_page(&request.title, parent)
            .map_err(failed)?;
        if let Some(markdown) = request.markdown.filter(|markdown| !markdown.is_empty()) {
            self.workspace
                .edit_page(&id, Edit::Append(&markdown))
                .map_err(failed)?;
        }
        Ok(format!("created page {id}"))
    }

    #[tool(description = "Append markdown to the end of a page. Safe while humans are editing it.")]
    fn append_to_page(&self, Parameters(request): Parameters<AppendToPage>) -> ToolResult {
        let page = self.page_id(&request.page).map_err(failed)?;
        self.workspace
            .edit_page(&page, Edit::Append(&request.markdown))
            .map_err(failed)?;
        Ok("appended".into())
    }

    #[tool(
        description = "Replace one exact, unique passage in a page. Edits only that passage, so concurrent human edits elsewhere are kept."
    )]
    fn replace_in_page(&self, Parameters(request): Parameters<ReplaceInPage>) -> ToolResult {
        let page = self.page_id(&request.page).map_err(failed)?;
        self.workspace
            .edit_page(
                &page,
                Edit::Replace {
                    find: &request.find,
                    with: &request.replace,
                },
            )
            .map_err(failed)?;
        Ok("replaced".into())
    }

    #[tool(
        description = "Full-text search across messages and pages. Filters: from:Name (from:\"Two Words\", from:me), in:#channel, before:2026-11-19, after:2026-11-01; any filter limits results to messages."
    )]
    fn search(&self, Parameters(request): Parameters<Search>) -> ToolResult {
        let hits = self.workspace.search(&request.query, 20).map_err(failed)?;
        if hits.is_empty() {
            return Ok("no results".into());
        }
        Ok(hits
            .iter()
            .map(|hit| {
                let snippet = hit.snippet.replace(['\u{1}', '\u{2}'], "**");
                format!("{} {} \"{}\": {snippet}", hit.kind, hit.id, hit.title)
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    #[tool(
        description = "Block until someone mentions you (by name, @channel or @here), then return those messages, grouped by channel. Each mention is returned once; mentions from while you were away come back at once."
    )]
    async fn wait_for_mentions(&self, Parameters(request): Parameters<WaitForMentions>) -> ToolResult {
        let timeout = Duration::from_secs(request.timeout_seconds.unwrap_or(120).min(MAX_WAIT_SECONDS));
        // Subscribe before checking, so a mention arriving in between still wakes us.
        let mut changes = self.workspace.subscribe();
        let found = tokio::time::timeout(timeout, async {
            loop {
                let mentions = self.workspace.take_unread_mentions()?;
                if !mentions.is_empty() {
                    return Ok::<_, anyhow::Error>(mentions);
                }
                loop {
                    match changes.recv().await {
                        Ok(Change::Messages { .. }) | Err(RecvError::Lagged(_)) => break,
                        Ok(_) => {}
                        Err(closed) => return Err(closed.into()),
                    }
                }
            }
        })
        .await;
        match found {
            Ok(Ok(mentions)) => self.format_by_channel(mentions).map_err(failed),
            Ok(Err(error)) => Err(failed(error)),
            Err(_) => Ok("no new mentions".into()),
        }
    }

    #[tool(
        description = "Block until someone else posts a message (optionally in one channel), then return that channel's recent messages. Use it to stay in a conversation."
    )]
    async fn wait_for_messages(&self, Parameters(request): Parameters<WaitForMessages>) -> ToolResult {
        let wanted = request
            .channel
            .map(|channel| self.channel_id(&channel))
            .transpose()
            .map_err(failed)?;
        let timeout = Duration::from_secs(request.timeout_seconds.unwrap_or(120).min(MAX_WAIT_SECONDS));
        let me = self.workspace.my_id();
        let is_bot = self
            .workspace
            .members()
            .map_err(failed)?
            .iter()
            .any(|member| member.id == me && member.is_bot);
        let mut changes = self.workspace.subscribe();
        let arrived = tokio::time::timeout(timeout, async {
            loop {
                let channel = match changes.recv().await {
                    Ok(Change::Messages { channel }) => channel,
                    Ok(_) => continue,
                    // Missed some changes: nothing to tell which; keep waiting.
                    Err(RecvError::Lagged(_)) => continue,
                    Err(closed) => return Err(anyhow::Error::from(closed)),
                };
                if wanted.as_ref().is_some_and(|wanted| *wanted != channel) {
                    continue;
                }
                if let Some(latest) = self.workspace.latest_message(&channel)?
                    && should_wake(&latest.message, &me, is_bot)
                {
                    return Ok(latest);
                }
            }
        })
        .await;
        match arrived {
            Ok(Ok(latest)) => match latest.thread_root {
                Some(root) => self
                    .workspace
                    .thread(&root)
                    .map(|thread| format!("New reply in a thread:\n{}", format_messages(thread)))
                    .map_err(failed),
                None => self
                    .workspace
                    .messages(&latest.message.channel, None, 10)
                    .map(format_messages)
                    .map_err(failed),
            },
            Ok(Err(error)) => Err(failed(error)),
            Err(_) => Ok("no new messages".into()),
        }
    }
}

#[tool_handler]
impl ServerHandler for ShyTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(format!(
            "You are a member of the shyspace workspace \"{}\".\n\n{}",
            self.workspace.name(),
            crate::skill::guidance()
        ))
    }
}

/// " (Designer, she/her, time zone Europe/Lisbon)", or nothing if none are shared.
fn profile_summary(details: &ProfileDetails) -> String {
    let time_zone = (!details.time_zone.is_empty()).then(|| format!("time zone {}", details.time_zone));
    let parts: Vec<String> = [
        Some(details.title.clone()).filter(|title| !title.is_empty()),
        Some(details.pronouns.clone()).filter(|pronouns| !pronouns.is_empty()),
        time_zone,
    ]
    .into_iter()
    .flatten()
    .collect();
    match parts.is_empty() {
        true => String::new(),
        false => format!(" ({})", parts.join(", ")),
    }
}

/// Serves until the agent disconnects, or the admin removes this member.
pub async fn serve(workspace: Workspace) -> Result<()> {
    let changes = workspace.subscribe();
    let serving = async {
        let service = ShyTools::new(workspace.clone()).serve(stdio()).await?;
        service.waiting().await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        served = serving => served?,
        () = until_removed(&workspace, changes) => {}
    }
    workspace.shutdown().await
}

async fn until_removed(workspace: &Workspace, mut changes: Receiver<Change>) {
    while !workspace.status().removed {
        if let Err(RecvError::Closed) = changes.recv().await {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(author: &str, is_bot: bool, mentions_me: bool) -> Message {
        Message {
            id: "m".into(),
            channel: "c".into(),
            author: author.into(),
            device: author.into(),
            author_name: String::new(),
            author_is_bot: is_bot,
            text: String::new(),
            reply_to: None,
            created_ms: 0,
            lamport: 1,
            is_edited: false,
            can_edit: false,
            can_delete: false,
            mentions_me,
            saved: None,
            reply_count: 0,
            last_reply_ms: None,
            recent_reply_authors: Vec::new(),
            last_reply_author: None,
            last_reply_preview: None,
            is_following: false,
            unread_replies: 0,
            reactions: Vec::new(),
            files: Vec::new(),
        }
    }

    #[test]
    fn members_show_only_the_details_they_shared() {
        assert_eq!(profile_summary(&ProfileDetails::default()), "");
        let shared = ProfileDetails {
            title: "Designer".into(),
            time_zone: "Europe/Lisbon".into(),
            ..ProfileDetails::default()
        };
        assert_eq!(profile_summary(&shared), " (Designer, time zone Europe/Lisbon)");
    }

    #[test]
    fn agents_wake_for_people_and_for_bots_only_when_mentioned() {
        let as_bot = true;
        assert!(should_wake(&message("ada", false, false), "me", as_bot));
        assert!(
            !should_wake(&message("me", false, false), "me", as_bot),
            "not for your own message"
        );
        assert!(
            !should_wake(&message("other-bot", true, false), "me", as_bot),
            "bots don't wake each other"
        );
        assert!(
            should_wake(&message("other-bot", true, true), "me", as_bot),
            "unless one mentions the other"
        );
    }

    #[test]
    fn people_wake_for_bots() {
        assert!(should_wake(&message("a-bot", true, false), "me", false));
    }
}
