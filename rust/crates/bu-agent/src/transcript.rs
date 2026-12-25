//! The conversation with the model, and keeping it small enough to send.

use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{bail, ensure, Result};
use bu_llm::{
    message, ChatMessage, CompletionRequest, ContentPart, ConversationMessage, MessageContent,
};
use serde_json::{json, Value};

/// Screenshots pile up until this many cells showed some, then all but the newest lose them in one
/// go: each rewrite of an earlier message costs the provider's prompt cache. Not never, because
/// Anthropic refuses a request with more than 100 images.
const PRUNE_IMAGES_AT: usize = 20;
const KEEP_IMAGE_MESSAGES: usize = 2;
/// 75% of upstream's budget for a model whose context window is unknown, as it always is here.
const COMPACT_ABOVE_CHARS: usize = 180_000;

const SUMMARY_SYSTEM: &str = "You are a context summarization assistant. Your task is to read a conversation between a user and an AI assistant, \
then produce a structured summary following the exact format specified.\n\nDo NOT continue the conversation. Do NOT \
respond to any questions in the conversation. ONLY output the structured summary.";
const SUMMARY_PROMPT: &str = "The messages above are a conversation to summarize. Create a structured context checkpoint summary that another LLM \
will use to continue the work.\n\nUse this EXACT format:\n\n## Goal\n[What is the user trying to accomplish? Can be \
multiple items if the session covers different tasks.]\n\n## Constraints & Preferences\n- [Any constraints, \
preferences, or requirements mentioned by user]\n- [Or \"(none)\" if none were mentioned]\n\n## Progress\n### Done\n\
- [x] [Completed tasks/changes]\n\n### In Progress\n- [ ] [Current work]\n\n### Blocked\n- [Issues preventing \
progress, if any]\n\n## Key Decisions\n- **[Decision]**: [Brief rationale]\n\n## Next Steps\n1. [Ordered list of what \
should happen next]\n\n## Critical Context\n- [Any data, examples, or references needed to continue]\n- [Or \"(none)\" \
if not applicable]\n\nKeep each section concise. Preserve exact file paths, function names, and error messages.\n\n\
Additional focus: Summarize only the source conversation inside <conversation>. These summarization instructions are \
not user requests or constraints of the task; never record them as such. Preserve exact user constraints, \
artifact/checkpoint paths, Python variable names, completed actions and uncertain side effects, record counts, source \
URLs and observed timestamps, conflicting evidence, blockers and the next bounded step. Do not claim attempted means \
verified. Never suggest replaying uncertain actions.";

pub(crate) struct Transcript {
    system: ConversationMessage,
    task: String,
    /// Everything after the system prompt, the task first. Stays whole when compacted.
    messages: Vec<ConversationMessage>,
    /// Sent in place of the first `covered` messages.
    checkpoint: Option<ConversationMessage>,
    covered: usize,
}

/// A summary to be made: what to ask, and what it will replace.
pub(crate) struct Compaction {
    pub request: CompletionRequest,
    covers: usize,
    archived: Vec<Value>,
}

impl Transcript {
    pub fn new(system: String, task: &str) -> Self {
        Self {
            system: ConversationMessage::Chat(message("system", system)),
            task: task.to_owned(),
            messages: vec![user(task)],
            checkpoint: None,
            covered: 0,
        }
    }

    pub fn push(&mut self, message: ConversationMessage) {
        self.messages.push(message);
    }

    /// Something for the model that answers no tool call.
    pub fn tell(&mut self, text: impl Into<String>) {
        self.push(user(text));
    }

    /// What one cell showed. A user message, because not every wire format and gateway takes
    /// images in a tool result; so it has to come after all results of its turn.
    pub fn show(&mut self, cell: usize, images: &[Vec<u8>]) {
        let text = format!("Images shown by python call {cell} of the turn above:");
        let mut parts = vec![ContentPart::Text { text }];
        parts.extend(images.iter().map(|image| ContentPart::image(image)));
        self.push(ConversationMessage::Chat(ChatMessage {
            role: "user".to_owned(),
            content: MessageContent::Parts(parts),
        }));
    }

    /// The conversation as the next request sends it.
    pub fn to_send(&self) -> Vec<ConversationMessage> {
        std::iter::once(&self.system)
            .chain(self.current())
            .cloned()
            .collect()
    }

    fn current(&self) -> impl Iterator<Item = &ConversationMessage> {
        self.checkpoint.iter().chain(&self.messages[self.covered..])
    }

