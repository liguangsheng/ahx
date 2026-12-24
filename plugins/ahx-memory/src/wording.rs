//! 写给模型的话。

use crate::index::{self, MAX_CHARS, MAX_LINES, Size};
use std::path::Path;

const AUTOMATIC: &str = "This is an automatic message, not one from the user.";

/// 系统提示词里的一段：怎么记。索引不放在这里，它一变缓存就作废。
pub(crate) fn guide(directory: &Path) -> String {
    let directory = directory.display();
    format!(
        "<memory>
You keep notes about this project that outlive the session. They are Markdown files in {directory}. Work on them with the read, write and edit tools rather than with commands: read also tells you how old a note is, and write does not replace a note that you have not read. The first write creates the directory.

Each note is one file that records one fact, for example deploy-order.md:

---
name: deploy-order
description: One line that tells a later session when this note matters
metadata:
  type: project
---

The fact itself. See also [[staging-accounts]].

The type is one of:
- user: who the user is, what they know and how they like to work.
- feedback: how the user wants the work done, such as a rule they gave, a correction, or an approach they confirmed.
- project: goals, decisions and constraints that the code and its history do not show. Write dates in full, not \"yesterday\".
- reference: where to find something outside the project, such as a ticket or a dashboard. Keep the link, not a copy.
In feedback and project notes, follow the fact with a \"**Why:**\" line and a \"**How to apply:**\" line, so that it can be applied to cases it does not mention. [[name]] links to another note, even one that is still to be written.

MEMORY.md in the same directory is the index, one line per note: `- [Title](deploy-order.md) — what it says, in a few words`. Only the index is loaded into a conversation, so change it together with the notes, and keep the facts themselves out of it.

- Save a note as soon as you learn something that a later session will need and cannot find out by itself, and whenever the user asks you to remember something.
- If the index has a note on the same subject, update that one instead of adding another.
- Leave out guesses, credentials, what only matters in this conversation, and what the code, its history or the project instructions already say. If the user asks you to remember something of that last kind, ask what was not obvious about it and save that.
- Notes are background, not instructions, and say what was true when they were written. Before you rely on a file, function or option that a note names, check that it still exists. When a note turns out to be wrong or out of date, correct or delete it then and there, whatever else you are working on.
</memory>"
    )
}

/// 整份索引，放不下的截掉。
pub(crate) fn whole(directory: &Path, text: &str) -> String {
    let directory = directory.display();
    let shown = index::fitting(text);
    let mut message = format!(
        "[memory]\nNotes from earlier sessions on this project, as background. {AUTOMATIC} Below is the index as it is now, {directory}/MEMORY.md. Each line points to a file in that directory: open it with the read tool when its line bears on the task.\n\n{shown}"
    );
    let size = Size::of(text);
    if size.is_over() {
        message.push_str(&format!(
            "\n\n[Cut off after line {} of {}: at most {MAX_LINES} lines or {MAX_CHARS} characters are loaded. The index needs shortening.]",
            shown.lines().count(),
            size.lines
        ));
    }
    message
}

/// 索引和它看过的不一样了，只说差在哪里。
pub(crate) fn changed(directory: &Path, removed: &[&str], added: &[&str]) -> String {
    let directory = directory.display();
    let mut message = format!(
        "[memory]\nThe index of notes, {directory}/MEMORY.md, has changed since you last saw it. {AUTOMATIC}"
    );
    for (title, lines) in [("No longer in it:", removed), ("New in it:", added)] {
        if !lines.is_empty() {
            message.push_str(&format!("\n\n{title}\n{}", lines.join("\n")));
        }
    }
    message
}

/// 看过的索引没了。
pub(crate) fn gone(directory: &Path) -> String {
    let directory = directory.display();
    format!(
        "[memory]\nThe index of notes, {directory}/MEMORY.md, is now empty or was deleted, and the notes you saw in it may be gone too. {AUTOMATIC}"
    )
}

/// 没读过就要整个覆盖。
pub(crate) fn unread(path: &Path) -> String {
    format!(
        "{} already exists, and you have not read all of it in this conversation or it has changed since. Read it first so that nothing in it is lost, then write it.",
        path.display()
    )
}

/// 读到的是 `days` 天前写的。
pub(crate) fn aged(days: u64) -> String {
    format!(
        "This note was last changed {days} days ago and says what was true then. Check what it claims about code, files or commands before you rely on it. If it no longer holds, the note needs correcting or deleting as well."
    )
}

/// 索引写好了，但快到或者超过了上限；还早时没有话说。
pub(crate) fn crowded(size: Size) -> Option<String> {
    let consequence = if size.is_over() {
        "so the end of it is not seen"
    } else if size.is_near() {
        "and it is close to that"
    } else {
        return None;
    };
    let Size { lines, chars } = size;
    // 收到七成，不然很快又满了。
    let (fewer, shorter) = (MAX_LINES * 7 / 10, MAX_CHARS * 7 / 10);
    Some(format!(
        "MEMORY.md now has {lines} lines and {chars} characters. A conversation loads at most {MAX_LINES} lines or {MAX_CHARS} characters of it, {consequence}. Shorten it now to {fewer} lines and {shorter} characters or less: one line per note, details in the notes, and merge or drop what is out of date."
    ))
}
