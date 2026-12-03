//! The skills a server serves (the skills extension of protocol 2026-07-28): listed with
//! `skills/list`, their `SKILL.md` read as a resource and kept on disk, where the session reads
//! a skill's body at each call. They join the session as `server:skill`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rmcp::RoleClient;
use rmcp::model::{ReadResourceRequestParams, ResourceContents};
use rmcp::service::Peer;
use tmrw_tools::{Form, SkillDef, Skills};

/// Where the skills of the servers go, once the host gave the session's. Shared by every server.
pub(crate) type SkillSink = Arc<OnceLock<Skills>>;

/// Lists the skills of `server` and gives them to the session, in place of those it served
/// before. A server without the skills extension serves none; a skill whose `SKILL.md` cannot be
/// read is left out.
pub(crate) async fn serve(sink: &SkillSink, server: &str, peer: &Peer<RoleClient>) {
    let Some(skills) = sink.get() else {
        return;
    };
    let declared = peer
        .peer_info()
        .is_some_and(|info| info.capabilities.supports_skills());
    if !declared {
        return;
    }
    let listed = match peer.list_all_skills().await {
        Ok(listed) => listed,
        Err(why) => {
            eprintln!("Failed to load skills from MCP server {server}: {why}");
            Vec::new()
        }
    };
    let dir = tmrw_tools::scratch_dir()
        .join("mcp-skills")
        .join(folder(server));
    let mut defs = Vec::new();
    for skill in listed {
        let name = skill.frontmatter.name.clone();
        let Some(text) = read(peer, &skill.uri).await else {
            eprintln!(
                "Failed to load skill {server}:{name}: could not read {}",
                skill.uri
            );
            continue;
        };
        let Some(file) = keep(&dir, &name, &text) else {
            eprintln!("Failed to load skill {server}:{name}: could not save its SKILL.md");
            continue;
        };
        defs.push(SkillDef::parse(&text, &name, file, Form::Skill));
    }
    skills.serve(server, defs);
}

/// The text of the resource `uri`.
async fn read(peer: &Peer<RoleClient>, uri: &str) -> Option<String> {
    let read = peer
        .read_resource(ReadResourceRequestParams::new(uri.to_owned()))
        .await
        .ok()?;
    read.contents.into_iter().find_map(|content| match content {
        ResourceContents::TextResourceContents { text, .. } => Some(text),
        _ => None,
    })
}

/// Writes `text` as the `SKILL.md` of `name` under `dir`.
fn keep(dir: &Path, name: &str, text: &str) -> Option<PathBuf> {
    let folder = dir.join(folder(name));
    std::fs::create_dir_all(&folder).ok()?;
    let file = folder.join("SKILL.md");
    std::fs::write(&file, text).ok()?;
    Some(file)
}

/// A name as a folder name: no separator, no `..`.
fn folder(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            '/' | '\\' | '\0' => '_',
            other => other,
        })
        .collect::<String>()
        .replace("..", "_")
}