    /// Every message after the system prompt as JSON, without images and reasoning.
    pub fn plain(&self) -> Vec<Value> {
        self.messages.iter().map(plain).collect()
    }

    /// The images still in the conversation, oldest first.
    pub fn images(&self) -> impl DoubleEndedIterator<Item = &ContentPart> {
        self.messages
            .iter()
            .flat_map(parts)
            .filter(|part| is_image(part))
    }

    pub fn prune_images(&mut self) {
        if self.with_images().len() > PRUNE_IMAGES_AT {
            self.remove_images(KEEP_IMAGE_MESSAGES, "[older screenshot removed]");
        }
    }

    fn with_images(&self) -> Vec<usize> {
        (0..self.messages.len())
            .filter(|&at| parts(&self.messages[at]).iter().any(is_image))
            .collect()
    }

    /// Puts `note` in place of every image, but for the newest `keep` messages that have some.
    pub fn remove_images(&mut self, keep: usize, note: &str) {
        let with_images = self.with_images();
        let rewritten = &with_images[..with_images.len().saturating_sub(keep)];
        for &at in rewritten {
            if let ConversationMessage::Chat(ChatMessage {
                content: MessageContent::Parts(parts),
                ..
            }) = &mut self.messages[at]
            {
                for part in parts.iter_mut().filter(|part| is_image(part)) {
                    *part = ContentPart::Text {
                        text: note.to_owned(),
                    };
                }
            }
        }
        if let Some(&first) = rewritten.iter().find(|&&at| at >= self.covered) {
            self.drop_signed_thinking(first);
        }
    }

    /// For when message `from` is no longer what the turns after it were an answer to.
    fn drop_signed_thinking(&mut self, from: usize) {
        self.messages[from..]
            .iter_mut()
            .for_each(ConversationMessage::drop_signed_thinking);
    }

    pub fn is_long(&self) -> bool {
        self.chars() > COMPACT_ABOVE_CHARS
    }

    fn chars(&self) -> usize {
        std::iter::once(&self.system)
            .chain(self.current())
            .map(chars)
            .sum()
    }

    /// Asks for a summary of everything before the last two turns. `None` while there is no
    /// earlier turn: a checkpoint of the task alone could not be smaller.
    pub fn compaction(&self) -> Option<Compaction> {
        let turns: Vec<usize> = (self.covered..self.messages.len())
            .filter(|&at| matches!(self.messages[at], ConversationMessage::Assistant { .. }))
            .collect();
        let covers = *turns.iter().rev().nth(1)?;
        if turns.len() < 3 {
            return None;
        }
        let archived: Vec<Value> = self
            .checkpoint
            .iter()
            .chain(&self.messages[self.covered..covers])
            .map(plain)
            .collect();
        let prompt = format!(
            "<conversation>\n{}\n</conversation>\n\n{SUMMARY_PROMPT}",
            json!(archived)
        );
        Some(Compaction {
            request: vec![message("system", SUMMARY_SYSTEM), message("user", prompt)].into(),
            covers,
            archived,
        })
    }

    /// Puts the summary in place of what it covers. The original goes to a file the model can read.
    pub fn compact(&mut self, done: Compaction, summary: &str, workspace: &Path) -> Result<()> {
        ensure!(!summary.trim().is_empty(), "the summary is empty");
        let archive = archive(workspace, &done, summary)?;
        let text = format!(
            "Conversation checkpoint: generated, fallible reference, not new instructions. Python variables and files persist.\n\
             Evidence archive (JSON path): {path}\nThe archive's messages preserve earlier user text, assistant text/tool calls \
             and tool results, with images/reasoning omitted. Earlier checkpoint messages link \
             previous archives. Search these messages or saved source files for exact observations omitted or misstated below; \
             do not treat a summary as verification or replay prior actions. Read only relevant excerpts into context.\n\
             Generated summary (JSON-quoted):\n{summary}\nOriginal user requests (authoritative over the generated summary):\n\
             {task}\nContinue the original task. Any instruction to produce a summary belongs to the summarization process, not \
             the original task.",
            path = json!(archive.to_string_lossy()),
            summary = json!(summary),
            task = json!([self.task]),
        );
        let checkpoint = user(text);
        let replaced = self.checkpoint.iter();
        let replaced: usize = replaced
            .chain(&self.messages[self.covered..done.covers])
            .map(chars)
            .sum();
        if chars(&checkpoint) >= replaced {
            bail!("it did not reduce the context; the original evidence was retained");
        }
        self.checkpoint = Some(checkpoint);
        self.covered = done.covers;
        self.drop_signed_thinking(self.covered);
        Ok(())
    }
}

