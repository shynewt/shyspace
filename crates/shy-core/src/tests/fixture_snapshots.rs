//! What a member of a kept workspace sees of what everyone shares, in a
//! shape later versions can still make, to compare with what they saw when
//! the release made it.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::Workspace;

pub fn check_sees(name: &str, member: &Workspace, expected: &Value, when: &str) -> Result<()> {
    let actual = snapshot(member)?;
    if actual != *expected {
        bail!("{name} sees something else {when}:\nexpected {expected:#}\nactual {actual:#}");
    }
    Ok(())
}

/// What `member` sees of what everyone shares, in a shape later versions
/// can still make.
pub fn snapshot(member: &Workspace) -> Result<Value> {
    let mut channels = Vec::new();
    for channel in member.channels()? {
        let mut picked = pick(&channel, &["id", "kind", "name", "dm_members", "is_member"])?;
        if channel.is_member && !channel.is_missing_key {
            let mut messages = Vec::new();
            for message in member.messages(&channel.id, None, 500)? {
                if message.reply_count > 0 {
                    for reply in member.thread(&message.id)? {
                        messages.push(pick_message(&reply)?);
                    }
                }
                messages.push(pick_message(&message)?);
            }
            sort_by_id(&mut messages);
            messages.dedup_by(|left, right| left["id"] == right["id"]);
            picked.insert("messages".into(), Value::Array(messages));
        }
        channels.push(Value::Object(picked));
    }
    sort_by_id(&mut channels);
    let mut members = member
        .members()?
        .iter()
        .map(|person| {
            let fields = ["id", "name", "is_bot", "is_admin", "active", "picture", "status"];
            pick(person, &fields).map(Value::Object)
        })
        .collect::<Result<Vec<_>>>()?;
    sort_by_id(&mut members);
    let mut pages = Vec::new();
    for page in member.pages()? {
        let mut picked = pick(&page, &["id", "parent", "title"])?;
        picked.insert("text".into(), Value::String(member.page_text(&page.id)?));
        pages.push(Value::Object(picked));
    }
    sort_by_id(&mut pages);
    let mut files = member
        .files()?
        .iter()
        .map(|file| {
            let fields = ["id", "place", "message", "author", "name", "media_type", "size"];
            pick(file, &fields).map(Value::Object)
        })
        .collect::<Result<Vec<_>>>()?;
    sort_by_id(&mut files);
    Ok(json!({ "channels": channels, "members": members, "pages": pages, "files": files }))
}

fn pick_message(message: &impl serde::Serialize) -> Result<Value> {
    let fields = [
        "id",
        "author",
        "text",
        "reply_to",
        "is_edited",
        "reactions",
        "files",
    ];
    pick(message, &fields).map(Value::Object)
}

fn pick(view: &impl serde::Serialize, fields: &[&str]) -> Result<Map<String, Value>> {
    let Value::Object(all) = serde_json::to_value(view)? else {
        bail!("a view isn't an object");
    };
    fields
        .iter()
        .map(|field| {
            let value = all.get(*field).with_context(|| format!("no field {field}"))?;
            Ok(((*field).to_owned(), value.clone()))
        })
        .collect()
}

fn sort_by_id(values: &mut [Value]) {
    values.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
}