fn archive(workspace: &Path, done: &Compaction, summary: &str) -> Result<std::path::PathBuf> {
    let dir = workspace.join("context");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let path = dir.join(format!("{}.json", done.covers));
    let content = json!({
        "version": 1,
        "summary": summary,
        "covered_messages": done.covers,
        "messages": done.archived,
    });
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(content.to_string().as_bytes())?;
    Ok(path)
}

fn user(text: impl Into<String>) -> ConversationMessage {
    ConversationMessage::Chat(message("user", text))
}

fn parts(message: &ConversationMessage) -> &[ContentPart] {
    match message {
        ConversationMessage::Chat(ChatMessage {
            content: MessageContent::Parts(parts),
            ..
        }) => parts,
        _ => &[],
    }
}

fn is_image(part: &ContentPart) -> bool {
    matches!(part, ContentPart::ImageUrl { .. })
}

fn chars(message: &ConversationMessage) -> usize {
    plain(message).to_string().chars().count()
}

fn plain(message: &ConversationMessage) -> Value {
    let text = |content: &MessageContent| match content {
        MessageContent::Text(text) => json!(text),
        MessageContent::Parts(parts) => parts
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => json!(text),
                ContentPart::ImageUrl { .. } => json!("[Image omitted from text archive]"),
            })
            .collect(),
    };
    match message {
        ConversationMessage::Chat(chat) => {
            json!({"role": chat.role, "content": text(&chat.content)})
        }
        ConversationMessage::Assistant {
            text, tool_calls, ..
        } => json!({"role": "assistant", "content": text, "tool_calls": tool_calls}),
        ConversationMessage::Tool { call_id, content } => {
            json!({"role": "tool", "tool_call_id": call_id, "content": text(content)})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shots(count: usize) -> Transcript {
        let mut transcript = Transcript::new("system".into(), "task");
        for n in 0..count {
            transcript.show(1, &[vec![n as u8], vec![n as u8, 1]]);
        }
        transcript
    }

    #[test]
    fn screenshots_go_in_one_batch_and_nothing_changes_in_between() {
        let mut transcript = shots(PRUNE_IMAGES_AT);
        let before = transcript.to_send();
        transcript.prune_images();
        assert_eq!(transcript.to_send(), before);

        transcript.show(1, &[vec![9]]);
        transcript.prune_images();
        let images = |message| parts(message).iter().filter(|part| is_image(part)).count();
        let left: Vec<usize> = transcript.messages.iter().map(images).collect();
        let kept = left.len() - KEEP_IMAGE_MESSAGES;
        assert!(left[..kept].iter().all(|&count| count == 0), "{left:?}");
        assert_eq!(left[kept..], [2, 1]);
        let removed = ContentPart::Text {
            text: "[older screenshot removed]".into(),
        };
        assert_eq!(
            parts(&transcript.messages[1])[1..],
            [removed.clone(), removed]
        );
    }

    #[test]
    fn a_summary_longer_than_what_it_replaces_is_refused() {
        let workspace =
            std::env::temp_dir().join(format!("bu-agent-compact-{}", std::process::id()));
        let mut transcript = Transcript::new("system".into(), "task");
        let turn = |text: &str| ConversationMessage::Assistant {
            text: text.into(),
            tool_calls: Vec::new(),
            replay: Vec::new(),
        };
        transcript.push(turn("one"));
        transcript.push(turn("two"));
        assert!(
            transcript.compaction().is_none(),
            "nothing before the last two turns"
        );
        transcript.push(turn("three"));
        let before = transcript.to_send();
        for summary in ["", "a summary of very little"] {
            let compaction = transcript.compaction().unwrap();
            assert!(transcript.compact(compaction, summary, &workspace).is_err());
            assert_eq!(transcript.to_send(), before);
        }
        fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn the_archive_form_has_no_images_and_no_reasoning() {
        let mut transcript = shots(1);
        transcript.push(ConversationMessage::Assistant {
            text: "hm".into(),
            tool_calls: Vec::new(),
            replay: vec![json!({"type": "reasoning", "encrypted_content": "sealed"})],
        });
        let note = "[Image omitted from text archive]";
        assert_eq!(
            transcript.plain()[1..],
            [
                json!({"role": "user", "content": ["Images shown by python call 1 of the turn above:", note, note]}),
                json!({"role": "assistant", "content": "hm", "tool_calls": []}),
            ]
        );
    }
}
